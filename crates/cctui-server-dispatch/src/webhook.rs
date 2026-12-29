//! Server-emitted completion webhooks detect workers lost before their exit trap.
//!
//! Covers the cases the worker's `REPLY_URL` exit-trap cannot cover (OOM/SIGKILL, never registered,
//! connection lost past grace). The worker's own payload stays the verdict; the
//! server only ever sends `status:"failed"` with a reason.
//!
//! At dispatch, [`register`] writes a `pending` row keyed on the pre-minted
//! `session_id`. The reaper's [`sweep`] resolves each row via [`decide`]: a
//! clean `SessionEnded` supersedes it; a never-registered session is probed
//! through its dispatcher, and only `Failed`/`Gone` (plus the never-launched and
//! archive backstops) fire, with backoff and dead-lettering after `MAX_ATTEMPTS`.
//!
//! A declared session outcome is delivered through the same row: [`queue_outcome`]
//! freezes its body before any death verdict, and the sweep posts it.
//!
//! Wire shape: `{ task_id, status:"failed", error }`, or [`outcome_payload`]. With
//! a per-target `secret` the body is signed HMAC-SHA256 in
//! `X-CCTUI-Signature: sha256=<hex>`.

use std::sync::OnceLock;
use std::time::Duration;

use cctui_proto::api::outcome::DeclareOutcomeRequest;
use cctui_proto::backoff::Backoff;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::dispatch::{DispatchContext, DispatchEvent, DispatchNotification};
use crate::dispatchers::HandleStatus;
use cctui_server_kernel::store::sessions::SessionRowStatus;

type HmacSha256 = Hmac<Sha256>;

/// How long to wait before re-polling a dispatcher for a still-running workload.
/// Separate from delivery backoff — a liveness poll that says
/// "running" must not consume the delivery retry budget.
const POLL_INTERVAL_SECS: i64 = 30;

/// Retry budget before dead-lettering, sized so the schedule below spans over
/// two hours: a receiver down for an hour must recover, not dead-letter.
const MAX_ATTEMPTS: i32 = 11;

/// Delivery retry schedule: 10 s doubling to a 1 h cap, jittered so a receiver
/// coming back from an outage is not hit by every pending row at once. The first
/// retry stays seconds away for a transient blip; [`MAX_ATTEMPTS`] carries the
/// total reach past two hours.
const fn retry_schedule() -> Backoff {
    Backoff::new(Duration::from_secs(10), Duration::from_hours(1))
}

pub use cctui_server_kernel::outbound::OutboundUrlError as NotifyUrlError;

/// How long a callback is polled for a run that has neither a session nor a
/// workload handle: past any queue or start-up, nothing is coming.
const UNPLACED_MAX_DAYS: i64 = 2;

/// Rows fetched per sweep, and how many of them are processed at once.
const SWEEP_LIMIT: i64 = 50;
const DELIVERY_CONCURRENCY: usize = 8;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// Fail-closed SSRF guard: requires `https` and refuses a host that is
/// cluster-local, resolves to an internal address, or does not resolve, unless
/// the operator allows that host and port.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn validate_notify_url(raw: &str) -> Result<(), NotifyUrlError> {
    use cctui_server_kernel::outbound::{validate_outbound_url, webhook_allowlist};
    validate_outbound_url(raw, &webhook_allowlist()).await
}

/// No redirects and guarded DNS, so neither a 3xx nor a rebound name can move
/// the POST onto an internal address after registration vetted the URL.
fn delivery_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        cctui_server_kernel::outbound::guarded_client(
            cctui_server_kernel::outbound::webhook_allowlist,
        )
    })
}

/// Register a pending completion webhook for a dispatched session.
///
/// No-op when `notify_url` is absent. Idempotent on the `session_id` unique
/// constraint, so a re-dispatch with the same id refreshes the target rather
/// than duplicating. `task_id` falls back to the session id when the dispatch
/// payload carries none, so the receiver always gets a correlation key.
///
/// Best-effort: a failure here is logged and swallowed — it must never block an
/// otherwise-valid dispatch (the `REPLY_URL` trap still covers completion during
/// migration).
///
/// A `death_only` target is the dispatch's `reply_url`: it never receives a
/// declared outcome, and a 4xx from it ends the row, since the worker's own
/// callback may already have consumed it.
///
/// The callback of another user stays, unless an admin takes the session over.
///
/// Returns when a new callback was written, for [`forget_unplaced`]; `None` when
/// the session had one.
#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %ctx.user_id, death_only = death_only)
)]
pub async fn register(
    state: &impl DispatchContext,
    session_id: &str,
    ctx: &cctui_server_kernel::auth::AuthContext,
    notify_url: &str,
    notify_secret: Option<&str>,
    task_id: &str,
    death_only: bool,
) -> Option<DateTime<Utc>> {
    if let Err(reason) = validate_notify_url(notify_url).await {
        tracing::warn!(%session_id, "refusing completion webhook with unsafe notify_url: {reason}");
        state.notify(refused_callback(session_id, ctx.user_id, notify_url, &reason));
        return None;
    }
    let res: Result<Option<(DateTime<Utc>, bool)>, sqlx::Error> = sqlx::query_as(
        "INSERT INTO session_webhooks \
           (session_id, user_id, notify_url, secret, task_id, death_only) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (session_id) DO UPDATE SET \
           notify_url = EXCLUDED.notify_url, \
           secret = EXCLUDED.secret, \
           task_id = EXCLUDED.task_id, \
           user_id = EXCLUDED.user_id, \
           death_only = EXCLUDED.death_only, \
           created_at = clock_timestamp() \
         WHERE $7 OR session_webhooks.user_id = EXCLUDED.user_id \
         RETURNING created_at, xmax = 0",
    )
    .bind(session_id)
    .bind(ctx.user_id)
    .bind(notify_url)
    .bind(notify_secret)
    .bind(task_id)
    .bind(death_only)
    .bind(ctx.is_admin())
    .fetch_optional(state.dispatch_pool())
    .await;
    match res {
        Ok(None) => {
            tracing::warn!(%session_id, "the session has a callback already, which stays");
            None
        }
        Ok(Some((written_at, new))) => {
            tracing::info!(%session_id, new, "registered completion webhook");
            new.then_some(written_at)
        }
        Err(e) => {
            tracing::warn!(%session_id, "failed to register completion webhook: {e}");
            None
        }
    }
}

/// Whether the session's callback is already taken by an earlier run: sent,
/// closed, or frozen and waiting to be sent.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn is_spent(pool: &sqlx::PgPool, session_id: &str) -> bool {
    let spent: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
        "SELECT state <> 'pending' OR payload IS NOT NULL FROM session_webhooks \
         WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await;
    match spent {
        Ok(spent) => spent.unwrap_or(false),
        Err(e) => {
            tracing::warn!(%session_id, "completion webhook lookup failed: {e}");
            false
        }
    }
}

/// Arm a spent callback again for a fresh run under the same session id, so
/// that run reports its own result.
///
/// Call it only once the run is placed: a dispatch that joined the earlier run
/// must not make that run report twice. A delivery of the old body still under
/// way no longer settles the row. Best-effort, like [`register`].
///
/// Only the callback of `owner`, who dispatched the run: its result is nobody
/// else's.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn rearm(pool: &sqlx::PgPool, session_id: &str, owner: uuid::Uuid) {
    let res = sqlx::query(
        "UPDATE session_webhooks \
         SET state = 'pending', payload = NULL, attempts = 0, last_error = NULL, sent_at = NULL, \
             next_attempt_at = now() + ($2 || ' seconds')::interval \
         WHERE session_id = $1 AND user_id = $3",
    )
    .bind(session_id)
    .bind(POLL_INTERVAL_SECS.to_string())
    .bind(owner)
    .execute(pool)
    .await;
    if let Err(e) = res {
        tracing::warn!(%session_id, "completion webhook of a second run not armed: {e}");
    }
}

/// A claimed row stays invisible to other sweeps for this long, past a full
/// pass; a pass that dies mid-row leaves it to be retried after the lease.
const CLAIM_LEASE_SECS: i64 = 300;

/// A session that ended before its current workload was placed is an earlier
/// run under the same id, and says nothing about this one.
const CLAIM_SQL: &str = "\
    WITH claimed AS ( \
        UPDATE session_webhooks q \
        SET next_attempt_at = now() + ($1 || ' seconds')::interval \
        WHERE q.id IN ( \
            SELECT id FROM session_webhooks \
            WHERE state = 'pending' AND next_attempt_at <= now() \
            ORDER BY (payload IS NULL), next_attempt_at \
            LIMIT $2 \
            FOR UPDATE SKIP LOCKED) \
        RETURNING q.id, q.session_id, q.user_id, q.notify_url, q.secret, q.task_id, \
                  q.attempts, q.payload, q.death_only) \
    SELECT c.id, c.session_id, c.user_id, c.notify_url, c.secret, c.task_id, c.attempts, \
           s.status AS session_status, s.end_reason, s.end_detail, \
           dh.dispatcher_name, dh.handle, c.payload, c.death_only \
    FROM claimed c \
    LEFT JOIN dispatch_handles dh ON dh.session_id = c.session_id \
    LEFT JOIN sessions s ON s.id = c.session_id \
        AND (s.ended_at IS NULL OR dh.created_at IS NULL OR s.ended_at >= dh.created_at)";

#[tracing::instrument(target = "otel", skip_all)]
async fn claim_due(pool: &sqlx::PgPool) -> sqlx::Result<Vec<PendingRow>> {
    sqlx::query_as(CLAIM_SQL)
        .bind(CLAIM_LEASE_SECS.to_string())
        .bind(SWEEP_LIMIT)
        .fetch_all(pool)
        .await
}

/// A pending webhook joined to its session's current status and dispatch handle.
#[derive(sqlx::FromRow)]
struct PendingRow {
    id: uuid::Uuid,
    session_id: String,
    user_id: Option<uuid::Uuid>,
    notify_url: String,
    secret: Option<String>,
    task_id: String,
    attempts: i32,
    /// The session's current status, if a `sessions` row exists. `None` for a
    /// dispatched session whose worker never registered (pod crashlooped / never
    /// started) — exactly the case the dispatcher poll below resolves.
    session_status: Option<String>,
    end_reason: Option<String>,
    end_detail: Option<String>,
    /// The owning dispatcher's name + opaque handle, if one was
    /// persisted at dispatch. `None` for the http escape-hatch.
    dispatcher_name: Option<String>,
    handle: Option<String>,
    /// The frozen payload once we've decided to fire; `None` until then.
    payload: Option<serde_json::Value>,
    death_only: bool,
}

/// Build the lifecycle-only death payload. The server webhook is a
/// *death-detector*: it only ever fires for a run that did NOT complete, so the
/// status is always `failed`. The real verdict of a clean run is delivered by
/// the worker's own `REPLY_URL` callback and never touches the server.
///
/// Preserves the `REPLY_URL` wire shape: `{ task_id, status:"failed", error }`.
fn build_payload(task_id: &str, reason: &str) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("task_id".into(), serde_json::Value::String(task_id.to_string()));
    obj.insert("status".into(), serde_json::Value::String("failed".into()));
    obj.insert("error".into(), serde_json::Value::String(reason.to_string()));
    serde_json::Value::Object(obj)
}

/// The callback body of a declared outcome: the same for every harness and
/// every source, and a superset of the legacy `{ task_id, status, error,
/// message }` verdict.
#[must_use]
pub fn outcome_payload(
    task_id: &str,
    session_id: &str,
    outcome: &DeclareOutcomeRequest,
) -> serde_json::Value {
    let message = outcome
        .body
        .as_deref()
        .map_or_else(|| outcome.headline.clone(), |body| format!("{}\n\n{body}", outcome.headline));
    let error = (outcome.status.callback_status() == "failed").then(|| outcome.headline.clone());
    serde_json::json!({
        "kind": "outcome",
        "task_id": task_id,
        "session_id": session_id,
        "status": outcome.status.callback_status(),
        "error": error,
        "message": message,
        "outcome": {
            "status": outcome.status.as_str(),
            "headline": outcome.headline,
            "body": outcome.body,
            "evidence": outcome.evidence,
        },
    })
}

/// Freeze a declared outcome as the session's completion callback, due now.
///
/// The first declaration wins, and a death verdict already frozen stands. A
/// row the sweep superseded is revived: an outcome is always delivered.
/// `false` when the session has no webhook, only a death-only one, or its
/// callback is already taken.
///
/// # Errors
/// The update failed.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn queue_outcome(
    pool: &sqlx::PgPool,
    session_id: &str,
    outcome: &DeclareOutcomeRequest,
) -> sqlx::Result<bool> {
    let payload = outcome_payload("", session_id, outcome);
    let res = sqlx::query(
        "UPDATE session_webhooks \
         SET payload = jsonb_set($2::jsonb, '{task_id}', to_jsonb(task_id)), \
             state = 'pending', attempts = 0, last_error = NULL, next_attempt_at = now() \
         WHERE session_id = $1 AND payload IS NULL AND NOT death_only \
           AND state IN ('pending', 'superseded')",
    )
    .bind(session_id)
    .bind(&payload)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Freeze the death of a run that has neither a session nor a workload as its callback, due now.
///
/// # Errors
/// The update failed.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub(crate) async fn queue_death(
    exec: impl sqlx::PgExecutor<'_>,
    session_id: &str,
    reason: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE session_webhooks \
         SET payload = jsonb_set($2::jsonb, '{task_id}', to_jsonb(task_id)), next_attempt_at = now() \
         WHERE session_id = $1 AND payload IS NULL AND state = 'pending'",
    )
    .bind(session_id)
    .bind(build_payload("", reason))
    .execute(exec)
    .await
    .map(drop)
}

/// Hex HMAC-SHA256 of `body` under `secret`, for the `X-CCTUI-Signature` header.
fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// What the sweep should do with one pending row this cycle.
enum Outcome {
    /// The run died without a conclusion — fire the death callback with reason.
    Fire(String),
    /// The worker owns the callback (clean exit → its `REPLY_URL` trap delivered
    /// the verdict). Close the row without firing.
    Supersede,
    /// Still alive / not yet decidable — re-poll on the next sweep.
    Wait,
}

/// The fate of an archived run: how it ended before it was archived decides,
/// as it would have unarchived.
///
/// One archived while running, or for its silence, is the time-based backstop
/// for when no dispatcher poll resolved it first.
fn archived(end_reason: Option<&str>, end_detail: Option<&str>) -> Outcome {
    match end_reason {
        Some(reason @ ("oom_killed" | "spawn_failed" | "crashed")) => {
            Outcome::Fire(end_detail.unwrap_or(reason).to_owned())
        }
        None | Some("reaped_inactive" | "daemon_lost" | "machine_offline") => Outcome::Fire(
            "session ended without a completion signal (timed out / crashed / connection lost)"
                .into(),
        ),
        Some(_) => Outcome::Supersede,
    }
}

/// Decide a pending row's fate. The server is a death-detector: it
/// fires only for runs that did NOT complete. A clean `SessionEnded` (the
/// worker reached its exit trap and `POSTed` `REPLY_URL`) is superseded; a session
/// that never registered is resolved by asking the owning dispatcher whether its
/// workload is still alive.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(webhook_id = %row.id, session_id = %row.session_id)
)]
async fn decide(state: &impl DispatchContext, row: &PendingRow) -> Outcome {
    match row.session_status.as_deref().and_then(SessionRowStatus::parse) {
        // A server-observed failure does not prove the worker reached its exit
        // trap. In particular, an OOM kill cannot deliver the worker callback.
        Some(SessionRowStatus::Ended)
            if matches!(
                row.end_reason.as_deref(),
                Some("oom_killed" | "spawn_failed" | "crashed")
            ) =>
        {
            return Outcome::Fire(
                row.end_detail.clone().or_else(|| row.end_reason.clone()).unwrap(),
            );
        }
        // Transport loss can recover; ask the executor before declaring death.
        Some(SessionRowStatus::Ended)
            if matches!(row.end_reason.as_deref(), Some("daemon_lost" | "machine_offline")) => {}
        // Preserve clean completion, explicit cancellation and legacy rows
        // without an end reason: their worker owns the callback.
        Some(SessionRowStatus::Ended) => return Outcome::Supersede,
        // Dispatch never launched a runtime: no worker, no callback ever.
        Some(SessionRowStatus::Failed) => return Outcome::Fire("dispatch never launched".into()),
        Some(SessionRowStatus::Archived) => {
            return archived(row.end_reason.as_deref(), row.end_detail.as_deref());
        }
        // Non-terminal (active/inactive) or no session row at all (worker never
        // registered — crashloop/never-started): fall through to the dispatcher
        // liveness probe.
        _ => {}
    }

    let (Some(name), Some(handle)) = (row.dispatcher_name.as_deref(), row.handle.as_deref()) else {
        // No persisted handle (http escape-hatch, or a dispatch) —
        // nothing to probe; the time-based archive path is the only backstop.
        return Outcome::Wait;
    };
    let Some(dispatcher) = crate::dispatch_liveness::dispatcher_for(state, row.user_id, name).await
    else {
        // Dispatcher gone/unreachable — wait; archive backstop still applies.
        return Outcome::Wait;
    };
    match dispatcher.status(handle).await {
        Ok(HandleStatus::Complete) => Outcome::Supersede,
        Ok(HandleStatus::Failed(reason)) => {
            Outcome::Fire(reason.unwrap_or_else(|| "workload failed".into()))
        }
        Ok(HandleStatus::Gone) => {
            Outcome::Fire("workload no longer exists (crashed / evicted before reporting)".into())
        }
        // Still running, or the dispatcher can't introspect (http) / a transient
        // error — wait.
        Ok(HandleStatus::Running | HandleStatus::Queued(_)) | Err(_) => Outcome::Wait,
    }
}

/// One reaper-cadence sweep of the completion-webhook outbox.
///
/// For each due `pending` row: a row with a frozen payload is a delivery retry
/// (POST it). Otherwise [`decide`] resolves the run's fate — `Fire` freezes the
/// death payload and POSTs it (2xx → `sent`, else backoff/dead-letter);
/// `Supersede` closes the row (the worker's own callback owns the verdict);
/// `Wait` re-polls on the next sweep. Best-effort and self-healing.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep(state: &impl DispatchContext) {
    let rows = match claim_due(state.dispatch_pool()).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("completion-webhook sweep query failed: {e}");
            return;
        }
    };

    for_each_bounded(rows, DELIVERY_CONCURRENCY, |row| process(state, row)).await;
}

async fn for_each_bounded<T, F, Fut>(items: Vec<T>, limit: usize, f: F)
where
    F: FnMut(T) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    use futures_util::StreamExt;
    futures_util::stream::iter(items).for_each_concurrent(limit, f).await;
}

#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(webhook_id = %row.id, session_id = %row.session_id)
)]
async fn process(state: &impl DispatchContext, row: PendingRow) {
    // A frozen payload means we already decided to fire — this is a retry.
    if let Some(payload) = row.payload.clone() {
        deliver(state, &row, &payload).await;
        return;
    }

    match decide(state, &row).await {
        Outcome::Fire(reason) => {
            let payload = build_payload(&row.task_id, &reason);
            // Freeze the payload so a later state change can't rewrite the
            // body mid-retry and a server restart re-uses the same bytes.
            let frozen = sqlx::query(
                "UPDATE session_webhooks SET payload = $2 WHERE id = $1 AND payload IS NULL",
            )
            .bind(row.id)
            .bind(&payload)
            .execute(state.dispatch_pool())
            .await
            .is_ok_and(|r| r.rows_affected() == 1);
            if !frozen {
                return;
            }
            deliver(state, &row, &payload).await;
        }
        Outcome::Supersede => {
            let _ = sqlx::query(
                "UPDATE session_webhooks SET state = 'superseded' \
                 WHERE id = $1 AND payload IS NULL",
            )
            .bind(row.id)
            .execute(state.dispatch_pool())
            .await;
            tracing::debug!(session_id = %row.session_id, "webhook superseded by worker callback");
        }
        Outcome::Wait => {
            // Back off the next liveness poll without bumping the retry
            // budget (that budget is for delivery failures, not polling).
            poll_later(state.dispatch_pool(), row.id).await;
        }
    }
}

/// Look at an undecided row again after [`POLL_INTERVAL_SECS`], or close it
/// once nothing can decide it any more. A late outcome still revives it.
#[tracing::instrument(target = "otel", skip_all, fields(webhook_id = %id))]
async fn poll_later(pool: &sqlx::PgPool, id: uuid::Uuid) {
    let _ = sqlx::query(
        "UPDATE session_webhooks q \
         SET next_attempt_at = now() + ($2 || ' seconds')::interval, \
             state = CASE WHEN q.payload IS NULL \
                           AND q.created_at < now() - ($3 || ' days')::interval \
                           AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = q.session_id) \
                           AND NOT EXISTS (SELECT 1 FROM dispatch_handles h \
                                            WHERE h.session_id = q.session_id) \
                          THEN 'superseded' ELSE q.state END \
         WHERE q.id = $1",
    )
    .bind(id)
    .bind(POLL_INTERVAL_SECS.to_string())
    .bind(UNPLACED_MAX_DAYS.to_string())
    .execute(pool)
    .await;
}

/// Drop the callback of a dispatch that placed nothing: its caller was told
/// so, and no run will ever settle the row.
///
/// Only the one it wrote itself, at `written_at`, and only while no other
/// dispatch of the same session took it over: that one may have been placed. An
/// earlier run under the same session id keeps it too.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn forget_unplaced(pool: &sqlx::PgPool, session_id: &str, written_at: DateTime<Utc>) {
    let res = sqlx::query(
        "DELETE FROM session_webhooks q \
         WHERE q.session_id = $1 AND q.created_at = $2 \
           AND q.state = 'pending' AND q.payload IS NULL \
           AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = q.session_id) \
           AND NOT EXISTS (SELECT 1 FROM dispatch_handles h WHERE h.session_id = q.session_id) \
           AND NOT EXISTS (SELECT 1 FROM dispatch_pending p WHERE p.session_id = q.session_id)",
    )
    .bind(session_id)
    .bind(written_at)
    .execute(pool)
    .await;
    if let Err(e) = res {
        tracing::warn!(%session_id, "completion webhook of a refused dispatch not dropped: {e}");
    }
}

/// POST one webhook body, updating the row on the outcome. Treats any 2xx as
/// delivered; a death-only target refusing it ends the row; everything else
/// (non-2xx, transport error) bumps the retry.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(webhook_id = %row.id, session_id = %row.session_id)
)]
async fn deliver(state: &impl DispatchContext, row: &PendingRow, payload: &serde_json::Value) {
    let (id, url, secret) = (row.id, row.notify_url.as_str(), row.secret.as_deref());
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let mut req =
        delivery_client().post(url).header("content-type", "application/json").body(body.clone());
    if let Some(secret) = secret {
        req = req.header("X-CCTUI-Signature", format!("sha256={}", sign(secret, &body)));
    }

    let outcome = req.timeout(DELIVERY_TIMEOUT).send().await;

    match outcome {
        Ok(resp) if resp.status().is_success() => {
            let _ = sqlx::query(
                "UPDATE session_webhooks SET state = 'sent', sent_at = now(), last_error = NULL \
                 WHERE id = $1 AND payload IS NOT NULL",
            )
            .bind(id)
            .execute(state.dispatch_pool())
            .await;
            tracing::info!(webhook_id = %id, "completion webhook delivered");
        }
        Ok(resp) if row.death_only && refused_for_good(resp.status()) => {
            let err = format!("reply_url refused the death verdict: {}", resp.status());
            let _ = sqlx::query(
                "UPDATE session_webhooks SET state = 'dead', attempts = attempts + 1, \
                 last_error = $2 WHERE id = $1 AND payload IS NOT NULL",
            )
            .bind(id)
            .bind(&err)
            .execute(state.dispatch_pool())
            .await;
            tracing::info!(webhook_id = %id, "{err}; not retrying");
        }
        other => {
            let err = match other {
                Ok(resp) => format!("non-success status {}", resp.status()),
                // The URL may carry the secret of whoever waits there.
                Err(e) => format!("transport error: {}", e.without_url()),
            };
            schedule_retry(state, row, &err).await;
        }
    }
}

/// A client error a retry cannot change: a resume URL already consumed or
/// never valid. A timeout or rate limit is still worth retrying.
fn refused_for_good(status: reqwest::StatusCode) -> bool {
    status.is_client_error()
        && status != reqwest::StatusCode::REQUEST_TIMEOUT
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// The host alone: the rest of the URL may carry the secret of whoever waits there.
fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "the caller".to_owned())
}

/// Tells the dispatch's owner that no run reports to this host. The title is the same for each.
fn refused_callback(
    session_id: &str,
    owner: uuid::Uuid,
    url: &str,
    reason: &NotifyUrlError,
) -> DispatchNotification {
    let host = host_of(url);
    DispatchNotification {
        event: DispatchEvent::CallbackRefused,
        session_id: session_id.to_owned(),
        title: format!("Lost jobs are not reported to {host}"),
        message: format!(
            "The address {reason}. If it is yours, add {host} and its port to \
             CCTUI_WEBHOOK_ALLOWED_HOSTS on the server.\nsession: {session_id}"
        ),
        owner: Some(owner),
        registered: false,
    }
}

/// Tells the dispatch's owner that whoever waits for this run heard nothing.
fn lost_callback(row: &PendingRow, attempts: i32, err: &str) -> DispatchNotification {
    let host = host_of(&row.notify_url);
    DispatchNotification {
        event: DispatchEvent::CallbackLost,
        session_id: row.session_id.clone(),
        title: format!("Result not delivered to {host}"),
        message: format!(
            "session: {}\ntask: {}\ngave up after {attempts} attempts: {err}",
            row.session_id, row.task_id
        ),
        owner: row.user_id,
        registered: row.session_status.is_some(),
    }
}

/// Bump the attempt count and either schedule the next backoff attempt or
/// dead-letter the row once the budget is exhausted.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(webhook_id = %row.id, attempts = row.attempts)
)]
async fn schedule_retry(state: &impl DispatchContext, row: &PendingRow, err: &str) {
    let (id, attempts) = (row.id, row.attempts);
    let next = attempts + 1;
    if next >= MAX_ATTEMPTS {
        let died = sqlx::query(
            "UPDATE session_webhooks SET state = 'dead', attempts = $2, last_error = $3 \
             WHERE id = $1 AND payload IS NOT NULL",
        )
        .bind(id)
        .bind(next)
        .bind(err)
        .execute(state.dispatch_pool())
        .await;
        tracing::error!(
            webhook_id = %id,
            attempts = next,
            "completion webhook dead-lettered after exhausting retries: {err}"
        );
        if died.is_ok_and(|done| done.rows_affected() == 1) {
            state.notify(lost_callback(row, next, err));
        }
        return;
    }
    let backoff = retry_schedule().delay_secs_for(u32::try_from(attempts).unwrap_or(u32::MAX));
    let _ = sqlx::query(
        "UPDATE session_webhooks \
         SET attempts = $2, last_error = $3, \
             next_attempt_at = now() + ($4 || ' seconds')::interval \
         WHERE id = $1 AND payload IS NOT NULL",
    )
    .bind(id)
    .bind(next)
    .bind(err)
    .bind(backoff.to_string())
    .execute(state.dispatch_pool())
    .await;
    tracing::warn!(webhook_id = %id, attempt = next, retry_in_secs = backoff, "completion webhook delivery failed, will retry: {err}");
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_refused_callback_names_the_host_and_not_the_secret_in_its_path() {
        let owner = uuid::Uuid::new_v4();
        let url = "https://hooks.example.test/resume/s3cret?token=t";
        let told =
            |session: &str| super::refused_callback(session, owner, url, &NotifyUrlError::Internal);
        let (one, two) = (told("s1"), told("s2"));
        assert_eq!(one.title, two.title, "one notice for all of them");
        let text = format!("{} {}", one.title, one.message);
        assert!(text.contains("hooks.example.test") && !text.contains("s3cret"), "{text}");
    }

    use super::{
        DELIVERY_CONCURRENCY, DELIVERY_TIMEOUT, MAX_ATTEMPTS, NotifyUrlError, SWEEP_LIMIT,
        build_payload, claim_due, for_each_bounded, queue_outcome, refused_for_good,
        retry_schedule, sign, validate_notify_url,
    };

    /// Sum of the superseded fixed table (10/30/120/300/900/1800/3600). The
    /// doubling schedule must reach at least this far, even at the bottom of the
    /// jitter range, or an hour-long outage dead-letters where it used to recover.
    const PREVIOUS_HORIZON_SECS: i64 = 6760;

    /// Retries span the whole budget, so the horizon is the sum of every delay a
    /// row can be given before it is declared dead.
    #[test]
    fn retry_horizon_is_no_shorter_than_the_table_it_replaced() {
        let s = retry_schedule();
        let retries = u32::try_from(MAX_ATTEMPTS - 1).unwrap();
        let horizon: i64 = (0..retries).map(|a| s.delay_secs_for(a)).sum();
        assert!(
            horizon >= PREVIOUS_HORIZON_SECS,
            "horizon {horizon}s over {retries} retries is shorter than the \
             {PREVIOUS_HORIZON_SECS}s it replaced"
        );
        // A receiver that comes back within the hour must still be delivered to.
        assert!(horizon >= 3600, "horizon {horizon}s cannot outlast a one-hour outage");
    }

    /// Every retry inside the attempt budget doubles within the shared ±20%
    /// jitter and never exceeds the 1 h cap.
    #[test]
    fn retry_schedule_doubles_and_caps() {
        let s = retry_schedule();
        let mut base = 10i64;
        for attempt in 0..u32::try_from(MAX_ATTEMPTS).unwrap() {
            let secs = s.delay_secs_for(attempt);
            let (lo, hi) = (base * 8 / 10, base * 12 / 10);
            assert!((lo..=hi).contains(&secs), "attempt {attempt}: {secs}s outside {lo}..={hi}");
            base = (base * 2).min(3600);
        }
        assert!(s.delay_secs_for(u32::MAX) <= 3600 * 12 / 10);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_pass_of_hung_receivers_is_bounded_by_concurrency() {
        let started = tokio::time::Instant::now();
        let limit = usize::try_from(SWEEP_LIMIT).unwrap();
        for_each_bounded((0..limit).collect(), DELIVERY_CONCURRENCY, |_| {
            tokio::time::sleep(DELIVERY_TIMEOUT)
        })
        .await;
        let waves = u32::try_from(limit.div_ceil(DELIVERY_CONCURRENCY)).unwrap();
        assert_eq!(started.elapsed(), DELIVERY_TIMEOUT * waves);
    }

    #[tokio::test]
    async fn notify_url_accepts_public_https() {
        validate_notify_url("https://1.1.1.1/hook").await.unwrap();
        validate_notify_url("https://93.184.216.34:8443/cb").await.unwrap();
    }

    #[tokio::test]
    async fn notify_url_rejects_non_https() {
        assert!(matches!(
            validate_notify_url("http://1.1.1.1/hook").await,
            Err(NotifyUrlError::NotHttps)
        ));
        assert!(matches!(
            validate_notify_url("file:///etc/passwd").await,
            Err(NotifyUrlError::NotHttps)
        ));
        assert!(matches!(validate_notify_url("not a url").await, Err(NotifyUrlError::Malformed)));
    }

    #[tokio::test]
    async fn notify_url_rejects_internal_targets() {
        for u in [
            "https://127.0.0.1/x",
            "https://127.0.0.1:8080/x",
            "https://10.0.0.5/x",
            "https://172.16.9.9/x",
            "https://192.168.1.1/x",
            "https://100.64.0.1/x",
            "https://169.254.169.254/latest/meta-data/",
            "https://0.0.0.0/x",
            "https://[::1]/x",
            "https://[::ffff:169.254.169.254]/",
        ] {
            assert!(matches!(validate_notify_url(u).await, Err(NotifyUrlError::Internal)), "{u}");
        }
    }

    #[test]
    fn death_payload_is_always_failed_with_reason() {
        // The server webhook is a death-detector: it only fires for a
        // run that did not complete, so the status is always `failed` and the
        // dispatcher's reason rides in `error`. The verdict of a clean run is
        // delivered by the worker's own REPLY_URL callback and never here.
        let p = build_payload("task-1", "CrashLoopBackOff");
        assert_eq!(p["task_id"], "task-1");
        assert_eq!(p["status"], "failed");
        assert_eq!(p["error"], "CrashLoopBackOff");
        assert!(p.get("verdict").is_none());
    }

    #[test]
    fn archiving_a_finished_run_does_not_turn_it_into_a_failure() {
        use super::{Outcome, archived};
        for done in ["completed", "killed", "other"] {
            assert!(matches!(archived(Some(done), None), Outcome::Supersede), "{done}");
        }
        for lost in [None, Some("reaped_inactive"), Some("daemon_lost"), Some("machine_offline")] {
            let Outcome::Fire(why) = archived(lost, None) else { panic!("{lost:?}") };
            assert!(why.contains("without a completion signal"), "{lost:?}: {why}");
        }
        let Outcome::Fire(why) = archived(Some("oom_killed"), Some("OOMKilled")) else {
            panic!("a killed worker sent nothing itself");
        };
        assert_eq!(why, "OOMKilled");
    }

    #[test]
    fn signature_is_stable_hex_hmac() {
        // Known HMAC-SHA256("key", "body") so a receiver can reproduce it.
        let sig = sign("key", b"body");
        assert_eq!(sig.len(), 64);
        assert_eq!(sig, sign("key", b"body"));
        assert_ne!(sig, sign("other", b"body"));
    }

    #[tokio::test]
    async fn a_due_webhook_is_claimed_by_one_sweep_only() {
        let name = "webhook_claim_once";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let due = format!("{name}-{}", uuid::Uuid::new_v4());
        let later = format!("{name}-{}", uuid::Uuid::new_v4());
        sqlx::query(
            "INSERT INTO session_webhooks (session_id, notify_url, task_id, next_attempt_at) \
             VALUES ($1, 'https://example.com/hook', $1, now() - interval '1 second'), \
                    ($2, 'https://example.com/hook', $2, now() + interval '1 hour')",
        )
        .bind(&due)
        .bind(&later)
        .execute(&pool)
        .await
        .unwrap();

        let (a, b) = tokio::join!(claim_due(&pool), claim_due(&pool));
        let mine: Vec<String> = a
            .unwrap()
            .into_iter()
            .chain(b.unwrap())
            .map(|r| r.session_id)
            .filter(|id| id == &due || id == &later)
            .collect();
        assert_eq!(mine, vec![due.clone()], "the due row is claimed once, the future one not");
        assert!(
            claim_due(&pool).await.unwrap().iter().all(|r| r.session_id != due),
            "a claimed row is leased"
        );

        sqlx::query("DELETE FROM session_webhooks WHERE session_id = ANY($1)")
            .bind(vec![due, later])
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_end_from_before_the_current_run_does_not_reach_the_sweep() {
        let name = "webhook_earlier_run";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect test db");
        // Session-private copies: other tests claim from the shared table.
        for ddl in [
            "CREATE TEMP TABLE session_webhooks (LIKE public.session_webhooks INCLUDING ALL)",
            "CREATE TEMP TABLE dispatch_handles (LIKE public.dispatch_handles INCLUDING ALL)",
            "CREATE TEMP TABLE sessions (LIKE public.sessions INCLUDING ALL)",
            "INSERT INTO sessions (id, machine_id, working_dir, status, end_reason, ended_at) \
             VALUES ('second-run', 'm1', '/w', 'ended', 'oom_killed', now() - interval '1 hour'), \
                    ('first-run', 'm1', '/w', 'ended', 'oom_killed', now())",
            "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle, created_at) \
             VALUES ('second-run', 'k8s', 'jobs/b', now() - interval '1 minute'), \
                    ('first-run', 'k8s', 'jobs/a', now() - interval '1 minute')",
            "INSERT INTO session_webhooks (session_id, notify_url, task_id) \
             VALUES ('second-run', 'https://example.com/hook', 't'), \
                    ('first-run', 'https://example.com/hook', 't')",
        ] {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        let mut seen: Vec<(String, Option<String>, Option<String>)> = claim_due(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.session_id, r.session_status, r.handle))
            .collect();
        seen.sort();
        let owned = |s: &str| Some(s.to_owned());
        let want = [
            ("first-run".to_owned(), owned("ended"), owned("jobs/a")),
            ("second-run".to_owned(), None, owned("jobs/b")),
        ];
        assert_eq!(seen, want);
    }

    #[test]
    fn a_resume_url_that_refuses_the_verdict_is_not_retried() {
        use reqwest::StatusCode;
        for gone in [StatusCode::NOT_FOUND, StatusCode::GONE, StatusCode::CONFLICT] {
            assert!(refused_for_good(gone), "{gone}");
        }
        for retry in [
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            assert!(!refused_for_good(retry), "{retry}");
        }
    }

    #[tokio::test]
    async fn a_reply_url_webhook_carries_only_death_verdicts() {
        let name = "webhook_death_only";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let reply = format!("{name}-{}", uuid::Uuid::new_v4());
        let notify = format!("{name}-{}", uuid::Uuid::new_v4());
        sqlx::query(
            "INSERT INTO session_webhooks \
               (session_id, notify_url, task_id, death_only, next_attempt_at) \
             VALUES ($1, 'https://n8n.example.test/resume/1', $1, true, now() + interval '1 hour'), \
                    ($2, 'https://n8n.example.test/hook', $2, false, now() + interval '1 hour')",
        )
        .bind(&reply)
        .bind(&notify)
        .execute(&pool)
        .await
        .unwrap();

        let outcome = cctui_proto::api::outcome::DeclareOutcomeRequest::from_result_file(
            &serde_json::json!({ "status": "success", "message": "ok" }),
        );
        assert!(!queue_outcome(&pool, &reply, &outcome).await.unwrap(), "never on a reply_url");
        assert!(queue_outcome(&pool, &notify, &outcome).await.unwrap());

        let (death_only, payload): (bool, Option<serde_json::Value>) = sqlx::query_as(
            "SELECT death_only, payload FROM session_webhooks WHERE session_id = $1",
        )
        .bind(&reply)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(death_only && payload.is_none());

        sqlx::query("DELETE FROM session_webhooks WHERE session_id = ANY($1)")
            .bind(vec![reply, notify])
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_callback_nothing_can_settle_stops_being_polled_and_never_delays_a_due_one() {
        let name = "webhook_unplaced";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect test db");
        // Session-private copies: other tests claim from the shared table.
        for ddl in [
            "CREATE TEMP TABLE session_webhooks (LIKE public.session_webhooks INCLUDING ALL)",
            "CREATE TEMP TABLE dispatch_handles (LIKE public.dispatch_handles INCLUDING ALL)",
            "CREATE TEMP TABLE sessions (LIKE public.sessions INCLUDING ALL)",
            "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle) \
             VALUES ('placed', 'k8s', 'jobs/a')",
            "INSERT INTO session_webhooks (session_id, notify_url, task_id, created_at) \
             VALUES ('old', 'https://example.com/hook', 't', now() - interval '3 days'), \
                    ('placed', 'https://example.com/hook', 't', now() - interval '3 days'), \
                    ('fresh', 'https://example.com/hook', 't', now())",
        ] {
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        for row in claim_due(&pool).await.unwrap() {
            super::poll_later(&pool, row.id).await;
        }
        let states: Vec<(String, String)> =
            sqlx::query_as("SELECT session_id, state FROM session_webhooks ORDER BY session_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let want = [("fresh", "pending"), ("old", "superseded"), ("placed", "pending")];
        assert_eq!(states, want.map(|(id, state)| (id.to_owned(), state.to_owned())));

        for sql in [
            "INSERT INTO session_webhooks (session_id, notify_url, task_id, next_attempt_at) \
             SELECT 'backlog-' || n, 'https://example.com/hook', 't', now() - interval '1 hour' \
             FROM generate_series(1, 200) n",
            "INSERT INTO session_webhooks (session_id, notify_url, task_id, payload) \
             VALUES ('finished', 'https://example.com/hook', 't', '{}')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        let first = claim_due(&pool).await.unwrap();
        assert!(first.iter().any(|r| r.session_id == "finished"), "a result goes out first");
    }
}
