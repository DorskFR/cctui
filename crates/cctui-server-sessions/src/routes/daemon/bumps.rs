use std::collections::HashMap;
use std::sync::Mutex;

use crate::followup::nests_under_parent;

/// Session activity waiting for the next [`Bumps::flush`].
#[derive(Default)]
struct PendingBump {
    tool: Option<String>,
    tool_calls: i32,
    reset: bool,
}

/// Heartbeat and tool-activity writes of one daemon connection, coalesced per
/// session so a busy session costs one `sessions` UPDATE per flush instead of
/// one per event.
#[derive(Default)]
pub struct Bumps(Mutex<HashMap<String, PendingBump>>);

impl Bumps {
    fn with(&self, local_id: &str, f: impl FnOnce(&mut PendingBump)) {
        if let Ok(mut pending) = self.0.lock() {
            f(pending.entry(local_id.to_owned()).or_default());
        }
    }

    pub(super) fn heartbeat(&self, local_id: &str) {
        self.with(local_id, |_| {});
    }

    /// Record the activity of an ingested event. A replayed event (not newly
    /// inserted) is history the row already reflects, so it bumps nothing.
    pub(super) fn note_activity(
        &self,
        local_id: &str,
        newly_inserted: bool,
        tool: Option<&str>,
        user_turn: bool,
    ) {
        if !newly_inserted {
            return;
        }
        self.with(local_id, |b| {
            if let Some(tool) = tool {
                b.tool = Some(tool.to_owned());
                b.tool_calls += 1;
            }
            if user_turn {
                b.reset = true;
                b.tool_calls = 0;
            }
        });
    }

    fn take(&self) -> HashMap<String, PendingBump> {
        self.0.lock().map(|mut pending| std::mem::take(&mut *pending)).unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) async fn flush(&self, pool: &sqlx::PgPool) -> u64 {
        self.flush_ids(pool).await.0
    }

    /// [`Self::flush_ids`], then revive the flushed sessions whose worker
    /// outlived a `completed` end (see [`crate::lifecycle::revive_live_after_end`]).
    #[tracing::instrument(target = "otel", skip_all)]
    pub(super) async fn flush_reviving(&self, pool: &sqlx::PgPool, bus: &crate::bus::Bus) -> u64 {
        let (done, ids) = self.flush_ids(pool).await;
        if done > 0
            && let Err(err) = crate::lifecycle::revive_live_after_end(pool, bus, &ids).await
        {
            tracing::warn!(%err, sessions = ids.len(), "live-after-end revive failed");
        }
        done
    }

    /// Write every pending bump in one statement. Each session and its whole
    /// `parent_id` chain get `last_heartbeat` (so a grinding subagent keeps its
    /// parent fresh; the chain stops at a fork or follow-up, and `UNION` ends it
    /// on a `parent_id` cycle) and, after a tool call, `last_tool_at`/`last_tool_name`;
    /// `tool_use_count` is the leaf's own per-turn count. Returns rows updated
    /// and the flushed session ids.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn flush_ids(&self, pool: &sqlx::PgPool) -> (u64, Vec<String>) {
        let pending = self.take();
        if pending.is_empty() {
            return (0, Vec::new());
        }
        let mut ids = Vec::with_capacity(pending.len());
        let mut tools = Vec::with_capacity(pending.len());
        let mut calls = Vec::with_capacity(pending.len());
        let mut resets = Vec::with_capacity(pending.len());
        for (id, bump) in pending {
            ids.push(id);
            tools.push(bump.tool);
            calls.push(bump.tool_calls);
            resets.push(bump.reset);
        }
        let done = sqlx::query(concat!(
            r"WITH RECURSIVE b AS (
                SELECT * FROM unnest($1::text[], $2::text[], $3::int4[], $4::bool[])
                    AS b(id, tool, calls, reset)
            ), chain AS (
                SELECT s.id, CASE WHEN ",
            nests_under_parent!("s"),
            r" THEN s.parent_id END AS parent_id, b.tool
                FROM sessions s JOIN b ON s.id = b.id
                UNION
                SELECT s.id, CASE WHEN ",
            nests_under_parent!("s"),
            r" THEN s.parent_id END, c.tool
                FROM sessions s JOIN chain c ON s.id = c.parent_id
            ), agg AS (
                SELECT id, max(tool) AS tool FROM chain GROUP BY id
            )
            UPDATE sessions SET
                last_heartbeat = now(),
                last_tool_at = CASE WHEN agg.tool IS NULL THEN sessions.last_tool_at ELSE now() END,
                last_tool_name = COALESCE(agg.tool, sessions.last_tool_name),
                tool_use_count = COALESCE(
                    (SELECT CASE WHEN b.reset THEN 0 ELSE sessions.tool_use_count END + b.calls
                     FROM b WHERE b.id = sessions.id),
                    sessions.tool_use_count)
            FROM agg
            WHERE sessions.id = agg.id",
        ))
        .bind(&ids)
        .bind(&tools)
        .bind(&calls)
        .bind(&resets)
        .execute(pool)
        .await;
        match done {
            Ok(done) => (done.rows_affected(), ids),
            Err(err) => {
                tracing::warn!(%err, sessions = ids.len(), "activity bump failed");
                (0, ids)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::daemon::ingest::{backfill, insert_events};
    use crate::routes::daemon::test_support::{
        drop_machines, row_version, seed_machine, seed_owned_session,
    };

    #[tokio::test]
    async fn replaying_stored_events_leaves_the_session_row_alone() {
        let Some(url) = cctui_server_kernel::test_support::db_url("replay_no_bump") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "replay").await;
        let sid = seed_owned_session(&pool, uid, mid).await;
        let n = 500;
        insert_events(&pool, mid, uid, backfill(&sid, n)).await.expect("insert");
        let before = row_version(&pool, &sid).await;

        let bumps = Bumps::default();
        let replay = insert_events(&pool, mid, uid, backfill(&sid, n)).await.expect("replay");
        for seq in replay {
            bumps.note_activity(&sid, seq.is_some(), Some("Bash"), false);
        }
        assert_eq!(bumps.flush(&pool).await, 0, "a replay issues no sessions UPDATE");
        assert_eq!(row_version(&pool, &sid).await, before);

        drop_machines(&pool, &[sid], &[(uid, mid)]).await;
    }

    #[tokio::test]
    async fn live_activity_is_coalesced_into_one_update_per_flush() {
        let Some(url) = cctui_server_kernel::test_support::db_url("coalesced_bumps") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "bumps").await;
        let parent = seed_owned_session(&pool, uid, mid).await;
        let child = seed_owned_session(&pool, uid, mid).await;
        sqlx::query("UPDATE sessions SET parent_id = $2, tool_use_count = 9 WHERE id = $1")
            .bind(&child)
            .bind(&parent)
            .execute(&pool)
            .await
            .expect("link child");

        let bumps = Bumps::default();
        for _ in 0..100 {
            bumps.heartbeat(&child);
        }
        for _ in 0..3 {
            bumps.note_activity(&child, true, Some("Bash"), false);
        }
        bumps.note_activity(&child, true, None, true);
        bumps.note_activity(&child, true, Some("Read"), false);
        assert_eq!(bumps.flush(&pool).await, 2, "one statement updates the leaf and its parent");
        assert_eq!(bumps.flush(&pool).await, 0, "nothing left to write");

        let (count, tool): (i32, Option<String>) =
            sqlx::query_as("SELECT tool_use_count, last_tool_name FROM sessions WHERE id = $1")
                .bind(&child)
                .fetch_one(&pool)
                .await
                .expect("child row");
        assert_eq!(count, 1, "the user turn reset the count before the last tool");
        assert_eq!(tool.as_deref(), Some("Read"));
        let (parent_count, parent_tool): (i32, Option<String>) =
            sqlx::query_as("SELECT tool_use_count, last_tool_name FROM sessions WHERE id = $1")
                .bind(&parent)
                .fetch_one(&pool)
                .await
                .expect("parent row");
        assert_eq!(parent_count, 0, "the parent keeps its own count");
        assert_eq!(parent_tool.as_deref(), Some("Read"));

        drop_machines(&pool, &[child, parent], &[(uid, mid)]).await;
    }

    #[tokio::test]
    async fn a_session_that_is_its_own_parent_does_not_hold_the_flush() {
        let Some(url) = cctui_server_kernel::test_support::db_url("self_parent_bump") else {
            return;
        };
        let options = url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .expect("test db url")
            .options([("statement_timeout", "5s")]);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "self-parent").await;
        let sid = seed_owned_session(&pool, uid, mid).await;
        sqlx::query("UPDATE sessions SET parent_id = id WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("self link");

        let bumps = Bumps::default();
        bumps.heartbeat(&sid);
        assert_eq!(bumps.flush(&pool).await, 1, "an endless query ends in the timeout with 0");

        drop_machines(&pool, &[sid], &[(uid, mid)]).await;
    }

    #[tokio::test]
    async fn a_followup_is_linked_to_its_source_not_nested_under_it() {
        let Some(url) = cctui_server_kernel::test_support::db_url("followup_linked") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (uid, mid) = seed_machine(&pool, "followup").await;
        let source = seed_owned_session(&pool, uid, mid).await;
        let subagent = seed_owned_session(&pool, uid, mid).await;
        let fork = seed_owned_session(&pool, uid, mid).await;
        let first = seed_owned_session(&pool, uid, mid).await;
        let latest = seed_owned_session(&pool, uid, mid).await;
        let latest_child = seed_owned_session(&pool, uid, mid).await;
        for (id, parent, relation, age) in [
            (&subagent, &source, "subagent", 5),
            (&fork, &source, "fork", 4),
            (&first, &source, "followup", 3),
            (&latest, &source, "followup", 2),
            (&latest_child, &latest, "subagent", 1),
        ] {
            sqlx::query(
                "UPDATE sessions SET parent_id = $2, \
                 metadata = jsonb_build_object('relation', $3::text), \
                 registered_at = now() - make_interval(mins => $4), \
                 last_heartbeat = now() - interval '1 hour' WHERE id = $1",
            )
            .bind(id)
            .bind(parent)
            .bind(relation)
            .bind(age)
            .execute(&pool)
            .await
            .expect("link");
        }
        sqlx::query("UPDATE sessions SET last_heartbeat = now() - interval '1 hour' WHERE id = $1")
            .bind(&source)
            .execute(&pool)
            .await
            .expect("age source");

        let nested: Vec<String> = crate::store::sessions::descendants(&pool, &source)
            .await
            .expect("descendants")
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(nested, vec![subagent.clone()], "forks and follow-ups are not descendants");
        assert_eq!(
            crate::followup::next_of(&pool, &source).await.expect("next").as_deref(),
            Some(latest.as_str()),
            "next is the latest follow-up"
        );
        assert_eq!(crate::followup::next_of(&pool, &latest).await.expect("next"), None);

        let bumps = Bumps::default();
        bumps.heartbeat(&latest_child);
        assert_eq!(bumps.flush(&pool).await, 2, "the chain stops at the follow-up");
        let stale: bool = sqlx::query_scalar(
            "SELECT last_heartbeat < now() - interval '30 minutes' FROM sessions WHERE id = $1",
        )
        .bind(&source)
        .fetch_one(&pool)
        .await
        .expect("source row");
        assert!(stale, "a live follow-up does not keep its source fresh");

        drop_machines(&pool, &[latest_child, latest, first, fork, subagent, source], &[(uid, mid)])
            .await;
    }
}
