//! [`Dispatcher`] backed by an enrolled dispatcher connected over the WS hub.
//!
//! Resolving a dispatch target to an enrolled dispatcher yields one
//! of these; `dispatch`/`status`/`cancel` send the corresponding
//! [`DispatcherFrameDown`] over the dispatcher's live channel and await the
//! request-id-correlated [`DispatcherFrameUp`] reply with a timeout.
//!
//! The server forwards only a [`WireDispatchSpec`]; machine-key lifting and
//! payload semantics live in the executor binary.

use std::sync::LazyLock;
use std::time::Duration;

use cctui_proto::backoff::Backoff;
use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp, WireDispatchSpec};
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::{DispatchError, DispatchHandle, DispatchSpec, Dispatcher, HandleStatus};
use cctui_server_kernel::bus::{Bus, BusError};

/// A dispatcher's `StatusResult.state`; anything unrecognised is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReportedState {
    Running,
    Queued,
    Complete,
    Failed,
    Gone,
    #[serde(other)]
    Unknown,
}

impl ReportedState {
    fn parse(s: &str) -> Self {
        use serde::Deserialize;
        use serde::de::IntoDeserializer;
        let de: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
            s.into_deserializer();
        Self::deserialize(de).unwrap_or(Self::Unknown)
    }
}

/// How long a dispatch is held while the dispatcher is not connected. A release
/// rolling-restarts the dispatcher and the observed re-enrol gap is ~30s; 45s
/// covers it with margin yet stays far below the caller's HTTP timeout, so a
/// dead dispatcher still fails the request rather than hanging it.
pub(crate) const DISPATCH_HOLD: Duration = Duration::from_secs(45);

/// Backoff between hold attempts: 1 s doubling to an 8 s cap, jittered so a
/// burst of held dispatches does not re-probe the dispatcher in lockstep.
const fn hold_schedule() -> Backoff {
    Backoff::new(Duration::from_secs(1), Duration::from_secs(8))
}

/// How many dispatches may be held concurrently while the dispatcher is away;
/// the rest fail fast on the existing loud path (error log, 502, ntfy) so the
/// caller can reconcile its claim. A dispatcher restart is ~30s and dispatches
/// arrive in bursts of at most a handful (n8n retries, a wave of tagged
/// tickets), so 32 covers any realistic burst several times over while
/// bounding held connections and tasks to a few dozen per replica.
const MAX_HELD_DISPATCHES: usize = 32;

/// Process-wide permits for [`dispatch_held`]; one dispatcher hub per process,
/// so one cap.
static HELD: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(MAX_HELD_DISPATCHES));

/// How long a dispatch waits on the dedup pre-check before taking the full path.
const DEDUP_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// Record the features a dispatcher announced on its current connection.
///
/// Stored on its row so a replica that does not hold the connection sees them.
#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
pub async fn record_features(
    pool: &sqlx::PgPool,
    dispatcher_id: Uuid,
    features: &[String],
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE dispatchers SET features = $2 WHERE id = $1")
        .bind(dispatcher_id)
        .bind(features)
        .execute(pool)
        .await
        .map(drop)
}

/// Forget what a dispatcher announced, as a new connection of it opens.
#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
pub async fn clear_features(pool: &sqlx::PgPool, dispatcher_id: Uuid) -> Result<(), sqlx::Error> {
    record_features(pool, dispatcher_id, &[]).await
}

pub struct EnrolledDispatcher {
    /// The dispatcher's display name (the `dispatcher` field of the caller's
    /// request) — surfaced as the dispatcher id to the caller.
    name: String,
    dispatcher_id: Uuid,
    bus: Bus,
    /// Its current connection announced the dedup pre-check.
    dedup_check: bool,
    hold: Duration,
}

impl EnrolledDispatcher {
    pub fn new(name: impl Into<String>, dispatcher_id: Uuid, bus: Bus) -> Self {
        Self { name: name.into(), dispatcher_id, bus, dedup_check: false, hold: DISPATCH_HOLD }
    }

    #[must_use]
    pub const fn dispatcher_id(&self) -> Uuid {
        self.dispatcher_id
    }

    /// Mark the dispatcher as answering the dedup pre-check.
    #[must_use]
    pub const fn with_dedup_check(mut self, announced: bool) -> Self {
        self.dedup_check = announced;
        self
    }

    #[must_use]
    pub const fn with_hold(mut self, hold: Duration) -> Self {
        self.hold = hold;
        self
    }

    /// Send a frame over the dispatcher's live channel and await the
    /// request-id-correlated reply. Offline / closed / timeout all surface as
    /// [`DispatchError::Backend`].
    async fn round_trip(
        &self,
        request_id: Uuid,
        frame: DispatcherFrameDown,
    ) -> Result<DispatcherFrameUp, DispatchError> {
        round_trip(&self.bus, self.dispatcher_id, &self.name, request_id, frame).await
    }

    /// The live worker a dispatch of `spec` would be `deduplicated` onto.
    ///
    /// Asked of the dispatcher before any server-side prep. `None` (it would
    /// not deduplicate, never announced the check, failed or did not answer
    /// within [`DEDUP_CHECK_TIMEOUT`]) means the dispatch takes the full path.
    pub async fn dedup_check(&self, spec: &DispatchSpec<'_>) -> Option<DispatchHandle> {
        if !self.dedup_check {
            return None;
        }
        let wire = WireDispatchSpec { reply_url: None, ..wire_spec(spec) };
        dedup_check(&self.bus, self.dispatcher_id, &self.name, wire, DEDUP_CHECK_TIMEOUT).await
    }
}

fn wire_spec(spec: &DispatchSpec<'_>) -> WireDispatchSpec {
    WireDispatchSpec {
        session_id: spec.session_id.to_owned(),
        timeout_minutes: spec.timeout_minutes,
        reply_url: spec.reply_url.map(ToOwned::to_owned),
        dedup_key: spec.dedup_key.map(ToOwned::to_owned),
        profile: None,
        payload: spec.payload.clone(),
        traceparent: cctui_telemetry::current_traceparent().map(|(traceparent, _)| traceparent),
    }
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatcher_id = %dispatcher_id, dispatcher = name, session_id = %spec.session_id)
)]
async fn dedup_check(
    bus: &Bus,
    dispatcher_id: Uuid,
    name: &str,
    spec: WireDispatchSpec,
    timeout: Duration,
) -> Option<DispatchHandle> {
    let request_id = Uuid::new_v4();
    let frame = DispatcherFrameDown::DedupCheck { request_id, spec };
    let pending = bus.request_dispatcher(dispatcher_id, request_id, frame);
    let reply = match tokio::time::timeout(timeout, pending).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(err)) => {
            tracing::debug!(dispatcher = name, %err, "dedup check not answered");
            return None;
        }
        Err(_) => {
            tracing::debug!(dispatcher = name, "dedup check timed out");
            return None;
        }
    };
    match reply {
        DispatcherFrameUp::DedupCheckResult {
            handle: Some(handle),
            namespace,
            queue_position,
            exposure,
            error: None,
            ..
        } => Some(DispatchHandle {
            handle,
            namespace,
            status: Some("deduplicated".to_owned()),
            queue_position,
            exposure,
        }),
        DispatcherFrameUp::DedupCheckResult { error: Some(err), .. } => {
            tracing::debug!(dispatcher = name, %err, "dedup check failed");
            None
        }
        _ => None,
    }
}

/// The live worker of a dispatch nobody answered, asked by its ids alone.
///
/// # Errors
/// The dispatcher could not tell: offline, silent, unable to answer the check, or it failed.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatcher_id = %dispatcher_id, dispatcher = name, session_id = session_id)
)]
pub async fn live_worker(
    pool: &sqlx::PgPool,
    bus: &Bus,
    dispatcher_id: Uuid,
    name: &str,
    session_id: &str,
    dedup_key: Option<&str>,
    profile: Option<&str>,
) -> Result<Option<DispatchHandle>, String> {
    let announced: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT $2 = ANY(features) FROM dispatchers WHERE id = $1), false)",
    )
    .bind(dispatcher_id)
    .bind(cctui_proto::ws::DISPATCHER_FEATURE_DEDUP_CHECK)
    .fetch_one(pool)
    .await
    .map_err(|err| err.to_string())?;
    if !announced {
        return Err("it does not answer the check".to_owned());
    }
    let spec = WireDispatchSpec {
        session_id: session_id.to_owned(),
        timeout_minutes: None,
        reply_url: None,
        dedup_key: dedup_key.map(ToOwned::to_owned),
        profile: profile.map(ToOwned::to_owned),
        payload: serde_json::json!({}),
        traceparent: None,
    };
    let request_id = Uuid::new_v4();
    let frame = DispatcherFrameDown::DedupCheck { request_id, spec };
    match bus.request_dispatcher(dispatcher_id, request_id, frame).await {
        Ok(DispatcherFrameUp::DedupCheckResult {
            handle,
            namespace,
            queue_position,
            exposure,
            error: None,
            ..
        }) => Ok(handle.map(|handle| DispatchHandle {
            handle,
            namespace,
            status: None,
            queue_position,
            exposure,
        })),
        Ok(DispatcherFrameUp::DedupCheckResult { error: Some(err), .. }) => Err(err),
        Ok(other) => Err(format!("unexpected reply: {other:?}")),
        Err(err) => Err(err.to_string()),
    }
}

/// Hub-level round-trip, factored out of [`EnrolledDispatcher`] so it depends
/// only on the [`Bus`] (not the full `AppState`) and is unit-testable against a
/// fake dispatcher. The correlated send/await (parked oneshot, timeout) lives
/// in [`Bus::request_dispatcher`]; this maps its errors onto the dispatcher's
/// human-readable [`DispatchError::Backend`] messages.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatcher_id = %dispatcher_id, dispatcher = name, request_id = %request_id)
)]
async fn round_trip(
    bus: &Bus,
    dispatcher_id: Uuid,
    name: &str,
    request_id: Uuid,
    frame: DispatcherFrameDown,
) -> Result<DispatcherFrameUp, DispatchError> {
    bus.request_dispatcher(dispatcher_id, request_id, frame)
        .await
        .map_err(|err| backend_error(name, &err))
}

fn backend_error(name: &str, err: &BusError) -> DispatchError {
    DispatchError::Backend(match err {
        BusError::NoDispatcher(_) => format!("dispatcher '{name}' is offline"),
        BusError::Closed => format!("dispatcher '{name}' connection closed"),
        BusError::Disconnected => {
            format!("dispatcher '{name}' disconnected before replying")
        }
        BusError::Timeout => format!("dispatcher '{name}' did not reply in time"),
        other => format!("dispatcher '{name}' round-trip failed: {other}"),
    })
}

/// True when the dispatch frame provably never reached a dispatcher, so
/// re-sending it cannot duplicate work.
const fn never_delivered(err: &BusError) -> bool {
    matches!(err, BusError::NoDispatcher(_) | BusError::Closed)
}

/// A dispatch that may have reached the dispatcher is unconfirmed, never
/// refused: it can still start a worker.
fn dispatch_error(name: &str, err: &BusError) -> DispatchError {
    match backend_error(name, err) {
        DispatchError::Backend(msg) if !never_delivered(err) => DispatchError::Unconfirmed(msg),
        other => other,
    }
}

/// Send a `Dispatch` frame, holding it across a dispatcher restart rather than
/// failing the caller. At most [`MAX_HELD_DISPATCHES`] are held at once; beyond
/// that a dispatch fails immediately with the same "nothing was dispatched"
/// contract as an expired hold.
///
/// Retrying is safe only because a frame that never reached a dispatcher
/// registered nothing — no dedup key, no Job — so nothing is duplicated and
/// nothing is left claimed when the hold expires unplaced.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(
        dispatcher_id = %dispatcher_id,
        dispatcher = name,
        request_id = %request_id,
        session_id = %spec.session_id,
    )
)]
async fn dispatch_held(
    bus: &Bus,
    dispatcher_id: Uuid,
    name: &str,
    request_id: Uuid,
    spec: &WireDispatchSpec,
    hold: Duration,
) -> Result<DispatcherFrameUp, DispatchError> {
    dispatch_held_with(&HELD, bus, dispatcher_id, name, request_id, spec, hold).await
}

#[allow(clippy::significant_drop_tightening)]
async fn dispatch_held_with(
    permits: &Semaphore,
    bus: &Bus,
    dispatcher_id: Uuid,
    name: &str,
    request_id: Uuid,
    spec: &WireDispatchSpec,
    hold: Duration,
) -> Result<DispatcherFrameUp, DispatchError> {
    let deadline = tokio::time::Instant::now() + hold;
    let mut attempt = 0usize;
    let mut permit = None;
    loop {
        let frame = DispatcherFrameDown::Dispatch { request_id, spec: spec.clone() };
        let err = match bus.request_dispatcher(dispatcher_id, request_id, frame).await {
            Ok(reply) => return Ok(reply),
            Err(err) => err,
        };

        let now = tokio::time::Instant::now();
        let mut expired = now >= deadline;
        if never_delivered(&err) && !expired && permit.is_none() {
            if let Ok(p) = permits.try_acquire() {
                permit = Some(p);
            } else {
                tracing::warn!(
                    dispatcher = name,
                    session = %spec.session_id,
                    cap = MAX_HELD_DISPATCHES,
                    "dispatcher unreachable ({err}) and the held-dispatch cap is reached; \
                     failing fast instead of holding"
                );
                expired = true;
            }
        }
        if !never_delivered(&err) || expired {
            if never_delivered(&err) {
                tracing::error!(
                    dispatcher = name,
                    session = %spec.session_id,
                    attempts = attempt + 1,
                    held_secs = hold.as_secs(),
                    "dispatch could not be placed before the hold expired — nothing was \
                     dispatched, the caller must retry or release the claim"
                );
            }
            return Err(dispatch_error(name, &err));
        }

        let backoff = hold_schedule().delay_for(u32::try_from(attempt).unwrap_or(u32::MAX));
        tracing::warn!(
            dispatcher = name,
            session = %spec.session_id,
            attempt = attempt + 1,
            "dispatcher unreachable ({err}); holding dispatch and retrying in {}s",
            backoff.as_secs()
        );
        tokio::select! {
            () = tokio::time::sleep_until((now + backoff).min(deadline)) => {}
            // The hold outlasts the drain: the process would exit with the caller unanswered.
            () = bus.streams_close() => {
                return Err(DispatchError::Backend(format!(
                    "cctui is restarting and dispatcher '{name}' is away: nothing was started, \
                     dispatch it again"
                )));
            }
        }
        attempt = attempt.saturating_add(1);
    }
}

#[async_trait::async_trait]
impl Dispatcher for EnrolledDispatcher {
    fn id(&self) -> &str {
        &self.name
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %spec.session_id))]
    async fn dispatch(&self, spec: &DispatchSpec<'_>) -> Result<DispatchHandle, DispatchError> {
        self.dispatch_tracked(spec, Uuid::new_v4()).await
    }

    #[tracing::instrument(
        target = "otel",
        skip_all,
        fields(session_id = %spec.session_id, request_id = %request_id)
    )]
    async fn dispatch_tracked(
        &self,
        spec: &DispatchSpec<'_>,
        request_id: Uuid,
    ) -> Result<DispatchHandle, DispatchError> {
        let wire = wire_spec(spec);
        let reply =
            dispatch_held(&self.bus, self.dispatcher_id, &self.name, request_id, &wire, self.hold)
                .await?;
        match reply {
            DispatcherFrameUp::DispatchResult {
                handle,
                namespace,
                status,
                queue_position,
                exposure,
                error,
                ..
            } => {
                if let Some(err) = error {
                    return Err(DispatchError::Backend(err));
                }
                Ok(DispatchHandle { handle, namespace, status, queue_position, exposure })
            }
            other => Err(DispatchError::Backend(format!("unexpected dispatcher reply: {other:?}"))),
        }
    }

    async fn status(&self, handle: &str) -> Result<HandleStatus, DispatchError> {
        Ok(self.status_detail(handle).await?.0)
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn status_detail(
        &self,
        handle: &str,
    ) -> Result<(HandleStatus, Option<cctui_proto::api::WorkerExit>), DispatchError> {
        let request_id = Uuid::new_v4();
        let reply = self
            .round_trip(
                request_id,
                DispatcherFrameDown::Status { request_id, handle: handle.to_owned() },
            )
            .await?;
        match reply {
            DispatcherFrameUp::StatusResult { state, error, worker_exit, .. } => {
                // `error` alongside a `failed` state is the failure *reason*
                // (CrashLoopBackOff / OOMKilled / non-zero exit), not a
                // transport error — only treat it as a hard error when the
                // dispatcher reported no state at all (couldn't introspect).
                match state.as_deref().map(ReportedState::parse) {
                    // On a finished workload it is how the container ended,
                    // e.g. a child's OOM kill under a clean exit.
                    Some(ReportedState::Complete) => {
                        Ok((HandleStatus::Complete, worker_exit.or_else(|| error.map(ended))))
                    }
                    Some(ReportedState::Failed) => Ok((HandleStatus::Failed(error), worker_exit)),
                    Some(ReportedState::Gone) => Ok((HandleStatus::Gone, None)),
                    Some(ReportedState::Queued) => Ok((HandleStatus::Queued(error), None)),
                    Some(ReportedState::Running | ReportedState::Unknown) => {
                        Ok((HandleStatus::Running, None))
                    }
                    None => Err(DispatchError::Backend(
                        error.unwrap_or_else(|| "dispatcher returned no status".into()),
                    )),
                }
            }
            other => Err(DispatchError::Backend(format!("unexpected dispatcher reply: {other:?}"))),
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn cancel(&self, handle: &str) -> Result<(), DispatchError> {
        let request_id = Uuid::new_v4();
        let reply = self
            .round_trip(
                request_id,
                DispatcherFrameDown::Cancel { request_id, handle: handle.to_owned() },
            )
            .await?;
        match reply {
            DispatcherFrameUp::CancelResult { ok, error, .. } => {
                if ok {
                    Ok(())
                } else {
                    Err(DispatchError::Backend(
                        error.unwrap_or_else(|| "dispatcher reported cancel failure".into()),
                    ))
                }
            }
            other => Err(DispatchError::Backend(format!("unexpected dispatcher reply: {other:?}"))),
        }
    }
}

/// A finished workload's container end, as its dispatcher named it.
fn ended(reason: String) -> cctui_proto::api::WorkerExit {
    cctui_proto::api::WorkerExit { reason: Some(reason), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;
    use cctui_server_kernel::bus::NoopTransport;

    #[test]
    fn reported_state_parses_every_dispatcher_value() {
        for (raw, want) in [
            ("running", ReportedState::Running),
            ("queued", ReportedState::Queued),
            ("complete", ReportedState::Complete),
            ("failed", ReportedState::Failed),
            ("gone", ReportedState::Gone),
            ("pending", ReportedState::Unknown),
            ("", ReportedState::Unknown),
        ] {
            assert_eq!(ReportedState::parse(raw), want, "{raw}");
        }
    }

    fn bus() -> Bus {
        Bus::new(Box::new(NoopTransport))
    }

    /// A fake dispatcher: register a channel, read the next frame the server
    /// sends, and reply by firing the parked oneshot — exactly what the real WS
    /// read loop does in `routes::dispatcher::process_frame`.
    #[tokio::test(start_paused = true)]
    async fn dispatch_round_trip_succeeds() {
        let bus = bus();
        let id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
        bus.register_dispatcher(id, tx);

        let bus2 = bus.clone();
        let fake = tokio::spawn(async move {
            let frame = rx.recv().await.unwrap();
            let DispatcherFrameDown::Dispatch { request_id, spec } = frame else {
                panic!("expected Dispatch");
            };
            assert!(bus2.resolve_dispatcher_reply(
                request_id,
                DispatcherFrameUp::DispatchResult {
                    request_id,
                    session_id: spec.session_id,
                    handle: "container/worker-1".into(),
                    namespace: None,
                    status: Some("dispatched".into()),
                    queue_position: None,
                    exposure: None,
                    error: None,
                },
            ));
        });

        let request_id = Uuid::new_v4();
        let spec = WireDispatchSpec {
            session_id: "sess-1".into(),
            timeout_minutes: None,
            reply_url: None,
            dedup_key: None,
            profile: None,
            payload: serde_json::json!({}),
            traceparent: None,
        };
        let reply = round_trip(
            &bus,
            id,
            "k8s",
            request_id,
            DispatcherFrameDown::Dispatch { request_id, spec },
        )
        .await
        .unwrap();
        match reply {
            DispatcherFrameUp::DispatchResult { handle, status, .. } => {
                assert_eq!(handle, "container/worker-1");
                assert_eq!(status.as_deref(), Some("dispatched"));
            }
            other => panic!("unexpected reply: {other:?}"),
        }
        fake.await.unwrap();
    }

    fn spec(session: &str) -> WireDispatchSpec {
        WireDispatchSpec {
            session_id: session.into(),
            timeout_minutes: None,
            reply_url: None,
            dedup_key: Some("dedup-1".into()),
            profile: None,
            payload: serde_json::json!({}),
            traceparent: None,
        }
    }

    /// A rolling restart: the dispatcher is absent when the dispatch arrives and
    /// re-enrols inside the hold. The caller must see a success, not an error.
    #[tokio::test(start_paused = true)]
    async fn dispatch_survives_a_dispatcher_restart_within_the_hold() {
        let bus = bus();
        let id = Uuid::new_v4();
        let tracked = Uuid::new_v4();

        let late = bus.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
            late.register_dispatcher(id, tx);
            let frame = rx.recv().await.unwrap();
            let DispatcherFrameDown::Dispatch { request_id, spec } = frame else {
                panic!("expected Dispatch");
            };
            assert_eq!(request_id, tracked, "a held retry keeps the caller's request id");
            assert!(late.resolve_dispatcher_reply(
                request_id,
                DispatcherFrameUp::DispatchResult {
                    request_id,
                    session_id: spec.session_id,
                    handle: "job/worker-1".into(),
                    namespace: Some("cctui".into()),
                    status: Some("dispatched".into()),
                    queue_position: None,
                    exposure: None,
                    error: None,
                },
            ));
        });

        let reply =
            dispatch_held(&bus, id, "k8s", tracked, &spec("sess-restart"), Duration::from_secs(10))
                .await;
        match reply.unwrap() {
            DispatcherFrameUp::DispatchResult { handle, error, .. } => {
                assert_eq!(handle, "job/worker-1");
                assert!(error.is_none());
            }
            other => panic!("unexpected reply: {other:?}"),
        }
    }

    /// Past the bound the dispatch fails loudly. Nothing was ever sent, so no
    /// dedup key / Job exists for it — the caller is free to retry.
    #[tokio::test(start_paused = true)]
    async fn dispatch_beyond_the_hold_errors_and_sends_nothing() {
        let bus = bus();
        let id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);

        let err = dispatch_held(
            &bus,
            id,
            "k8s",
            Uuid::new_v4(),
            &spec("sess-lost"),
            Duration::from_millis(1500),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, DispatchError::Backend(m) if m.contains("k8s") && m.contains("offline"))
        );

        bus.register_dispatcher(id, tx);
        assert!(rx.try_recv().is_err(), "no frame may reach a dispatcher that never held one");
    }

    /// With every permit taken, a dispatch that would need to hold fails at
    /// once instead of joining the hold. Once a held dispatch ends its permit is
    /// free again, and a dispatcher that is present never needs one.
    #[tokio::test(start_paused = true)]
    async fn held_dispatches_are_capped() {
        let held = std::sync::Arc::new(Semaphore::new(1));
        let bus = bus();
        let id = Uuid::new_v4();

        let holder = {
            let (held, bus) = (held.clone(), bus.clone());
            tokio::spawn(async move {
                dispatch_held_with(
                    &held,
                    &bus,
                    id,
                    "k8s",
                    Uuid::new_v4(),
                    &spec("sess-a"),
                    Duration::from_secs(2),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(held.available_permits(), 0);

        let started = tokio::time::Instant::now();
        let err = dispatch_held_with(
            &held,
            &bus,
            id,
            "k8s",
            Uuid::new_v4(),
            &spec("sess-b"),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1), "over the cap must fail fast");
        assert!(matches!(&err, DispatchError::Backend(m) if m.contains("offline")));

        assert!(holder.await.unwrap().is_err());
        assert_eq!(held.available_permits(), 1, "permit returns when the hold ends");

        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
        bus.register_dispatcher(id, tx);
        let bus2 = bus.clone();
        let fake = tokio::spawn(async move {
            let DispatcherFrameDown::Dispatch { request_id, spec } = rx.recv().await.unwrap()
            else {
                panic!("expected Dispatch");
            };
            assert!(bus2.resolve_dispatcher_reply(
                request_id,
                DispatcherFrameUp::DispatchResult {
                    request_id,
                    session_id: spec.session_id,
                    handle: "job/worker-2".into(),
                    namespace: None,
                    status: Some("dispatched".into()),
                    queue_position: None,
                    exposure: None,
                    error: None,
                },
            ));
        });
        let exhausted = std::sync::Arc::new(Semaphore::new(0));
        dispatch_held_with(
            &exhausted,
            &bus,
            id,
            "k8s",
            Uuid::new_v4(),
            &spec("sess-c"),
            Duration::from_secs(2),
        )
        .await
        .expect("a present dispatcher needs no hold permit");
        fake.await.unwrap();
    }

    fn dedup_reply(request_id: Uuid, handle: Option<&str>) -> DispatcherFrameUp {
        DispatcherFrameUp::DedupCheckResult {
            request_id,
            handle: handle.map(ToOwned::to_owned),
            namespace: Some("cctui".into()),
            queue_position: Some(2),
            exposure: None,
            error: None,
        }
    }

    /// A fake dispatcher that answers the first frame with `reply` (or never,
    /// when `None`) and hands back that frame.
    fn answering(
        bus: &Bus,
        id: Uuid,
        reply: Option<fn(Uuid) -> DispatcherFrameUp>,
    ) -> tokio::task::JoinHandle<DispatcherFrameDown> {
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
        bus.register_dispatcher(id, tx);
        let bus = bus.clone();
        tokio::spawn(async move {
            let frame = rx.recv().await.unwrap();
            if let (Some(reply), DispatcherFrameDown::DedupCheck { request_id, .. }) =
                (reply, &frame)
            {
                assert!(bus.resolve_dispatcher_reply(*request_id, reply(*request_id)));
            }
            frame
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_worker_answers_deduplicated_with_its_handle_and_queue_position() {
        let bus = bus();
        let id = Uuid::new_v4();
        let fake = answering(&bus, id, Some(|rid| dedup_reply(rid, Some("jobs/w/s-1"))));
        let joined = dedup_check(&bus, id, "k8s", spec("sess-new"), Duration::from_secs(2))
            .await
            .expect("a live worker deduplicates");
        assert_eq!(joined.handle, "jobs/w/s-1");
        assert_eq!(joined.status.as_deref(), Some("deduplicated"));
        assert_eq!((joined.namespace.as_deref(), joined.queue_position), (Some("cctui"), Some(2)));
        let DispatcherFrameDown::DedupCheck { spec: sent, .. } = fake.await.unwrap() else {
            panic!("the check is a DedupCheck frame");
        };
        assert_eq!(sent.dedup_key.as_deref(), Some("dedup-1"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_live_worker_an_error_or_another_reply_falls_through() {
        let replies: [fn(Uuid) -> DispatcherFrameUp; 3] = [
            |rid| dedup_reply(rid, None),
            |rid| DispatcherFrameUp::DedupCheckResult {
                request_id: rid,
                handle: Some("jobs/w".into()),
                namespace: None,
                queue_position: None,
                exposure: None,
                error: Some("reading WorkerProfile `x`: 404".into()),
            },
            |rid| DispatcherFrameUp::CancelResult {
                request_id: rid,
                handle: String::new(),
                ok: false,
                error: None,
            },
        ];
        for reply in replies {
            let bus = bus();
            let id = Uuid::new_v4();
            let fake = answering(&bus, id, Some(reply));
            assert!(
                dedup_check(&bus, id, "k8s", spec("sess-x"), Duration::from_secs(2))
                    .await
                    .is_none()
            );
            fake.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_check_falls_through_within_its_timeout() {
        let bus = bus();
        let id = Uuid::new_v4();
        let _fake = answering(&bus, id, None);
        let started = tokio::time::Instant::now();
        assert!(
            dedup_check(&bus, id, "k8s", spec("sess-slow"), Duration::from_millis(300))
                .await
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            dedup_check(&bus, Uuid::new_v4(), "k8s", spec("s"), Duration::from_secs(2))
                .await
                .is_none(),
            "an offline dispatcher falls through to the held dispatch"
        );
    }

    /// A dispatcher that never announced the check (an older build that would
    /// drop its connection on the unknown frame) is never sent one.
    #[tokio::test(start_paused = true)]
    async fn a_dispatcher_without_the_feature_is_never_asked() {
        let bus = bus();
        let id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
        bus.register_dispatcher(id, tx);
        let payload = serde_json::json!({});
        let spec = DispatchSpec {
            session_id: "sess-old",
            timeout_minutes: None,
            reply_url: Some("https://cb.example.test"),
            dedup_key: Some("dedup-1"),
            payload: &payload,
        };
        let unannounced = EnrolledDispatcher::new("k8s", id, bus.clone());
        assert!(unannounced.dedup_check(&spec).await.is_none());
        assert!(rx.try_recv().is_err(), "no frame reaches a dispatcher without the feature");

        let bus2 = bus.clone();
        let fake = tokio::spawn(async move {
            let Some(DispatcherFrameDown::DedupCheck { request_id, spec }) = rx.recv().await else {
                panic!("expected a DedupCheck");
            };
            assert!(spec.reply_url.is_none(), "the check never carries the reply capability");
            assert!(bus2.resolve_dispatcher_reply(request_id, dedup_reply(request_id, None)));
        });
        let announced = EnrolledDispatcher::new("k8s", id, bus).with_dedup_check(true);
        assert!(announced.dedup_check(&spec).await.is_none());
        fake.await.unwrap();
    }

    /// A dispatcher that took the frame and never answered may still start the
    /// worker, so the dispatch is unconfirmed, not refused, and only after the
    /// dispatch budget rather than the short status one.
    #[tokio::test(start_paused = true)]
    async fn a_delivered_dispatch_without_a_reply_is_unconfirmed() {
        let bus = bus();
        let id = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(8);
        bus.register_dispatcher(id, tx);
        let silent = tokio::spawn(async move {
            let frame = rx.recv().await;
            assert!(matches!(frame, Some(DispatcherFrameDown::Dispatch { .. })));
            std::future::pending::<()>().await;
        });

        let started = tokio::time::Instant::now();
        let err = dispatch_held(
            &bus,
            id,
            "k8s",
            Uuid::new_v4(),
            &spec("sess-slow"),
            Duration::from_secs(10),
        )
        .await
        .unwrap_err();
        assert!(matches!(&err, DispatchError::Unconfirmed(m) if m.contains("k8s")), "{err}");
        assert!(
            started.elapsed() >= cctui_server_kernel::bus::DISPATCH_REPLY_TIMEOUT,
            "a slow spawn must get the full dispatch budget"
        );
        silent.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn offline_dispatcher_errors_fast() {
        let bus = bus();
        let request_id = Uuid::new_v4();
        let err = round_trip(
            &bus,
            Uuid::new_v4(),
            "k8s",
            request_id,
            DispatcherFrameDown::Status { request_id, handle: "h".into() },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DispatchError::Backend(m) if m.contains("offline")));
    }

    #[tokio::test(start_paused = true)]
    async fn closed_connection_errors_fast() {
        // Register a live channel whose receiver is gone: send fails →
        // "connection closed" (the parked request is cleaned up inside the bus).
        let bus = bus();
        let id = Uuid::new_v4();
        let (tx, rx) = mpsc::channel::<DispatcherFrameDown>(1);
        bus.register_dispatcher(id, tx);
        drop(rx);

        let request_id = Uuid::new_v4();
        let err = round_trip(
            &bus,
            id,
            "k8s",
            request_id,
            DispatcherFrameDown::Status { request_id, handle: "h".into() },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DispatchError::Backend(m) if m.contains("closed")));
    }
}
