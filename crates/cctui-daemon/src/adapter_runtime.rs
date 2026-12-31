//! Runtime side of the adapter contract.
//!
//! The wire types ([`cctui_proto::adapter::AdapterEvent`] and friends) live
//! in `cctui-proto` and stay runtime-free. The `Adapter` trait here adds
//! the async/tokio surface — adapters compiled into the daemon implement
//! this trait, and the supervisor drives them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use cctui_proto::adapter::{
    AdapterCommand, AdapterEvent, ForkExtract, PurgeKept, PurgeOutcome, RemoveInitiator,
    SessionSpec,
};
use cctui_proto::ws::TraceCarrier;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use uuid::Uuid;

/// A child of the current span for the I/O a command waits on, or
/// [`tracing::Span::none`] outside a command: the 2s roster poll stays silent.
macro_rules! child_span {
    ($name:literal, $function:literal $(, $($fields:tt)+)?) => {
        if tracing::Span::current().is_disabled() {
            tracing::Span::none()
        } else {
            tracing::info_span!(
                target: "otel",
                $name,
                code.function.name = $function
                $(, $($fields)+)?
            )
        }
    };
}
pub(crate) use child_span;

/// A `WatchPty` routed off the command path: `(local_id, watch)`.
pub type PtyWatch = (String, bool);

const MAX_COALESCED_IDS: usize = 16;

const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PendingInterrupt {
    pub local_id: String,
    pub command_ids: Vec<Uuid>,
}

/// Interrupts coalesced per session. `push` never blocks or fails: Stop must
/// not depend on a command queue having room.
#[derive(Clone, Default)]
pub struct InterruptQueue {
    inner: Arc<InterruptState>,
}

#[derive(Default)]
struct InterruptState {
    pending: std::sync::Mutex<Vec<PendingInterrupt>>,
    notify: tokio::sync::Notify,
}

impl InterruptQueue {
    pub fn push(&self, local_id: &str, command_ids: impl IntoIterator<Item = Uuid>) {
        let mut pending =
            self.inner.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let i = pending.iter().position(|p| p.local_id == local_id).unwrap_or_else(|| {
            pending.push(PendingInterrupt { local_id: local_id.to_owned(), command_ids: vec![] });
            pending.len() - 1
        });
        let kept = &mut pending[i].command_ids;
        let room = MAX_COALESCED_IDS.saturating_sub(kept.len());
        kept.extend(command_ids.into_iter().take(room));
        drop(pending);
        // Stores a permit when nobody waits yet, so a push racing ahead of
        // `next` still wakes it.
        self.inner.notify.notify_one();
    }

    /// Cancel-safe: nothing is taken until the future resolves.
    pub async fn next(&self) -> PendingInterrupt {
        loop {
            if let Some(pending) = self.try_next() {
                return pending;
            }
            self.inner.notify.notified().await;
        }
    }

    #[must_use]
    pub fn drain(&self) -> Vec<PendingInterrupt> {
        std::mem::take(
            &mut *self.inner.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    #[must_use]
    pub fn same_queue(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    #[must_use]
    pub fn try_next(&self) -> Option<PendingInterrupt> {
        let mut pending =
            self.inner.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (!pending.is_empty()).then(|| pending.remove(0))
    }
}

/// Must not go through the adapter's serial command loop.
#[async_trait::async_trait]
pub trait Interrupter: Send + Sync + 'static {
    /// `Handled::Deferred` means the interrupter answers `command_ids` itself.
    async fn interrupt(&self, local_id: &str, command_ids: &[Uuid]) -> CommandOutcome;
}

/// One task per interrupt, so a slow one holds up no other session.
pub fn spawn_interrupt_pump(
    adapter: &'static str,
    queue: InterruptQueue,
    interrupter: Arc<dyn Interrupter>,
    events: mpsc::Sender<AdapterEvent>,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let pending = tokio::select! {
                () = shutdown.cancelled() => return,
                pending = queue.next() => pending,
            };
            let (interrupter, events) = (Arc::clone(&interrupter), events.clone());
            tokio::spawn(async move {
                let PendingInterrupt { local_id, command_ids } = pending;
                let outcome = tokio::time::timeout(
                    INTERRUPT_TIMEOUT,
                    interrupter.interrupt(&local_id, &command_ids),
                )
                .await
                .unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("interrupt did not complete within {INTERRUPT_TIMEOUT:?}"))
                });
                if outcome.is_ok() {
                    tracing::info!(adapter, %local_id, "interrupt delivered off the command path");
                }
                report_outcomes(adapter, &events, &command_ids, outcome).await;
            });
        }
    })
}

/// Per-adapter execution context handed to [`Adapter::start`].
pub struct AdapterCtx {
    /// Outbound: adapter pushes events here; the daemon multiplexes them
    /// into the server WS.
    pub events: mpsc::Sender<AdapterEvent>,
    /// Inbound: daemon pushes commands targeting this adapter here.
    pub commands: mpsc::Receiver<AdapterCommand>,
    /// Inbound, out-of-band: `WatchPty` only, so a live view never queues
    /// behind a command whose socket round-trip can take 30s. `None` for
    /// adapters that declared no live view.
    pub pty_watch: Option<mpsc::Receiver<PtyWatch>>,
    /// Inbound, out-of-band: `Interrupt` only. `None` keeps interrupts on
    /// `commands`; an adapter that declared them must drain this.
    pub interrupts: Option<InterruptQueue>,
    /// Daemon-wide shutdown signal. Adapters MUST observe it and return
    /// cleanly when it fires.
    pub shutdown: CancellationToken,
    /// Adapter-specific declarative config from `adapters_enabled.config`.
    pub config: serde_json::Value,
    /// Authenticated client back to the cctui-server. Lets an adapter
    /// pull launch-time data the server owns — currently the per-session gateway
    /// env resolved from `sessions.account_id`. `None` outside a real daemon run
    /// (tests construct ctx without a server).
    pub server: Option<crate::client::ServerClient>,
    /// The daemon's machine key, paired with `server` for authenticated pulls.
    pub machine_key: Option<String>,
    /// Fires once per established server connection, including the first.
    /// An adapter owning live sessions must re-announce them on each edge: the
    /// server re-applies `daemon_lost` on every WS drop and only a fresh
    /// `SessionStarted` clears it. Carries no payload.
    pub connected: tokio::sync::broadcast::Receiver<()>,
}

#[async_trait::async_trait]
pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    async fn start(&self, ctx: AdapterCtx) -> anyhow::Result<()>;
}

/// Compile-time-registered adapter factory.
pub trait AdapterFactory: Send + Sync {
    fn id(&self) -> &'static str;
    fn build(&self, config: serde_json::Value) -> Box<dyn Adapter>;

    /// Whether this adapter, under `config`, drains [`AdapterCtx::pty_watch`].
    /// A `false` here keeps `WatchPty` on the command path, where it answers
    /// "unsupported"; a `true` that never drains the channel leaks watches.
    fn pty_watch(&self, _config: &serde_json::Value) -> bool {
        false
    }

    /// Whether this adapter, under `config`, drains [`AdapterCtx::interrupts`].
    fn interrupts(&self, _config: &serde_json::Value) -> bool {
        false
    }

    /// The binary this adapter launches under `config`, and the config key
    /// that overrides it. `None` opts out of the binary probe.
    fn binary(&self, _config: &serde_json::Value) -> Option<BinarySpec> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinarySpec {
    pub bin: String,
    pub config_key: &'static str,
}

/// How a [`SessionDriver`] answered a command.
pub enum Handled {
    /// The loop reports success for a correlated command.
    Done,
    /// The driver reports the outcome of a correlated command itself.
    Deferred,
}

/// The error every [`SessionDriver`] method an adapter does not implement
/// returns.
#[derive(Debug, thiserror::Error)]
#[error("{0} is not supported by this adapter")]
pub struct Unsupported(pub &'static str);

pub type CommandOutcome = anyhow::Result<Handled>;

fn unsupported(command: &'static str) -> CommandOutcome {
    Err(Unsupported(command).into())
}

/// One method per [`AdapterCommand`] variant, dispatched by
/// [`dispatch_command`]. An `Err` becomes a failed `CommandResult` for a
/// correlated command.
#[async_trait::async_trait]
pub trait SessionDriver: Send {
    fn adapter_id(&self) -> &'static str;

    async fn spawn(
        &mut self,
        spec: SessionSpec,
        command_id: Option<Uuid>,
        session_id: Option<Uuid>,
    ) -> CommandOutcome;

    async fn send_message(&mut self, local_id: String, text: String) -> CommandOutcome;

    async fn reply(
        &mut self,
        local_id: String,
        text: String,
        ask_picks: Option<Vec<Vec<usize>>>,
        env: BTreeMap<String, String>,
        command_id: Option<Uuid>,
        turn_id: Option<Uuid>,
    ) -> CommandOutcome;

    /// Recreate an idle gateway-bound worker after an authentication failure.
    /// Unsupported adapters fail closed rather than retrying the same credential.
    async fn recover_auth(
        &mut self,
        _local_id: &str,
        _env: &BTreeMap<String, String>,
    ) -> CommandOutcome {
        unsupported("recover_auth")
    }

    async fn kill(&mut self, local_id: String, signal: Option<i32>) -> CommandOutcome;

    async fn resume_marks(&mut self, _marks: Vec<(String, u64)>) -> CommandOutcome {
        unsupported("resume_marks")
    }

    async fn ack_marks(&mut self, _marks: Vec<(String, u64)>) -> CommandOutcome {
        unsupported("ack_marks")
    }

    async fn fork(
        &mut self,
        _parent_local_id: String,
        _spec: SessionSpec,
        _command_id: Option<Uuid>,
        _session_id: Option<String>,
        _extract: Option<ForkExtract>,
    ) -> CommandOutcome {
        unsupported("fork")
    }

    async fn interrupt(&mut self, _local_id: String, _command_id: Option<Uuid>) -> CommandOutcome {
        unsupported("interrupt")
    }

    async fn resume(
        &mut self,
        _local_id: String,
        _working_dir: Option<String>,
        _env: BTreeMap<String, String>,
        _command_id: Option<Uuid>,
    ) -> CommandOutcome {
        unsupported("resume")
    }

    async fn permission_response(
        &mut self,
        _local_id: String,
        _request_id: String,
        _allow: bool,
    ) -> CommandOutcome {
        unsupported("permission_response")
    }

    /// Native harnesses only know allow/deny, so the agent's option id is dropped.
    async fn permission_answer(
        &mut self,
        local_id: String,
        request_id: String,
        allow: bool,
        _option_id: Option<String>,
    ) -> CommandOutcome {
        self.permission_response(local_id, request_id, allow).await
    }

    async fn rename(&mut self, _local_id: String, _name: String) -> CommandOutcome {
        unsupported("rename")
    }

    async fn remove(
        &mut self,
        _local_id: String,
        _command_id: Option<Uuid>,
        _initiator: RemoveInitiator,
    ) -> CommandOutcome {
        unsupported("remove")
    }

    /// Delete what the session left on this machine. `None`: the driver sends
    /// the answer itself. A harness that has no such deletion keeps it.
    async fn purge(&mut self, _order: PurgeOrder) -> Option<PurgeOutcome> {
        Some(PurgeOutcome::Kept { why: PurgeKept::NotSupported })
    }

    async fn set_model(
        &mut self,
        _local_id: String,
        _model: Option<String>,
        _effort: Option<String>,
        _command_id: Option<Uuid>,
    ) -> CommandOutcome {
        unsupported("set_model")
    }

    async fn diagnose(&mut self, _local_id: String, _request_id: Uuid) -> CommandOutcome {
        unsupported("diagnose")
    }
}

/// Bounds the spans parked for commands an adapter never drains.
const MAX_PARKED_SPANS: usize = 256;

/// `daemon.command` spans waiting for their command to cross the adapter
/// channel, keyed by command id and stamped with their parking order.
#[derive(Default)]
struct ParkedSpans {
    spans: BTreeMap<Uuid, (u64, tracing::Span)>,
    next: u64,
}

impl ParkedSpans {
    /// When full, the oldest span goes: its command was never drained, and
    /// dropping the last handle ends it.
    fn park(&mut self, command_id: Uuid, span: tracing::Span) {
        if self.spans.len() >= MAX_PARKED_SPANS
            && !self.spans.contains_key(&command_id)
            && let Some(oldest) =
                self.spans.iter().min_by_key(|(_, (seq, _))| *seq).map(|(id, _)| *id)
        {
            self.spans.remove(&oldest);
        }
        self.next += 1;
        self.spans.insert(command_id, (self.next, span));
    }

    fn take(&mut self, command_id: Uuid) -> Option<tracing::Span> {
        self.spans.remove(&command_id).map(|(_, span)| span)
    }
}

static PARKED_SPANS: std::sync::LazyLock<std::sync::Mutex<ParkedSpans>> =
    std::sync::LazyLock::new(Default::default);

fn parked_spans() -> std::sync::MutexGuard<'static, ParkedSpans> {
    PARKED_SPANS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The consumer span for a server `Command`, parented to the server span
/// that built the frame when it carries a trace. [`tracing::Span::none`] with
/// the exporter off, so log lines keep their shape.
#[must_use]
pub fn command_span(
    adapter_id: &str,
    command: &AdapterCommand,
    trace: Option<&TraceCarrier>,
) -> tracing::Span {
    if !cctui_telemetry::enabled() {
        return tracing::Span::none();
    }
    let span = tracing::info_span!(
        "daemon.command",
        otel.kind = "consumer",
        messaging.system = "cctui-ws",
        messaging.operation = "process",
        code.function.name = "dispatch_command",
        adapter_id,
        command = command.kind_name(),
    );
    if let Some(trace) = trace {
        cctui_telemetry::set_parent(&span, &trace.traceparent, trace.tracestate.as_deref());
    }
    span
}

/// Hand `span` to the adapter task that will run `command_id`.
pub fn park_span(command_id: Option<Uuid>, span: &tracing::Span) {
    let Some(command_id) = command_id else { return };
    if span.is_none() {
        return;
    }
    parked_spans().park(command_id, span.clone());
}

/// The span parked for `command_id`, or [`tracing::Span::none`].
#[must_use]
pub fn take_span(command_id: Option<Uuid>) -> tracing::Span {
    command_id.and_then(|id| parked_spans().take(id)).unwrap_or_else(tracing::Span::none)
}

fn spawn_span(adapter: &str, spec: &SessionSpec, session_id: Option<&str>) -> tracing::Span {
    if !cctui_telemetry::enabled() {
        return tracing::Span::none();
    }
    session_spawn_span(adapter, session_id, spec.working_dir.as_deref())
}

fn session_spawn_span(adapter: &str, session_id: Option<&str>, cwd: Option<&str>) -> tracing::Span {
    tracing::info_span!(
        "session.spawn",
        adapter,
        session_id,
        cwd,
        otel.status_code = tracing::field::Empty,
        error.message = tracing::field::Empty,
    )
}

/// The `session.spawn` span of a session the daemon starts from its dispatch
/// payload, parented to the payload's `traceparent` when it carries one.
#[must_use]
pub fn boot_spawn_span(
    adapter: &str,
    session_id: &str,
    cwd: Option<&str>,
    payload: &serde_json::Value,
) -> tracing::Span {
    if !cctui_telemetry::enabled() {
        return tracing::Span::none();
    }
    parented_boot_span(adapter, session_id, cwd, payload)
}

fn parented_boot_span(
    adapter: &str,
    session_id: &str,
    cwd: Option<&str>,
    payload: &serde_json::Value,
) -> tracing::Span {
    let span = session_spawn_span(adapter, Some(session_id), cwd);
    if let Some(traceparent) = payload.get("traceparent").and_then(serde_json::Value::as_str) {
        cctui_telemetry::set_parent(&span, traceparent, None);
    }
    span
}

/// Stamp a `session.spawn` span with how its launch ended.
pub fn record_spawn_outcome(span: &tracing::Span, err: Option<&anyhow::Error>) {
    let Some(err) = err else {
        span.record("otel.status_code", "OK");
        return;
    };
    span.record("otel.status_code", "ERROR");
    span.record("error.message", tracing::field::display(err));
}

async fn in_spawn_span(
    span: tracing::Span,
    launch: impl std::future::Future<Output = CommandOutcome>,
) -> CommandOutcome {
    let outcome = launch.instrument(span.clone()).await;
    record_spawn_outcome(&span, outcome.as_ref().err());
    outcome
}

/// Route one command to its driver method and report its outcome, inside the
/// `daemon.command` span the supervisor parked for it.
pub async fn dispatch_command<D: SessionDriver + ?Sized>(
    driver: &mut D,
    events: &mpsc::Sender<AdapterEvent>,
    cmd: AdapterCommand,
) {
    let span = take_span(cmd.command_id());
    dispatch(driver, events, cmd).instrument(span).await;
}

/// The only `match` over [`AdapterCommand`] the adapters have; it has no
/// wildcard arm, so a new variant needs a driver method.
async fn dispatch<D: SessionDriver + ?Sized>(
    driver: &mut D,
    events: &mpsc::Sender<AdapterEvent>,
    cmd: AdapterCommand,
) {
    let command_id = cmd.command_id();
    let outcome = match cmd {
        AdapterCommand::ResumeMarks { marks } => driver.resume_marks(marks).await,
        AdapterCommand::AckMarks { marks } => driver.ack_marks(marks).await,
        AdapterCommand::SendMessage { local_id, text, .. } => {
            driver.send_message(local_id, text).await
        }
        AdapterCommand::Kill { local_id, signal } => driver.kill(local_id, signal).await,
        AdapterCommand::Spawn { spec, command_id, session_id } => {
            let session = session_id.as_ref().map(ToString::to_string);
            let span = spawn_span(driver.adapter_id(), &spec, session.as_deref());
            in_spawn_span(span, driver.spawn(spec, command_id, session_id)).await
        }
        AdapterCommand::Fork { parent_local_id, spec, command_id, session_id, extract } => {
            let span = spawn_span(driver.adapter_id(), &spec, session_id.as_deref());
            in_spawn_span(span, driver.fork(parent_local_id, spec, command_id, session_id, extract))
                .await
        }
        AdapterCommand::Reply {
            local_id,
            text,
            ask_picks,
            env,
            command_id,
            turn_id,
            recover_auth,
            prompt_id,
        } => {
            // It may have waited behind other commands while the question changed.
            let open = prompt_id.is_none_or(|id| crate::promptids::may_be_open(&local_id, &id));
            let recovery = if !open {
                Err(anyhow::anyhow!(cctui_proto::adapter::ANSWERED_ALREADY))
            } else if recover_auth {
                driver.recover_auth(&local_id, &env).await
            } else {
                Ok(Handled::Done)
            };
            match recovery {
                Ok(_) => driver.reply(local_id, text, ask_picks, env, command_id, turn_id).await,
                Err(err) => Err(err),
            }
        }
        AdapterCommand::Interrupt { local_id, command_id } => {
            driver.interrupt(local_id, command_id).await
        }
        AdapterCommand::Resume { local_id, working_dir, env, command_id } => {
            driver.resume(local_id, working_dir, env, command_id).await
        }
        AdapterCommand::PermissionResponse { local_id, request_id, allow, option_id } => {
            driver.permission_answer(local_id, request_id, allow, option_id).await
        }
        AdapterCommand::Rename { local_id, name } => driver.rename(local_id, name).await,
        AdapterCommand::Remove { local_id, command_id, initiator } => {
            driver.remove(local_id, command_id, initiator).await
        }
        AdapterCommand::SetModel { local_id, model, effort, command_id } => {
            driver.set_model(local_id, model, effort, command_id).await
        }
        AdapterCommand::Diagnose { local_id, request_id } => {
            driver.diagnose(local_id, request_id).await
        }
        AdapterCommand::Purge {
            local_id,
            command_id,
            working_dir,
            quiet_secs,
            seen_bytes,
            expires_at,
        } => {
            let quiet = std::time::Duration::from_secs(quiet_secs);
            let order =
                PurgeOrder { local_id, command_id, working_dir, quiet, seen_bytes, expires_at };
            let (local_id, late) = (order.local_id.clone(), chrono::Utc::now() > order.expires_at);
            let outcome = if late {
                Some(PurgeOutcome::Kept { why: PurgeKept::Late })
            } else {
                driver.purge(order).await
            };
            if let Some(outcome) = outcome {
                report_purge(events, local_id, command_id, outcome).await;
            }
            Ok(Handled::Done)
        }
        // Routed onto the adapter's `pty_watch` channel by the supervisor.
        AdapterCommand::WatchPty { local_id, watch } => {
            tracing::warn!(%local_id, watch, "watch_pty reached the command loop");
            Ok(Handled::Done)
        }
        // Flipped on the daemon-wide gate by the supervisor.
        AdapterCommand::WatchText { local_id, watch } => {
            tracing::warn!(%local_id, watch, "watch_text reached the command loop");
            Ok(Handled::Done)
        }
        // Served against the pod's guard by the supervisor.
        AdapterCommand::GuardTransition { local_id, step, .. } => {
            tracing::warn!(%local_id, %step, "guard_transition reached the command loop");
            Ok(Handled::Done)
        }
    };
    report_outcome(driver.adapter_id(), events, command_id, outcome).await;
}

/// [`AdapterCommand::Purge`] as a driver gets it.
pub struct PurgeOrder {
    pub local_id: String,
    pub command_id: Uuid,
    pub working_dir: String,
    pub quiet: std::time::Duration,
    pub seen_bytes: u64,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

pub async fn report_purge(
    events: &mpsc::Sender<AdapterEvent>,
    local_id: String,
    command_id: Uuid,
    outcome: PurgeOutcome,
) {
    tracing::info!(%local_id, ?outcome, "session purge");
    if events.send(AdapterEvent::Purged { local_id, command_id, outcome }).await.is_err() {
        tracing::warn!(%command_id, "purge answer dropped: event channel closed");
    }
}

async fn report_outcome(
    adapter: &'static str,
    events: &mpsc::Sender<AdapterEvent>,
    command_id: Option<Uuid>,
    outcome: CommandOutcome,
) {
    report_outcomes(adapter, events, command_id.as_slice(), outcome).await;
}

async fn report_outcomes(
    adapter: &'static str,
    events: &mpsc::Sender<AdapterEvent>,
    command_ids: &[Uuid],
    outcome: CommandOutcome,
) {
    let error = match outcome {
        Ok(Handled::Deferred) => return,
        Ok(Handled::Done) => None,
        Err(err) => {
            if err.is::<Unsupported>() {
                tracing::debug!(adapter, %err, "command not supported");
            } else {
                tracing::warn!(adapter, %err, "command dispatch failed");
            }
            Some(err.to_string())
        }
    };
    let span = child_span!("daemon.report_outcome", "report_outcomes", ok = error.is_none());
    async {
        for &command_id in command_ids {
            let ok = error.is_none();
            let event = AdapterEvent::CommandResult { command_id, ok, error: error.clone() };
            if events.send(event).await.is_err() {
                tracing::debug!(adapter, %command_id, "command result dropped: event channel closed");
            }
        }
    }
    .instrument(span)
    .await;
}

/// Feed `commands` to `driver` one at a time until shutdown fires or the
/// sender closes.
pub async fn run_command_loop<D: SessionDriver + ?Sized>(
    driver: &mut D,
    commands: &mut mpsc::Receiver<AdapterCommand>,
    events: &mpsc::Sender<AdapterEvent>,
    shutdown: &CancellationToken,
) {
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            cmd = commands.recv() => {
                let Some(cmd) = cmd else { return };
                dispatch_command(driver, events, cmd).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_are_not_parked_with_the_exporter_off() {
        let id = Uuid::new_v4();
        let cmd = AdapterCommand::Kill { local_id: "s1".into(), signal: None };
        let span = command_span("codex", &cmd, None);
        park_span(Some(id), &span);
        assert!(take_span(Some(id)).is_none());
        assert!(take_span(None).is_none());
    }

    #[test]
    fn a_full_parking_lot_evicts_and_ends_the_oldest_span() {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
        use tracing_subscriber::layer::SubscriberExt as _;

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(exporter.clone()).build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
        let ids: Vec<Uuid> = (0..=MAX_PARKED_SPANS).map(|_| Uuid::new_v4()).collect();
        let mut parked = ParkedSpans::default();
        tracing::subscriber::with_default(subscriber, || {
            for (n, id) in ids.iter().enumerate() {
                parked.park(*id, tracing::info_span!("daemon.command", n));
            }
        });

        assert_eq!(parked.spans.len(), MAX_PARKED_SPANS);
        assert!(parked.take(ids[0]).is_none(), "the oldest span was evicted");
        let newest = parked.take(ids[MAX_PARKED_SPANS]).expect("the newest span is still parked");
        assert!(!newest.is_none());
        let finished = exporter.get_finished_spans().expect("exporter readable");
        assert_eq!(finished.len(), 1, "only the evicted span has ended: {finished:?}");
        let first =
            |kv: &opentelemetry::KeyValue| kv.key.as_str() == "n" && kv.value.as_str() == "0";
        assert!(finished[0].attributes.iter().any(first), "{finished:?}");
    }

    #[test]
    fn a_boot_dispatch_opens_a_spawn_span_under_the_carried_traceparent() {
        use opentelemetry::trace::{SpanId, Status, TracerProvider as _};
        use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
        use tracing_subscriber::layer::SubscriberExt as _;

        const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
        const PARENT_ID: &str = "00f067aa0ba902b7";

        let traced = serde_json::json!({
            "prompt": "go",
            "traceparent": format!("00-{TRACE_ID}-{PARENT_ID}-01"),
        });
        assert!(boot_spawn_span("codex", "sess-off", None, &traced).is_none());

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(exporter.clone()).build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
        tracing::subscriber::with_default(subscriber, || {
            let span = parented_boot_span("codex", "sess-boot", Some("/workspace"), &traced);
            record_spawn_outcome(&span, None);
            let root = parented_boot_span("codex", "sess-root", None, &serde_json::json!({}));
            record_spawn_outcome(&root, Some(&anyhow::anyhow!("no socket")));
        });

        let spans = exporter.get_finished_spans().expect("exporter readable");
        let session = |id: &str| {
            spans
                .iter()
                .find(|s| {
                    s.name == "session.spawn"
                        && s.attributes
                            .iter()
                            .any(|kv| kv.key.as_str() == "session_id" && kv.value.as_str() == id)
                })
                .unwrap_or_else(|| panic!("session.spawn for {id} exported: {spans:?}"))
        };
        let boot = session("sess-boot");
        assert_eq!(boot.span_context.trace_id().to_string(), TRACE_ID);
        assert_eq!(boot.parent_span_id.to_string(), PARENT_ID);
        assert_eq!(boot.status, Status::Ok);

        let root = session("sess-root");
        assert_ne!(root.span_context.trace_id().to_string(), TRACE_ID);
        assert_eq!(root.parent_span_id, SpanId::INVALID);
        assert!(matches!(root.status, Status::Error { .. }), "{:?}", root.status);
    }

    #[test]
    fn io_spans_open_only_under_a_command_span() {
        use opentelemetry::trace::TracerProvider as _;
        use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
        use tracing_subscriber::layer::SubscriberExt as _;

        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(exporter.clone()).build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("test")));
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        tracing::subscriber::with_default(subscriber, || {
            rt.block_on(async {
                let (tx, _rx) = mpsc::channel(4);
                report_outcomes("test", &tx, &[Uuid::new_v4()], Ok(Handled::Done)).await;
                let command = tracing::info_span!("daemon.command");
                report_outcomes("test", &tx, &[Uuid::new_v4()], Ok(Handled::Done))
                    .instrument(command)
                    .await;
            });
        });

        let spans = exporter.get_finished_spans().expect("exporter readable");
        let reports: Vec<_> = spans.iter().filter(|s| s.name == "daemon.report_outcome").collect();
        assert_eq!(reports.len(), 1, "the poll-path report opens no span: {spans:?}");
        let command = spans.iter().find(|s| s.name == "daemon.command").expect("command span");
        assert_eq!(reports[0].parent_span_id, command.span_context.span_id());
    }

    #[test]
    fn interrupts_coalesce_per_session_in_arrival_order() {
        let queue = InterruptQueue::default();
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        queue.push("s1", Some(a));
        queue.push("s2", None);
        queue.push("s1", Some(b));
        queue.push("s2", Some(c));
        assert_eq!(
            queue.drain(),
            vec![
                PendingInterrupt { local_id: "s1".to_owned(), command_ids: vec![a, b] },
                PendingInterrupt { local_id: "s2".to_owned(), command_ids: vec![c] },
            ],
        );
        assert!(queue.drain().is_empty());
    }

    #[test]
    fn spamming_stop_caps_the_kept_ids() {
        let queue = InterruptQueue::default();
        for _ in 0..(MAX_COALESCED_IDS * 4) {
            queue.push("s1", Some(Uuid::new_v4()));
        }
        let pending = queue.drain();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].command_ids.len(), MAX_COALESCED_IDS);
    }

    #[tokio::test]
    async fn next_wakes_on_a_push_made_before_it_waits() {
        let queue = InterruptQueue::default();
        queue.push("s1", None);
        let got = tokio::time::timeout(Duration::from_secs(1), queue.next()).await.unwrap();
        assert_eq!(got.local_id, "s1");
        let waiter = tokio::spawn({
            let queue = queue.clone();
            async move { queue.next().await }
        });
        tokio::task::yield_now().await;
        queue.push("s2", None);
        let got = tokio::time::timeout(Duration::from_secs(1), waiter).await.unwrap().unwrap();
        assert_eq!(got.local_id, "s2");
    }

    struct Blocked {
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl Interrupter for Blocked {
        async fn interrupt(&self, local_id: &str, _command_ids: &[Uuid]) -> CommandOutcome {
            if local_id == "stuck" {
                self.release.notified().await;
            }
            Ok(Handled::Done)
        }
    }

    #[tokio::test]
    async fn a_slow_interrupt_does_not_hold_up_another_session() {
        let queue = InterruptQueue::default();
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        let release = Arc::new(tokio::sync::Notify::new());
        let pump = spawn_interrupt_pump(
            "test",
            queue.clone(),
            Arc::new(Blocked { release: Arc::clone(&release) }),
            events_tx,
            shutdown.clone(),
        );
        let (stuck, fast) = (Uuid::new_v4(), Uuid::new_v4());
        queue.push("stuck", Some(stuck));
        queue.push("fast", Some(fast));
        let first = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .expect("the second session's interrupt must not wait for the first")
            .unwrap();
        assert!(matches!(
            first,
            AdapterEvent::CommandResult { command_id, ok: true, .. } if command_id == fast
        ));
        release.notify_one();
        let second =
            tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await.unwrap().unwrap();
        assert!(matches!(
            second,
            AdapterEvent::CommandResult { command_id, ok: true, .. } if command_id == stuck
        ));
        shutdown.cancel();
        pump.await.unwrap();
    }

    struct Failing;

    #[async_trait::async_trait]
    impl Interrupter for Failing {
        async fn interrupt(&self, _local_id: &str, _command_ids: &[Uuid]) -> CommandOutcome {
            Err(anyhow::anyhow!("no live session"))
        }
    }

    #[tokio::test]
    async fn every_coalesced_id_hears_the_outcome() {
        let queue = InterruptQueue::default();
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        queue.push("s1", [a, b]);
        let pump =
            spawn_interrupt_pump("test", queue, Arc::new(Failing), events_tx, shutdown.clone());
        let mut answered = Vec::new();
        for _ in 0..2 {
            match tokio::time::timeout(Duration::from_secs(1), events_rx.recv()).await.unwrap() {
                Some(AdapterEvent::CommandResult { command_id, ok: false, error }) => {
                    assert_eq!(error.as_deref(), Some("no live session"));
                    answered.push(command_id);
                }
                other => panic!("expected a failed CommandResult, got {other:?}"),
            }
        }
        assert_eq!(answered, vec![a, b]);
        shutdown.cancel();
        pump.await.unwrap();
    }
}
