//! Settles dispatches whose answer never came.
//!
//! The server that waited for it, or the dispatcher that owed it, was replaced in between. The
//! dispatcher is asked whether it runs the worker: one it has is followed like any other, one it
//! does not have is reported lost, so that whoever dispatched it can do so again.

use cctui_proto::models::SessionEndReason;
use cctui_proto::ws::DispatcherFrameUp;
use uuid::Uuid;

use crate::dispatch::{DispatchContext, Reconciled, reconcile_unconfirmed};
use crate::dispatch_liveness::{Failure, dispatch_label};
use crate::dispatchers::DispatchHandle;
use crate::dispatchers::enrolled::live_worker;

/// Longer than a dispatch may be held and answered: before that its caller still waits.
const UNANSWERED_SECS: i64 = 180;
/// How long a dispatcher that cannot tell is asked again, and one that answers after all is heard.
const UNKNOWN_SECS: i64 = 3600;
const SWEEP_LIMIT: i64 = 20;

/// The dispatcher has no live worker for it; one that died before it registered is gone too.
pub const LOST: &str = "lost in a restart of cctui: no worker runs it, dispatch it again";
/// The key's worker belongs to another dispatch.
pub const REPLACED: &str =
    "lost in a restart of cctui: another dispatch of the same key is running";
/// The dispatcher could not be asked within [`UNKNOWN_SECS`].
pub const UNKNOWN: &str = "never confirmed: the dispatcher did not say whether a worker started";

#[derive(sqlx::FromRow)]
struct Unanswered {
    request_id: Uuid,
    session_id: String,
    dispatcher_name: String,
    dispatcher_id: Option<Uuid>,
    dedup_key: Option<String>,
    user_id: Option<Uuid>,
    profile: Option<String>,
    /// No session came up and nobody settled it.
    open: bool,
    given_up: bool,
}

#[tracing::instrument(target = "otel", skip_all)]
async fn unanswered(pool: &sqlx::PgPool) -> sqlx::Result<Vec<Unanswered>> {
    sqlx::query_as(
        "SELECT p.request_id, p.session_id, p.dispatcher_name, p.dispatcher_id, p.dedup_key, \
                r.user_id, r.profile, COALESCE(r.outcome = 'pending', false) AS open, \
                p.created_at < now() - make_interval(secs => $2) AS given_up \
         FROM dispatch_pending p LEFT JOIN dispatch_records r ON r.session_id = p.session_id \
         WHERE p.created_at < now() - make_interval(secs => $1) \
           AND NOT (COALESCE(r.outcome = 'failed', false) \
                    AND p.created_at >= now() - make_interval(secs => $2)) \
         ORDER BY p.created_at LIMIT $3",
    )
    .bind(UNANSWERED_SECS as f64)
    .bind(UNKNOWN_SECS as f64)
    .bind(SWEEP_LIMIT)
    .fetch_all(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep(state: &impl DispatchContext) {
    let rows = match unanswered(state.dispatch_pool()).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(%err, "unanswered dispatch sweep query failed");
            return;
        }
    };
    for row in rows {
        if let Err(err) = settle(state, &row).await {
            tracing::warn!(%err, session_id = %row.session_id, "unanswered dispatch not settled");
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %row.session_id))]
async fn settle(state: &impl DispatchContext, row: &Unanswered) -> sqlx::Result<()> {
    let pool = state.dispatch_pool();
    if !row.open {
        sqlx::query("DELETE FROM dispatch_pending WHERE request_id = $1")
            .bind(row.request_id)
            .execute(pool)
            .await?;
        return Ok(());
    }
    let told = match row.dispatcher_id {
        Some(id) => {
            live_worker(
                pool,
                state.dispatch_bus(),
                id,
                &row.dispatcher_name,
                &row.session_id,
                row.dedup_key.as_deref(),
                row.profile.as_deref(),
            )
            .await
        }
        None => Err("it is reached over HTTP".to_owned()),
    };
    match (told, row.dispatcher_id) {
        (Ok(Some(worker)), Some(id)) if runs(&worker.handle, &row.session_id) => {
            adopt(pool, id, row, worker).await
        }
        (Ok(Some(_)), _) => lost(state, row, REPLACED).await,
        (Ok(None), _) => lost(state, row, LOST).await,
        (Err(_), _) if row.given_up => lost(state, row, UNKNOWN).await,
        (Err(err), _) => {
            tracing::info!(session_id = %row.session_id, dispatcher = %row.dispatcher_name, %err,
                "an unanswered dispatch waits for its dispatcher to say what became of it");
            Ok(())
        }
    }
}

/// Whether the worker `handle` names is `session`'s own: a handle that names a session ends in it.
fn runs(handle: &str, session: &str) -> bool {
    let mut parts = handle.splitn(3, '/').skip(2);
    parts.next().is_none_or(|owner| owner == session)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %row.session_id))]
async fn adopt(
    pool: &sqlx::PgPool,
    dispatcher: Uuid,
    row: &Unanswered,
    worker: DispatchHandle,
) -> sqlx::Result<()> {
    let reply = DispatcherFrameUp::DispatchResult {
        request_id: row.request_id,
        session_id: row.session_id.clone(),
        handle: worker.handle,
        namespace: worker.namespace,
        status: Some(if worker.queue_position.is_some() { "queued" } else { "dispatched" }.into()),
        queue_position: worker.queue_position,
        exposure: worker.exposure,
        error: None,
    };
    if matches!(
        reconcile_unconfirmed(pool, dispatcher, &reply).await?,
        Reconciled::Forwarded { .. }
    ) {
        tracing::info!(session_id = %row.session_id, dispatcher = %row.dispatcher_name,
            "an unanswered dispatch has its worker after all");
    }
    Ok(())
}

/// One report per dispatch: only the transition out of `pending` raises it. The pending row stays
/// until [`UNKNOWN_SECS`], so that a worker placed late is still followed.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %row.session_id))]
async fn lost(state: &impl DispatchContext, row: &Unanswered, why: &str) -> sqlx::Result<()> {
    let end = SessionEndReason::SpawnFailed;
    let mut tx = state.dispatch_pool().begin().await?;
    if row.given_up {
        sqlx::query("DELETE FROM dispatch_pending WHERE request_id = $1")
            .bind(row.request_id)
            .execute(&mut *tx)
            .await?;
    }
    let marked = sqlx::query(
        "UPDATE dispatch_records SET outcome = 'failed', end_reason = $2, detail = $3 \
         WHERE session_id = $1 AND outcome = 'pending' \
           AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = $1)",
    )
    .bind(&row.session_id)
    .bind(end.as_str())
    .bind(why)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if marked {
        crate::webhook::queue_death(&mut *tx, &row.session_id, why).await?;
    }
    tx.commit().await?;
    if marked {
        tracing::warn!(session_id = %row.session_id, dispatcher = %row.dispatcher_name,
            "dispatch lost: {why}");
        let label = dispatch_label(state.dispatch_pool(), &row.session_id).await;
        let notice = Failure { session_id: &row.session_id, owner: row.user_id, label: &label };
        state.notify(notice.notification(end, why, false));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::runs;

    #[test]
    fn a_handle_names_whose_worker_it_is() {
        assert!(runs("jobs/cctui-worker-1/mine", "mine"));
        assert!(!runs("jobs/cctui-worker-1/another", "mine"));
        assert!(runs("container/cctui-worker-1", "mine"), "one that names nobody");
    }
}
