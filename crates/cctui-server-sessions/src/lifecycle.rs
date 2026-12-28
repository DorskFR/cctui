//! Essential session registration and terminal-state persistence.
use crate::bus::Bus;
use crate::commands::FailedSpawnRow;
use crate::{ended_signals, live_sessions_predicate};
use cctui_proto::adapter::EndReason;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// SQL: the stored metadata merged with the announced one. The relation a
/// session was born with (follow-up, fork, subagent) outlives a later
/// announcement that calls it a root or nulls it, and a detached session stays
/// detached: Codex announces every session with a parent as its subagent.
macro_rules! merged_metadata {
    () => {
        "(COALESCE(sessions.metadata, '{}'::jsonb) || COALESCE(EXCLUDED.metadata, '{}'::jsonb) \
          || CASE WHEN sessions.metadata->>'relation' = 'detached' \
                    OR COALESCE(sessions.metadata->>'relation', 'root') <> 'root' \
                   AND COALESCE(EXCLUDED.metadata->>'relation', 'root') = 'root' \
                  THEN jsonb_build_object('relation', sessions.metadata->'relation') \
                  ELSE '{}'::jsonb END)"
    };
}

/// A claude worker seen this long after its session ended `completed` is the
/// same live process, not trailing output of the end.
pub const LIVE_AFTER_END_GRACE_SECS: i64 = 30;
/// Past this, a sign of life no longer revives the ended session.
pub const LIVE_AFTER_END_WINDOW_SECS: i64 = 30 * 60;
/// `origin` of the `session.resumed` event a live-after-end revive records.
pub const LIVE_AFTER_END: &str = "live-after-end";

/// SQL: the row ended `completed` while its claude worker kept running.
macro_rules! live_after_end {
    ($alias:literal) => {
        concat!(
            "(",
            $alias,
            ".status = 'ended' AND ",
            $alias,
            ".end_reason = 'completed' AND ",
            $alias,
            ".adapter_id = 'claude-code' AND ",
            $alias,
            ".last_heartbeat >= ",
            $alias,
            ".ended_at + interval '30 seconds')"
        )
    };
}
pub(crate) use live_after_end;

/// Whether a sign of life at `seen_at` revives a session that ended at
/// `ended_at`: only a `completed` claude-code end, only once the grace has
/// passed and only within the window.
#[must_use]
pub fn revives_live_after_end(
    adapter_id: &str,
    end_reason: Option<&str>,
    ended_at: DateTime<Utc>,
    seen_at: DateTime<Utc>,
) -> bool {
    let since = (seen_at - ended_at).num_seconds();
    adapter_id == "claude-code"
        && end_reason == Some("completed")
        && (LIVE_AFTER_END_GRACE_SECS..=LIVE_AFTER_END_WINDOW_SECS).contains(&since)
}

type Candidate = (String, Option<String>, Option<String>, DateTime<Utc>, DateTime<Utc>);
type RevivedRow = (String, Option<Uuid>, Option<Uuid>, DateTime<Utc>);

/// Revive every listed session [`revives_live_after_end`] admits now, and
/// record one `session.resumed` per revived row. Returns the revived ids.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn revive_live_after_end(
    pool: &sqlx::PgPool,
    bus: &Bus,
    ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let candidates: Vec<Candidate> = sqlx::query_as(
        "SELECT id, adapter_id, end_reason, ended_at, now() FROM sessions \
         WHERE id = ANY($1) AND status = 'ended' AND ended_at IS NOT NULL",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let due: Vec<(String, DateTime<Utc>)> = candidates
        .into_iter()
        .filter(|(_, adapter, reason, ended_at, now)| {
            revives_live_after_end(
                adapter.as_deref().unwrap_or_default(),
                reason.as_deref(),
                *ended_at,
                *now,
            )
        })
        .map(|(id, _, _, ended_at, _)| (id, ended_at))
        .collect();
    if due.is_empty() {
        return Ok(Vec::new());
    }
    let (due_ids, due_ends): (Vec<String>, Vec<DateTime<Utc>>) = due.into_iter().unzip();
    let revived: Vec<RevivedRow> = sqlx::query_as(
        "WITH due AS (SELECT * FROM unnest($1::text[], $2::timestamptz[]) AS d(id, ended_at)), \
              prior AS ( \
             SELECT s.id, s.ended_at FROM sessions s JOIN due ON due.id = s.id \
             WHERE s.status = 'ended' AND s.end_reason = 'completed' \
               AND s.ended_at = due.ended_at \
             FOR UPDATE OF s) \
         UPDATE sessions s SET status = 'active', ended_at = NULL, end_reason = NULL, \
                end_detail = NULL \
         FROM prior WHERE s.id = prior.id \
         RETURNING s.id, s.user_id, s.machine_uuid, prior.ended_at",
    )
    .bind(&due_ids)
    .bind(&due_ends)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(revived.len());
    for (id, user_id, machine_id, ended_at) in revived {
        tracing::info!(session_id = %id, %ended_at, "ended session is still live: revived");
        let mut event = cctui_server_kernel::events::Event::new(
            cctui_server_kernel::events::kind::SESSION_RESUMED,
            cctui_server_kernel::events::Actor::Daemon,
        )
        .session(&id)
        .detail(serde_json::json!({
            "origin": LIVE_AFTER_END,
            "prior_end_reason": "completed",
            "ended_at": ended_at,
        }));
        if let Some(user_id) = user_id {
            event = event.user(user_id);
        }
        if let Some(machine_id) = machine_id {
            event = event.machine(machine_id);
        }
        cctui_server_kernel::events::record(pool, bus, event);
        out.push(id);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_session(
    pool: &sqlx::PgPool,
    bus: &Bus,
    machine_id: Uuid,
    user_id: Uuid,
    adapter_id: &str,
    local_id: &str,
    working_dir: Option<String>,
    parent_local_id: Option<String>,
    observed_at: Option<i64>,
    extra: Option<serde_json::Value>,
) -> Result<Option<bool>, sqlx::Error> {
    // `parent_id`: resolve via a subquery rather than binding the
    // raw value so a not-yet-known or foreign parent yields NULL instead of an
    // FK violation that would drop the whole insert. In the normal case the
    // parent is upserted earlier in the same poll, so it resolves. On
    // conflict, COALESCE keeps an already-set parent and otherwise fills it
    // in from a later poll. A session is never its own parent: older daemons
    // reported a codex root that way, so such a link is refused and cleared.
    //
    // `status` on conflict: the codex thread/list inventory poll
    // re-emits SessionStarted for every machine-wide thread every
    // ~15s, including ones the user archived. Preserve terminal/parked states
    // (`inactive`, `archived`, `ended`) so a re-discovery refreshes the
    // heartbeat without resurrecting the session into the Working list;
    // otherwise revive it to `active`.
    let inserted: Option<bool> = sqlx::query_scalar(concat!(
        r"INSERT INTO sessions
            (id, parent_id, account_id, machine_id, working_dir, status, registered_at,
             last_heartbeat, metadata, user_id, machine_uuid, adapter_id)
          VALUES ($1, (SELECT id FROM sessions WHERE id = $7 AND id <> $1 AND user_id = $4), NULL, $2, $3, 'active',
                  COALESCE(to_timestamp($8::double precision), now()),
                  COALESCE(to_timestamp($8::double precision), now()),
                  COALESCE($9::jsonb, '{}'::jsonb), $4, $5, $6)
          ON CONFLICT (id) DO UPDATE SET
            last_heartbeat = GREATEST(sessions.last_heartbeat,
                                      COALESCE(to_timestamp($8::double precision), now())),
            status = CASE WHEN sessions.status IN ('inactive', 'archived', 'ended') THEN sessions.status ELSE 'active' END,
            adapter_id = EXCLUDED.adapter_id,
            parent_id = COALESCE(NULLIF(sessions.parent_id, sessions.id), EXCLUDED.parent_id),
            metadata = ",
        merged_metadata!(),
        r"
          WHERE sessions.machine_uuid = EXCLUDED.machine_uuid
            AND sessions.user_id = EXCLUDED.user_id
            AND (sessions.last_heartbeat, sessions.status, sessions.adapter_id,
                 sessions.parent_id, sessions.metadata)
                IS DISTINCT FROM
                (GREATEST(sessions.last_heartbeat,
                          COALESCE(to_timestamp($8::double precision), now())),
                 CASE WHEN sessions.status IN ('inactive', 'archived', 'ended') THEN sessions.status ELSE 'active' END,
                 EXCLUDED.adapter_id,
                 COALESCE(NULLIF(sessions.parent_id, sessions.id), EXCLUDED.parent_id),
                 ",
        merged_metadata!(),
        r")
          RETURNING (xmax = 0)",
    ))
    .bind(local_id)
    .bind(machine_id.to_string())
    .bind(working_dir.unwrap_or_default())
    .bind(user_id)
    .bind(machine_id)
    .bind(adapter_id)
    .bind(parent_local_id)
    .bind(observed_at)
    .bind(extra)
    .fetch_optional(pool)
    .await?;
    let inserted = match inserted {
        Some(inserted) => inserted,
        None if session_owned(pool, machine_id, user_id, local_id).await? => false,
        None => {
            tracing::warn!(%machine_id, %local_id, "refusing to register a session another machine owns");
            return Ok(None);
        }
    };
    // A daemon that re-registers the session after a reconnect proves the
    // `daemon_lost` / `machine_offline` end was spurious. So is a "released"
    // end: 0.17.0 ended every claude job cctui had not started, and those jobs
    // are alive and registered again.
    let revived: Option<Option<String>> = sqlx::query_scalar(
        "WITH prior AS (SELECT end_reason FROM sessions WHERE id = $1) \
         UPDATE sessions SET status = 'active', ended_at = NULL, end_reason = NULL, end_detail = NULL \
         WHERE id = $1 AND status = 'ended' \
           AND (end_reason IN ('daemon_lost', 'machine_offline') OR end_detail LIKE 'released:%') \
         RETURNING (SELECT end_reason FROM prior)",
    )
    .bind(local_id)
    .fetch_optional(pool)
    .await?;
    if let Some(prior_end_reason) = revived {
        cctui_server_kernel::events::record(
            pool,
            bus,
            cctui_server_kernel::events::Event::new(
                cctui_server_kernel::events::kind::SESSION_RESUMED,
                cctui_server_kernel::events::Actor::Daemon,
            )
            .session(local_id)
            .machine(machine_id)
            .user(user_id)
            .detail(serde_json::json!({
                "origin": "daemon-reregistered",
                "prior_end_reason": prior_end_reason,
            })),
        );
    }
    if adapter_id == "claude-code" {
        revive_live_after_end(pool, bus, &[local_id.to_owned()]).await?;
    }
    // Repair the durable account binding: the dispatch path mints the
    // gateway token BEFORE the daemon registers the session, so mint-time's
    // best-effort `UPDATE sessions SET account_id` hit no row and the binding
    // silently stayed NULL — leaving resume-after-revocation with
    // nothing to re-mint from. Backfill it here from the newest token row
    // (live preferred). No-op for already-bound or never-bound sessions.
    sqlx::query(
        "UPDATE sessions SET account_id = t.account_id \
         FROM (SELECT st.account_id::text AS account_id FROM session_tokens st \
                WHERE st.session_id = $1 \
                ORDER BY (st.revoked_at IS NULL) DESC, st.created_at DESC LIMIT 1) t \
         WHERE sessions.id = $1 AND sessions.account_id IS NULL",
    )
    .bind(local_id)
    .execute(pool)
    .await?;
    Ok(Some(inserted))
}

/// Whether `machine_id`/`user_id` own the session row: an upsert that changed
/// nothing returns no row, the same as one refused for ownership.
async fn session_owned(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
    user_id: Uuid,
    local_id: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions \
                        WHERE id = $1 AND machine_uuid = $2 AND user_id = $3)",
    )
    .bind(local_id)
    .bind(machine_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
}

/// `end_detail` cap: enough for an exit status plus a 40-line stderr tail
/// without letting a runaway log balloon the sessions row.
const END_DETAIL_MAX_BYTES: usize = 2048;

/// Trim `detail` to [`END_DETAIL_MAX_BYTES`] on a char boundary.
#[must_use]
pub fn truncate_end_detail(detail: &str) -> &str {
    if detail.len() <= END_DETAIL_MAX_BYTES {
        return detail;
    }
    let mut end = END_DETAIL_MAX_BYTES;
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    &detail[..end]
}

/// Optional transcript persistence supplied explicitly by a server host.
///
/// The full host writes the conversation end record before changing row status.
/// A host without a transcript archive uses [`NoopSessionEndJournal`].
pub trait SessionEndJournal: Sync {
    fn before_end(
        &self,
        pool: &sqlx::PgPool,
        machine_id: Uuid,
        user_id: Uuid,
        local_id: &str,
        reason: &EndReason,
    ) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send;
}

pub struct NoopSessionEndJournal;
impl SessionEndJournal for NoopSessionEndJournal {
    async fn before_end(
        &self,
        _pool: &sqlx::PgPool,
        _machine_id: Uuid,
        _user_id: Uuid,
        _local_id: &str,
        _reason: &EndReason,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// Insert the row for a spawn that never registered, then end it. `false`
/// when the id already exists (the session did start after all).
pub async fn persist_failed_spawn(
    pool: &sqlx::PgPool,
    journal: &impl SessionEndJournal,
    row: &FailedSpawnRow,
    reason: &EndReason,
) -> Result<bool, sqlx::Error> {
    let inserted: Option<(String,)> = sqlx::query_as(
        r"INSERT INTO sessions
            (id, machine_id, machine_uuid, working_dir, status, registered_at, last_heartbeat,
             metadata, user_id, adapter_id, session_name, model, effort)
          VALUES ($1, $2, $3, $4, 'ended', now(), now(), '{}'::jsonb, $5, $6, $7, $8, $9)
          ON CONFLICT (id) DO NOTHING
          RETURNING id",
    )
    .bind(&row.session_id)
    .bind(row.machine_id.to_string())
    .bind(row.machine_id)
    .bind(&row.working_dir)
    .bind(row.user_id)
    .bind(&row.adapter_id)
    .bind(&row.name)
    .bind(&row.model)
    .bind(&row.effort)
    .fetch_optional(pool)
    .await?;
    if inserted.is_none() {
        return Ok(false);
    }
    persist_session_end(pool, journal, row.machine_id, row.user_id, &row.session_id, reason)
        .await?;
    Ok(true)
}

/// Write the synthetic end while holding the row for this expired launch.
/// A registration that already won leaves the session alone.
#[tracing::instrument(target = "otel", skip_all, fields(command_id = %command))]
pub async fn persist_timed_out_spawn(
    pool: &sqlx::PgPool,
    journal: &impl SessionEndJournal,
    row: &FailedSpawnRow,
    command: Uuid,
) -> Result<bool, sqlx::Error> {
    let detail = cctui_server_kernel::dispatch_types::LAUNCH_NEVER_ANSWERED;
    let inserted: Option<(String,)> = sqlx::query_as(
        r"INSERT INTO sessions
            (id, machine_id, machine_uuid, working_dir, status, registered_at, last_heartbeat,
             metadata, user_id, adapter_id, session_name, model, effort,
             ended_at, end_reason, end_detail, agent_state)
          SELECT $1, $2, $3, $4, 'ended', now(), now(), '{}'::jsonb, $5, $6, $7, $8, $9,
                 now(), 'spawn_failed', $10, 'stopped'
          WHERE EXISTS (
              SELECT 1 FROM machine_launches
              WHERE command_id=$11 AND session_id=$1 AND machine_id=$3 AND user_id=$5
                AND state='delivery_failed' AND detail=$10 FOR UPDATE)
          ON CONFLICT (id) DO NOTHING
          RETURNING id",
    )
    .bind(&row.session_id)
    .bind(row.machine_id.to_string())
    .bind(row.machine_id)
    .bind(&row.working_dir)
    .bind(row.user_id)
    .bind(&row.adapter_id)
    .bind(&row.name)
    .bind(&row.model)
    .bind(&row.effort)
    .bind(detail)
    .bind(command)
    .fetch_optional(pool)
    .await?;
    if inserted.is_none() {
        return Ok(false);
    }
    let reason = EndReason::SpawnFailed { detail: detail.to_owned() };
    journal.before_end(pool, row.machine_id, row.user_id, &row.session_id, &reason).await?;
    // An authentic registration can replace the synthetic terminal row while
    // journalling is in progress. In that case there is no end to publish.
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id=$1 AND machine_uuid=$2 AND user_id=$3 \
          AND status='ended' AND end_reason='spawn_failed' AND end_detail=$4)",
    )
    .bind(&row.session_id)
    .bind(row.machine_id)
    .bind(row.user_id)
    .bind(detail)
    .fetch_one(pool)
    .await
}

/// Record an owned session's terminal state after its host journal accepts it.
///
/// Journal failures propagate before the row update. Ownership predicates,
/// archived-row handling and end-detail truncation are shared by both hosts.
pub async fn persist_session_end(
    pool: &sqlx::PgPool,
    journal: &impl SessionEndJournal,
    machine_id: Uuid,
    user_id: Uuid,
    local_id: &str,
    reason: &EndReason,
) -> Result<bool, sqlx::Error> {
    journal.before_end(pool, machine_id, user_id, local_id, reason).await?;
    // `ended` is sticky: read paths treat it as terminal regardless of
    // heartbeat age, whereas `inactive` would be re-derived to Active from a
    // still-recent heartbeat. Resume can revive the row.
    //
    // The same end reported again changes nothing: a daemon repeats the ends of
    // finished subagents when it starts.
    let flipped = sqlx::query(concat!(
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = $2, \
                 end_detail = $3, ",
        ended_signals!(),
        " WHERE id = $1 AND machine_uuid = $4 AND user_id = $5 \
             AND (status, end_reason, end_detail) IS DISTINCT FROM ('ended', $2, $3) AND ",
        live_sessions_predicate!()
    ))
    .bind(local_id)
    .bind(reason.kind().as_str())
    .bind(reason.detail().map(truncate_end_detail))
    .bind(machine_id)
    .bind(user_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(flipped > 0)
}

#[cfg(test)]
mod tests {
    use super::{LIVE_AFTER_END_GRACE_SECS, LIVE_AFTER_END_WINDOW_SECS, revives_live_after_end};
    use chrono::{Duration, Utc};

    #[test]
    fn the_sql_predicate_uses_the_same_grace() {
        let grace = format!("interval '{LIVE_AFTER_END_GRACE_SECS} seconds'");
        assert!(live_after_end!("s").contains(&grace));
    }

    #[test]
    fn a_heartbeat_within_the_window_after_a_completed_end_revives() {
        let ended = Utc::now();
        for secs in [LIVE_AFTER_END_GRACE_SECS, 120, LIVE_AFTER_END_WINDOW_SECS] {
            let seen = ended + Duration::seconds(secs);
            assert!(
                revives_live_after_end("claude-code", Some("completed"), ended, seen),
                "{secs}"
            );
        }
    }

    #[test]
    fn a_heartbeat_outside_the_window_does_not_revive() {
        let ended = Utc::now();
        for secs in [-5, 0, LIVE_AFTER_END_GRACE_SECS - 1, LIVE_AFTER_END_WINDOW_SECS + 1] {
            let seen = ended + Duration::seconds(secs);
            assert!(
                !revives_live_after_end("claude-code", Some("completed"), ended, seen),
                "{secs}"
            );
        }
    }

    #[test]
    fn only_a_completed_claude_end_is_revived() {
        let ended = Utc::now();
        let seen = ended + Duration::seconds(120);
        assert!(!revives_live_after_end("claude-code", Some("killed"), ended, seen));
        assert!(!revives_live_after_end("claude-code", None, ended, seen));
        assert!(!revives_live_after_end("codex", Some("completed"), ended, seen));
    }
}
