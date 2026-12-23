//! What a follow-up does with the children of the session it continues: a
//! follow-up never stops a running one.

use cctui_proto::adapter::RemoveInitiator;

use crate::auto_archive::kept_alive_under;
use crate::context::SessionsContext;
use crate::events::Actor;
use crate::routes::sessions::{ArchiveOutcome, archive_one};
use crate::store::sessions::descendants;

/// Why a superseded session is still open.
pub const STILL_WORKING: &str =
    "a subagent is still working inside the session, so it stays open until that is done";

/// Moves the running child sessions of `from` under `to`. True when a subagent
/// that lives in the process of `from` is still running: it cannot move, so
/// `from` must not be stopped.
pub async fn hand_over<S: SessionsContext>(
    state: &S,
    from: &str,
    to: &str,
) -> Result<bool, sqlx::Error> {
    let tree = descendants(state.pool(), from).await?;
    let live = kept_alive_under(state.pool(), &tree).await;
    let direct = || tree.iter().filter(|c| c.depth == 1 && live.contains(&c.id));
    let stuck = direct().any(|c| c.observe_only);
    let own: Vec<String> = direct().filter(|c| !c.observe_only).map(|c| c.id.clone()).collect();
    if own.is_empty() {
        return Ok(stuck);
    }
    let moved: Vec<String> = sqlx::query_scalar(
        "UPDATE sessions c SET parent_id = t.id FROM sessions t \
          WHERE t.id = $2 AND c.id = ANY($1) AND c.parent_id = $3 \
            AND c.user_id IS NOT DISTINCT FROM t.user_id \
         RETURNING c.id",
    )
    .bind(&own)
    .bind(to)
    .bind(from)
    .fetch_all(state.pool())
    .await?;
    {
        let mut registry = state.registry().write().await;
        for id in &moved {
            if let Some(handle) = registry.get_mut(id) {
                handle.session.parent_id = Some(to.to_owned());
            }
        }
    }
    tracing::info!(%from, %to, children = moved.len(), "running children moved to the follow-up");
    Ok(stuck || moved.len() < own.len())
}

/// Whether a subagent living in the process of `id` is still running.
pub async fn works_inside<S: SessionsContext>(state: &S, id: &str) -> Result<bool, sqlx::Error> {
    let tree = descendants(state.pool(), id).await?;
    let live = kept_alive_under(state.pool(), &tree).await;
    Ok(tree.iter().any(|c| c.depth == 1 && c.observe_only && live.contains(&c.id)))
}

/// A follow-up that registers after its parent was archived, as a timer's does,
/// takes over the children that archive left running.
pub async fn adopt_orphans<S: SessionsContext>(state: &S, followup: &str) {
    let parent: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT p.id FROM sessions f JOIN sessions p ON p.id = f.parent_id \
          WHERE f.id = $1 AND f.metadata->>'relation' = 'followup' AND p.status = 'archived'",
    )
    .bind(followup)
    .fetch_optional(state.pool())
    .await;
    let adopted = match parent {
        Ok(Some(parent)) => hand_over(state, &parent, followup).await.map(drop),
        Ok(None) => return,
        Err(e) => Err(e),
    };
    if let Err(e) = adopted {
        tracing::warn!(%followup, error = %e, "could not take over the parent's children");
    }
}

/// The pin and everything still open for the user go over to the follow-up.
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
    let actions: Vec<String> = sqlx::query_scalar(
        "UPDATE session_user_actions SET session_id = $2 \
          WHERE session_id = $1 AND status = 'open' RETURNING id::text",
    )
    .bind(from)
    .bind(to)
    .fetch_all(&mut *tx)
    .await?;
    // Before the archive, which closes the notices of the session it archives.
    sqlx::query(
        "UPDATE notifications SET session_id = $2 WHERE session_id = $1 \
            AND subject_kind = 'user_action' AND subject_id = ANY($3) \
            AND state IN ('pending', 'delivered', 'read')",
    )
    .bind(from)
    .bind(to)
    .bind(&actions)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// Archives `from` once `to` has taken over its running children, its pin and
/// what is open for the user. `None` when it stays open for a subagent; it is
/// then archived on its own when that is done.
pub async fn archive_superseded<S: SessionsContext>(
    state: &S,
    from: &str,
    to: &str,
    initiator: RemoveInitiator,
    actor: Actor,
) -> Result<Option<ArchiveOutcome>, sqlx::Error> {
    let stays = hand_over(state, from, to).await?;
    pass_on(state.pool(), from, to).await?;
    if stays {
        crate::auto_archive::arm(state.pool(), from, true).await?;
        return Ok(None);
    }
    archive_one(state, from, false, initiator, actor).await.map(Some)
}
