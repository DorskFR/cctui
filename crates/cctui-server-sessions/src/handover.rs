//! What a follow-up does with the children of the session it continues: a
//! follow-up never stops a running one, and takes along what it can still talk
//! to at the cached price.

use crate::keepalive;
use std::collections::{HashMap, HashSet};

use cctui_proto::adapter::RemoveInitiator;
use cctui_proto::classifier::Bucket;
use cctui_proto::thread::ChildrenHandedOver;
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::store::sessions::Child;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::auto_archive::kept_alive_under;
use crate::context::SessionsContext;
use crate::events::Actor;
use crate::routes::sessions::{ArchiveOutcome, archive_replaced};
use crate::store::sessions::descendants;

#[path = "handover_brief.rs"]
pub mod brief;

/// Why a superseded session is still open.
pub const STILL_WORKING: &str =
    "a subagent is still working inside the session, so it stays open until that is done";

/// Where a follow-up's row keeps its [`ChildrenHandedOver`].
pub const METADATA_KEY: &str = "followup_children";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// Goes under the follow-up. `warm_until`: its cache holds until then.
    Moves { doing: Doing, warm_until: Option<DateTime<Utc>> },
    /// Idle with an expired cache: archived with the source.
    Cold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Working,
    Waiting,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub adapter_id: String,
    pub fate: Fate,
}

/// The direct children of a session about to be superseded.
#[derive(Debug, Clone, Default)]
pub struct Family {
    pub members: Vec<Member>,
    /// A subagent that lives in the session's own process is still running: it
    /// cannot move, so the session must not be stopped.
    pub stuck: bool,
}

impl Family {
    fn moving(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|m| matches!(m.fate, Fate::Moves { .. }))
            .map(|m| m.id.clone())
            .collect()
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    parent_id: Option<String>,
    name: Option<String>,
    working_dir: String,
    pinned: bool,
    archived: bool,
    adapter_id: Option<String>,
    model: Option<String>,
    short_cache: bool,
    tempo: Option<String>,
    agent_state: Option<String>,
    activity: Option<String>,
    soft_limit_reason: Option<String>,
    last_turn_at: Option<DateTime<Utc>>,
}

const ROWS_SQL: &str = concat!(
    "SELECT s.id, s.parent_id, s.session_name AS name, s.working_dir, \
            s.pinned, s.status = 'archived' AS archived, s.adapter_id, s.model, ",
    crate::cold_gate::short_cache_sql!(),
    " AS short_cache, s.tempo, s.agent_state, s.activity, s.soft_limit_reason, \
            (SELECT max(u.created_at) FROM session_token_usage u WHERE u.session_id = s.id) \
              AS last_turn_at \
       FROM sessions s WHERE s.id = ANY($1) \
         AND s.user_id IS NOT DISTINCT FROM (SELECT user_id FROM sessions WHERE id = $2) \
      ORDER BY s.registered_at, s.id"
);

impl Row {
    fn doing(&self, live: bool) -> Doing {
        let bucket = crate::routes::sessions::bucket_from_signals(
            self.tempo.as_deref(),
            self.agent_state.as_deref(),
            self.activity.as_deref(),
            self.soft_limit_reason.as_deref(),
            &[],
            &HashMap::new(),
        );
        match bucket {
            _ if !live => Doing::Idle,
            Bucket::Blocked => Doing::Waiting,
            Bucket::Working | Bucket::Done => Doing::Working,
        }
    }

    /// See [`crate::auto_followup::cold::is_cold`]; no turn yet counts as warm.
    fn cold(&self, now: DateTime<Utc>) -> bool {
        crate::auto_followup::cold::is_cold(self.last_turn_at, now, self.ttl_secs())
    }

    fn ttl_secs(&self) -> u32 {
        keepalive::ttl_secs(self.adapter_id.as_deref(), self.model.as_deref(), self.short_cache)
    }

    fn warm_until(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.last_turn_at
            .map(|at| at + chrono::Duration::seconds(i64::from(self.ttl_secs())))
            .filter(|until| *until > now)
    }
}

/// `pinned` and every session of the tree above one.
fn holding_a_pin<'a>(rows: &'a HashMap<&'a str, &'a Row>) -> HashSet<&'a str> {
    let mut held = HashSet::new();
    for row in rows.values().filter(|r| r.pinned && !r.archived) {
        let mut at = Some(row.id.as_str());
        while let Some(row) = at.and_then(|id| rows.get(id)) {
            if !held.insert(row.id.as_str()) {
                break;
            }
            at = row.parent_id.as_deref();
        }
    }
    held
}

fn sort_out(tree: &[Child], live: &HashSet<String>, rows: &[Row], now: DateTime<Utc>) -> Family {
    let by_id: HashMap<&str, &Row> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let pinned = holding_a_pin(&by_id);
    let direct: HashMap<&str, &Child> =
        tree.iter().filter(|c| c.depth == 1).map(|c| (c.id.as_str(), c)).collect();
    let mut family = Family::default();
    for row in rows.iter().filter(|r| !r.archived) {
        let Some(child) = direct.get(row.id.as_str()) else { continue };
        let is_live = live.contains(&row.id);
        if child.observe_only {
            family.stuck |= is_live;
            continue;
        }
        let stays = !is_live && !pinned.contains(row.id.as_str()) && row.cold(now);
        family.members.push(Member {
            id: row.id.clone(),
            name: row
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| row.working_dir.clone()),
            adapter_id: row.adapter_id.clone().unwrap_or_else(|| "claude-code".to_owned()),
            fate: if stays {
                Fate::Cold
            } else {
                Fate::Moves { doing: row.doing(is_live), warm_until: row.warm_until(now) }
            },
        });
    }
    family
}

/// What becomes of each child of `from` if it is superseded now. Only sessions
/// of its own owner are looked at.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn family(pool: &PgPool, from: &str) -> Result<Family, sqlx::Error> {
    let tree = descendants(pool, from).await?;
    if tree.is_empty() {
        return Ok(Family::default());
    }
    let live = kept_alive_under(pool, &tree).await;
    let ids: Vec<&str> = tree.iter().map(|c| c.id.as_str()).collect();
    let rows: Vec<Row> = sqlx::query_as(ROWS_SQL).bind(&ids).bind(from).fetch_all(pool).await?;
    Ok(sort_out(&tree, &live, &rows, Utc::now()))
}

/// Points `children` at `to`, and the spawn tree rooted at `from` with them,
/// so the tree's budget and count go on instead of starting again.
async fn reparent(
    pool: &PgPool,
    from: &str,
    to: &str,
    children: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let root = cctui_server_kernel::store::spawn_capabilities::get(&mut *tx, from)
        .await?
        .and_then(|cap| cap.tree_root)
        .unwrap_or_else(|| from.to_owned());
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("spawn-tree:{root}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "SELECT 1 FROM sessions t JOIN sessions f ON f.id = $1 \
          WHERE t.id = $2 AND t.user_id IS NOT DISTINCT FROM f.user_id",
    )
    .bind(from)
    .bind(to)
    .fetch_one(&mut *tx)
    .await?;
    let moved: Vec<String> = sqlx::query_scalar(
        "UPDATE sessions c SET parent_id = t.id FROM sessions t \
          WHERE t.id = $2 AND c.id = ANY($1) AND c.parent_id = $3 \
            AND c.user_id IS NOT DISTINCT FROM t.user_id \
         RETURNING c.id",
    )
    .bind(children)
    .bind(to)
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    // A detached session is not a child, but it is still in the quota.
    let detached: Vec<String> = sqlx::query_scalar(
        "UPDATE sessions SET parent_id = $2 \
          WHERE parent_id = $1 AND metadata->>'relation' = $3 AND status <> 'archived' \
         RETURNING id",
    )
    .bind(from)
    .bind(to)
    .bind(cctui_server_kernel::store::sessions::DETACHED)
    .fetch_all(&mut *tx)
    .await?;
    let relinked: Vec<&str> = moved.iter().chain(&detached).map(String::as_str).collect();
    // A harness that picks its own session id leaves the grant under the launch
    // key, which names no session.
    sqlx::query(
        "UPDATE spawn_tree_grants g SET parent_id = $2 WHERE g.parent_id = $3 \
            AND (g.child_id = ANY($1) \
                 OR NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = g.child_id))",
    )
    .bind(&relinked)
    .bind(to)
    .bind(from)
    .execute(&mut *tx)
    .await?;
    if root == from {
        sqlx::query("UPDATE spawn_tree_grants SET root_id = $2 WHERE root_id = $1")
            .bind(from)
            .bind(to)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE session_spawn_capabilities \
                SET capability = jsonb_set(capability, '{tree_root}', to_jsonb($2::text)) \
              WHERE capability->>'tree_root' = $1",
        )
        .bind(from)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(moved)
}

/// The daemon keeps who a child reports to; without this a reattach from the
/// new parent is refused as a stranger's.
pub async fn tell_owner<S: SessionsContext>(state: &S, child: &str, parent: Option<&str>) {
    let told = match crate::bus::resolve_session(state.pool(), child).await {
        Ok((_, machine)) => {
            let frame = DaemonFrameDown::ChildOwner {
                child: child.to_owned(),
                parent: parent.map(str::to_owned),
            };
            state.bus().command_daemon_for_session(machine, child, frame).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = told {
        tracing::warn!(%child, error = %e, "the daemon was not told who the child reports to");
    }
}

/// Moves the children of `from` that go along under `to`. The flag says that a
/// subagent keeps `from` from being stopped.
pub async fn hand_over<S: SessionsContext>(
    state: &S,
    from: &str,
    to: &str,
) -> Result<(ChildrenHandedOver, bool), sqlx::Error> {
    let family = family(state.pool(), from).await?;
    let going = family.moving();
    let moved = reparent(state.pool(), from, to, &going).await?;
    {
        let mut registry = state.registry().write().await;
        for id in &moved {
            if let Some(handle) = registry.get_mut(id) {
                handle.session.parent_id = Some(to.to_owned());
            }
        }
    }
    for id in &moved {
        tell_owner(state, id, Some(to)).await;
    }
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let handed = ChildrenHandedOver {
        moved: count(moved.len()),
        archived: count(family.members.len() - going.len()),
    };
    if !moved.is_empty() {
        tracing::info!(%from, %to, children = moved.len(), "children moved to the follow-up");
    }
    Ok((handed, family.stuck || moved.len() < going.len()))
}

/// Whether a subagent living in the process of `id` is still running.
pub async fn works_inside<S: SessionsContext>(state: &S, id: &str) -> Result<bool, sqlx::Error> {
    Ok(family(state.pool(), id).await?.stuck)
}

/// A follow-up that registers after its parent was archived, as a timer's does,
/// takes over the children that archive left running and the questions it left open.
pub async fn adopt_orphans<S: SessionsContext>(state: &S, followup: &str) {
    let parent: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT p.id FROM sessions f JOIN sessions p ON p.id = f.parent_id \
          WHERE f.id = $1 AND f.metadata->>'relation' = 'followup' AND p.status = 'archived'",
    )
    .bind(followup)
    .fetch_optional(state.pool())
    .await;
    let adopted = match parent {
        Ok(Some(parent)) => {
            if let Err(e) = pass_on_questions(state.pool(), &parent, followup).await {
                tracing::warn!(%followup, error = %e, "could not take over the open questions");
            }
            hand_over(state, &parent, followup).await.map(drop)
        }
        Ok(None) => return,
        Err(e) => Err(e),
    };
    if let Err(e) = adopted {
        tracing::warn!(%followup, error = %e, "could not take over the parent's children");
    }
}

/// The messages still to be delivered into `from`, those the user has yet to
/// decide on, and the wake it set itself reach `to`: an archived session gets
/// none of them and shows none.
async fn pass_on_what_is_to_come(
    tx: &mut sqlx::PgConnection,
    from: &str,
    to: &str,
) -> Result<(), sqlx::Error> {
    let (old_lane, new_lane) =
        (crate::inbox::session_lane_key(from), crate::inbox::session_lane_key(to));
    sqlx::query(
        "INSERT INTO inbox_lanes (user_id, key, session_id, paused, paused_reason) \
         SELECT l.user_id, $2, $3, l.paused, l.paused_reason FROM inbox_lanes l \
          WHERE l.key = $1 AND EXISTS (SELECT 1 FROM inbox_events e \
                WHERE e.lane_id = l.id AND (e.status IN ('pending', 'claimed') \
                    OR e.status = 'dead' AND e.payload->>'kind' = 'scheduled_message')) \
         ON CONFLICT (user_id, key) DO NOTHING",
    )
    .bind(&old_lane)
    .bind(&new_lane)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    // One being delivered is settled by its claim, whatever lane it is on.
    sqlx::query(
        "UPDATE inbox_events e SET lane_id = new.id, \
                parent_session_id = CASE WHEN e.parent_session_id = $3 THEN $4 \
                                         ELSE e.parent_session_id END \
           FROM inbox_lanes old JOIN inbox_lanes new ON new.user_id = old.user_id AND new.key = $2 \
          WHERE old.key = $1 AND e.lane_id = old.id AND (e.status IN ('pending', 'claimed') \
                OR e.status = 'dead' AND e.payload->>'kind' = 'scheduled_message') \
            AND NOT EXISTS (SELECT 1 FROM inbox_events had WHERE had.lane_id = new.id \
                AND had.source = e.source AND had.source_id = e.source_id)",
    )
    .bind(&old_lane)
    .bind(&new_lane)
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "WITH timer AS (DELETE FROM session_timers \
                         WHERE session_id = $1 AND timer_at IS NOT NULL AND sent_wake IS NULL \
                         RETURNING timer_at, timer_prompt, timer_ticks) \
         INSERT INTO session_timers (session_id, timer_at, timer_prompt, timer_ticks) \
         SELECT $2, timer_at, timer_prompt, timer_ticks FROM timer \
         ON CONFLICT (session_id) DO UPDATE \
            SET timer_at = EXCLUDED.timer_at, timer_prompt = EXCLUDED.timer_prompt \
          WHERE session_timers.timer_at IS NULL",
    )
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await
    .map(drop)
}

/// The pin, everything still open for the user and what is still to come go
/// over to the follow-up.
async fn pass_on(pool: &sqlx::PgPool, from: &str, to: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let was_pinned = sqlx::query(
        "UPDATE sessions SET pinned = false, pinned_at = NULL WHERE id = $1 AND pinned",
    )
    .bind(from)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if was_pinned {
        sqlx::query("UPDATE sessions SET pinned = true, pinned_at = now() WHERE id = $1")
            .bind(to)
            .execute(&mut *tx)
            .await?;
    }
    move_questions(&mut tx, from, to, false).await?;
    pass_on_what_is_to_come(&mut tx, from, to).await?;
    tx.commit().await
}

/// Of an archived session only what the user still sees: the rest was closed
/// with it.
async fn pass_on_questions(pool: &sqlx::PgPool, from: &str, to: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    move_questions(&mut tx, from, to, true).await?;
    tx.commit().await
}

/// What `from` still asks the user, and the notices of it.
async fn move_questions(
    tx: &mut sqlx::PgConnection,
    from: &str,
    to: &str,
    with_notice: bool,
) -> Result<(), sqlx::Error> {
    let actions: Vec<String> = sqlx::query_scalar(
        "UPDATE session_user_actions SET session_id = $2 \
          WHERE session_id = $1 AND status = 'open' \
            AND (NOT $3 OR EXISTS (SELECT 1 FROM notifications n \
                 WHERE n.subject_kind = 'user_action' \
                   AND n.subject_id = session_user_actions.id::text \
                   AND n.state IN ('pending', 'delivered', 'read'))) \
         RETURNING id::text",
    )
    .bind(from)
    .bind(to)
    .bind(with_notice)
    .fetch_all(&mut *tx)
    .await?;
    // Before the archive, which closes the notices of the session it archives.
    sqlx::query(
        "UPDATE notifications SET session_id = $2 WHERE session_id = $1 \
            AND (subject_kind = 'user_action' AND subject_id = ANY($3) \
                 OR collapse_key LIKE 'inbox_dead:%') \
            AND state IN ('pending', 'delivered', 'read')",
    )
    .bind(from)
    .bind(to)
    .bind(&actions)
    .execute(&mut *tx)
    .await
    .map(drop)
}

/// Best-effort: the line in the conversation then shows no count.
async fn record(pool: &PgPool, to: &str, handed: ChildrenHandedOver) {
    if let Err(e) = sqlx::query(
        "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) \
                || jsonb_build_object($2::text, $3::jsonb) WHERE id = $1",
    )
    .bind(to)
    .bind(METADATA_KEY)
    .bind(sqlx::types::Json(handed))
    .execute(pool)
    .await
    {
        tracing::warn!(session_id = %to, error = %e, "could not record the children taken over");
    }
}

/// A child that started working after [`hand_over`] looked was spared by the
/// archive; it moves too.
async fn take_the_woken<S: SessionsContext>(
    state: &S,
    from: &str,
    to: &str,
    handed: ChildrenHandedOver,
) -> ChildrenHandedOver {
    match hand_over(state, from, to).await {
        Ok((late, _)) => ChildrenHandedOver {
            moved: handed.moved + late.moved,
            archived: handed.archived.saturating_sub(late.moved),
        },
        Err(e) => {
            tracing::warn!(%from, %to, error = %e, "children that woke late stay behind");
            handed
        }
    }
}

/// How the session a follow-up continues was left.
#[derive(Debug, Default)]
pub struct Superseded {
    pub archived: bool,
    /// Why it is still open.
    pub error: Option<String>,
    pub children: Option<ChildrenHandedOver>,
}

/// Archives `from` once `to` has taken over the children that go along.
///
/// Its pin and what is open for the user go too. It stays open for a subagent
/// in its process, and is archived on its own when that is done.
pub async fn archive_superseded<S: SessionsContext>(
    state: &S,
    from: &str,
    to: &str,
    initiator: RemoveInitiator,
    actor: Actor,
) -> Superseded {
    let failed = |children, e: sqlx::Error| Superseded {
        archived: false,
        error: Some(e.to_string()),
        children,
    };
    let (handed, stays) = match hand_over(state, from, to).await {
        Ok(done) => done,
        Err(e) => return failed(None, e),
    };
    let moved = ChildrenHandedOver { archived: 0, ..handed }.shown();
    if let Err(e) = pass_on(state.pool(), from, to).await {
        return failed(moved, e);
    }
    let left = if stays {
        match crate::auto_archive::arm_superseded(state.pool(), from).await {
            Ok(_) => Superseded {
                archived: false,
                error: Some(STILL_WORKING.to_owned()),
                children: moved,
            },
            Err(e) => failed(moved, e),
        }
    } else {
        match archive_replaced(state, from, initiator, actor).await {
            Ok(ArchiveOutcome::Archived) => {
                let children = take_the_woken(state, from, to, handed).await.shown();
                Superseded { archived: true, error: None, children }
            }
            Ok(ArchiveOutcome::SkippedPinned) => Superseded {
                archived: false,
                error: Some(crate::followup_op::PINNED.to_owned()),
                children: moved,
            },
            Err(e) => failed(moved, e),
        }
    };
    if left.archived {
        crate::cold_hold::pass_on(state, from, to).await;
    }
    if let Some(children) = left.children {
        record(state.pool(), to, children).await;
    }
    left
}
