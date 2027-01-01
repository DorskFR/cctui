//! Daemon supervisor.
//!
//! Owns the WS connection, the per-adapter channels, and the reconnect
//! loop. Reconnect backoff: 5s → 10s → 20s → 60s (capped). On every
//! successful (re)connect we honour the freshest `Reconcile` from the
//! server — adapters not in the new manifest are shut down; new adapters
//! are spawned.

use std::collections::HashMap;
use std::time::Duration;

use cctui_crypto::redact::{self, CompiledPatterns};
use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use cctui_proto::api::DaemonAdapterConfig;
use cctui_proto::backoff::Backoff;
use cctui_proto::ws::{DaemonFrameDown, DaemonFrameUp, SecretScrubConfig};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::adapter_runtime::AdapterFactory;
use crate::bus::build_ctx;
use crate::client::ServerClient;
use crate::counters::{BandwidthCounters, Subsystem};
use crate::sendguard::{MAX_ATTEMPTS, MAX_PAYLOAD_BYTES, SendGuard};

/// Gap before the first retry of a refused job removal. It doubles on
/// every further refusal (see [`purge_gap`]).
const PURGE_RETRY: Duration = Duration::from_mins(10);
/// Ceiling of the doubling gap. A removal that can never succeed (an
/// `EACCES` on a root-owned file, a worktree that is the cwd of a live
/// session) is still retried, once a day, instead of every ten minutes
/// forever: a 14-job backlog at ten minutes is ~2000 log lines a day.
const PURGE_RETRY_MAX: Duration = Duration::from_hours(24);

/// WS keepalive ping interval. Must be shorter than any idle timeout on
/// the path (ingress, NAT, load balancer). 20s is comfortably below the
/// typical 60s defaults.
const PING_INTERVAL: Duration = Duration::from_secs(20);

/// If no frame (incl. the server's auto-Pong to our Ping) arrives within
/// this window, the connection is treated as half-open and torn down so the
/// reconnect loop re-establishes it. ~3 missed pings. Without this the
/// daemon can sit forever on a dead TCP socket (`sink.send` buffers into the
/// kernel without erroring, `stream.next` blocks) and the web UI reports
/// "daemon offline" until a manual restart.
const LIVENESS_TIMEOUT: Duration = Duration::from_mins(1);

/// Ceiling on one WS send. A send blocking longer than the liveness window is a
/// dead peer whose socket buffer filled: without this bound it starves the ping
/// arm of the same `select!`, and half-open detection — which only runs on that
/// arm — never fires.
const SEND_TIMEOUT: Duration = LIVENESS_TIMEOUT;

/// Ceiling on the TLS handshake and WS upgrade. A stalled connect otherwise
/// hangs the reconnect loop forever, with no backoff attempt to show for it.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Shutdown is already past the point of useful work: a dead socket must not
/// hold teardown open until SIGKILL.
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// Micro-batch window: adapter events queued within this window are
/// coalesced into one frame before compress+chunk, so cross-event redundancy
/// compresses far better. Heartbeats and control frames bypass it.
const BATCH_WINDOW: Duration = Duration::from_millis(250);

/// The same with words of the conversation in it, which somebody waits for: long enough for what
/// was read together.
const WORDS_WINDOW: Duration = Duration::from_millis(10);

/// Flush the batch early once the buffered (uncompressed) bytes reach this, so a
/// burst doesn't grow the pre-compression buffer unbounded.
const BATCH_MAX_BYTES: usize = 1024 * 1024;

/// On shutdown, once every adapter has stopped, keep draining adapter events
/// this long past the last one before the WS closes. Hard-capped by
/// [`SHUTDOWN_DRAIN_MAX`].
const SHUTDOWN_DRAIN_QUIET: Duration = Duration::from_millis(500);

/// How often the shutdown drain rechecks whether the adapters have stopped.
const SHUTDOWN_DRAIN_POLL: Duration = Duration::from_millis(25);

/// Absolute ceiling on the shutdown drain so a busy adapter can't hold teardown
/// open indefinitely.
const SHUTDOWN_DRAIN_MAX: Duration = Duration::from_secs(3);

/// Ceiling on how long a cancelled adapter may take to exit before the next
/// connection rebuilds it anyway.
const ADAPTER_STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Connect-edge broadcast depth. An adapter that lags past this sees `Lagged`,
/// which is still an edge — the signal carries no payload.
const CONNECT_SIGNAL_BUFFER: usize = 8;

/// Share of the command channel (one slot in this many) a transcript ack
/// leaves free for the commands that cannot be dropped (spawns, prompts,
/// permission answers): 16 of the 64 slots.
const ACK_HEADROOM_DIVISOR: usize = 4;

/// One WS send, bounded by [`SEND_TIMEOUT`]. An expiry is an error so the
/// caller tears the connection down and the reconnect loop takes over.
async fn send_bounded(sink: &mut WsSink, msg: Message) -> anyhow::Result<()> {
    match tokio::time::timeout(SEND_TIMEOUT, sink.send(msg)).await {
        Ok(res) => res.map_err(anyhow::Error::new),
        Err(_) => anyhow::bail!(
            "WS send blocked for {}s — treating the connection as dead",
            SEND_TIMEOUT.as_secs()
        ),
    }
}

fn send_refusal(
    refusal: crate::framegate::Refusal,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    match refusal {
        crate::framegate::Refusal::Reply(up) => send_reply(frame_up_tx, *up),
        crate::framegate::Refusal::Command { adapter_id, command_id, error } => {
            reject_command(adapter_id, command_id, error, event_tx, frame_up_tx);
        }
        crate::framegate::Refusal::Drop => {}
    }
}

/// A silent drop leaves the server-side waiter hanging, so a full event
/// channel falls through to the WS lane rather than giving up. Neither path
/// may block: this runs in the transport loop.
fn reject_command(
    adapter_id: String,
    command_id: uuid::Uuid,
    error: String,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    crate::replyledger::settle(command_id, false);
    answer_command(adapter_id, command_id, Some(error), event_tx, frame_up_tx);
}

fn not_fetched(
    frame: DaemonFrameDown,
    error: String,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    match frame {
        DaemonFrameDown::StageFiles { request_id, .. } => send_reply(
            frame_up_tx,
            DaemonFrameUp::StageFilesResult {
                request_id,
                ok: false,
                paths: Vec::new(),
                error: Some(error),
            },
        ),
        DaemonFrameDown::Command { adapter_id, command, .. } => {
            if let Some(command_id) = command.command_id() {
                reject_command(adapter_id, command_id, error, event_tx, frame_up_tx);
            }
        }
        _ => {}
    }
}

/// The answer to a reply or a start that was here before; its result may have been lost
/// with the link.
fn answer_repeat(
    adapter_id: String,
    command_id: uuid::Uuid,
    repeat: crate::replyledger::Repeat,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    use crate::replyledger::Repeat;
    tracing::info!(%adapter_id, %command_id, ?repeat, "command was here before; not given again");
    let error = match repeat {
        Repeat::Working => {
            if let Some(held) = crate::replyledger::still_held(command_id) {
                send_answer(adapter_id, held, event_tx, frame_up_tx);
            }
            return;
        }
        Repeat::Delivered => None,
        Repeat::Failed(why) => Some(why.to_owned()),
    };
    answer_command(adapter_id, command_id, error, event_tx, frame_up_tx);
}

fn answer_command(
    adapter_id: String,
    command_id: uuid::Uuid,
    error: Option<String>,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    let event = AdapterEvent::CommandResult { command_id, ok: error.is_none(), error };
    send_answer(adapter_id, event, event_tx, frame_up_tx);
}

fn send_answer(
    adapter_id: String,
    event: AdapterEvent,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
) {
    if let Err(err) = event_tx.try_send((adapter_id, event)) {
        let (mpsc::error::TrySendError::Full((adapter_id, event))
        | mpsc::error::TrySendError::Closed((adapter_id, event))) = err;
        if let Err(err) = frame_up_tx.try_send(DaemonFrameUp::Event { adapter_id, event }) {
            tracing::error!(
                %err,
                "command result reached neither lane; the caller will time out"
            );
        }
    }
}

/// Bound on one read of a user-chosen folder. A folder the daemon lost
/// access to can block `open()` instead of failing it.
const FOLDER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Run a folder read on a blocking thread under [`FOLDER_READ_TIMEOUT`]. On
/// timeout the thread is left to finish: a blocked `open()` cannot be
/// cancelled.
async fn folder_read<T: Send + 'static>(
    read: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    match tokio::time::timeout(FOLDER_READ_TIMEOUT, tokio::task::spawn_blocking(read)).await {
        Ok(joined) => joined?,
        Err(_) => anyhow::bail!(
            "access blocked: the folder did not answer within {}s",
            FOLDER_READ_TIMEOUT.as_secs()
        ),
    }
}

/// Answer a folder request off the transport loop, which must never wait on
/// the filesystem.
fn spawn_folder_reply(
    frame_up_tx: mpsc::Sender<DaemonFrameUp>,
    reply: impl std::future::Future<Output = DaemonFrameUp> + Send + 'static,
) {
    tokio::spawn(async move {
        if frame_up_tx.send(reply.await).await.is_err() {
            tracing::warn!("frame_up channel closed; dropping a folder reply");
        }
    });
}

/// Queue a correlated reply without awaiting the channel: the transport loop
/// is its only reader, so blocking here on a full channel would deadlock it.
fn send_reply(frame_up_tx: &mpsc::Sender<DaemonFrameUp>, up: DaemonFrameUp) {
    match frame_up_tx.try_send(up) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(up)) => {
            let tx = frame_up_tx.clone();
            tokio::spawn(async move {
                if tx.send(up).await.is_err() {
                    tracing::warn!("frame_up channel closed; dropping a correlated reply");
                }
            });
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            tracing::warn!("frame_up channel closed; dropping a correlated reply");
        }
    }
}

/// Same, on the shorter shutdown budget.
async fn send_shutdown(sink: &mut WsSink, msg: Message) -> anyhow::Result<()> {
    match tokio::time::timeout(SHUTDOWN_FLUSH_TIMEOUT, sink.send(msg)).await {
        Ok(res) => res.map_err(anyhow::Error::new),
        Err(_) => anyhow::bail!("send did not complete within {SHUTDOWN_FLUSH_TIMEOUT:?}"),
    }
}

/// Sleep until `deadline`, or never when there's nothing buffered to flush.
async fn wait_deadline(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending().await,
    }
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsSink = futures_util::stream::SplitSink<WsStream, Message>;

/// Micro-batch buffer: adapter events accumulate here for up to
/// `BATCH_WINDOW`, then flush as one compress+chunk frame.
#[derive(Default)]
struct EventBatch {
    frames: Vec<Vec<u8>>,
    /// The frames among `frames` that are worth sending again, see
    /// [`Unconfirmed`].
    content: Vec<Vec<u8>>,
    bytes: usize,
    deadline: Option<tokio::time::Instant>,
}

/// Conversation content written to the socket that nothing has confirmed yet.
///
/// A write into a dead connection succeeds, so only the server's Pong to a
/// later Ping proves that it read what came before. What is still here when
/// the connection ends goes out first on the next one.
#[derive(Default)]
struct Unconfirmed {
    frames: std::collections::VecDeque<Vec<u8>>,
    bytes: usize,
    /// How many frames were confirmed or let go before the first one held.
    before: u64,
}

/// Bound on what [`Unconfirmed`] holds; past it the oldest frames are let go.
const UNCONFIRMED_MAX_BYTES: usize = 16 * 1024 * 1024;

impl Unconfirmed {
    fn sent(&mut self, frames: Vec<Vec<u8>>) {
        for frame in frames {
            self.bytes += frame.len();
            self.frames.push_back(frame);
        }
        while self.bytes > UNCONFIRMED_MAX_BYTES {
            self.pop();
        }
    }

    fn pop(&mut self) {
        if let Some(frame) = self.frames.pop_front() {
            self.bytes -= frame.len();
            self.before += 1;
        }
    }

    /// The payload of a Ping sent now: the number of frames written before it.
    fn ping(&self) -> Vec<u8> {
        (self.before + self.frames.len() as u64).to_be_bytes().to_vec()
    }

    fn on_frame(&mut self, msg: &Message) {
        if let Message::Pong(payload) = msg {
            self.confirm(payload);
        }
    }

    /// The server answered the Ping that carried `payload`.
    fn confirm(&mut self, payload: &[u8]) {
        let Ok(count) = payload.try_into().map(u64::from_be_bytes) else { return };
        while self.before < count && !self.frames.is_empty() {
            self.pop();
        }
    }
}

/// What the server stores once however often it arrives. A status or a prompt
/// is not: sent again, it could bring back a state that has passed. The start
/// of a session is, since the server drops the content of one it never met.
const fn is_content(event: &AdapterEvent) -> bool {
    matches!(
        event,
        AdapterEvent::SessionStarted { .. }
            | AdapterEvent::Message { .. }
            | AdapterEvent::ToolUse { .. }
            | AdapterEvent::TokenUsage { .. }
    )
}

impl EventBatch {
    fn push(&mut self, up: Vec<u8>) {
        self.bytes = self.bytes.saturating_add(up.len());
        self.frames.push(up);
        self.deadline.get_or_insert_with(|| tokio::time::Instant::now() + BATCH_WINDOW);
        if self.bytes >= BATCH_MAX_BYTES {
            self.deadline = Some(tokio::time::Instant::now());
        }
    }

    fn push_event(&mut self, adapter_id: String, event: AdapterEvent) -> serde_json::Result<()> {
        let content = is_content(&event);
        let words = matches!(event, AdapterEvent::Message { .. });
        if let Some(frame) = encode_event(adapter_id, event, harness_models_supported())? {
            if content {
                self.content.push(frame.clone());
            }
            self.push(frame);
            if words {
                let soon = tokio::time::Instant::now() + WORDS_WINDOW;
                self.deadline = self.deadline.map(|due| due.min(soon));
            }
        }
        Ok(())
    }

    /// Put content the last connection may have lost back in front.
    fn restore(&mut self, unconfirmed: Unconfirmed) {
        let mut frames: Vec<Vec<u8>> = unconfirmed.frames.into();
        if frames.is_empty() {
            return;
        }
        self.bytes += unconfirmed.bytes;
        let mut content = frames.clone();
        content.append(&mut self.content);
        self.content = content;
        frames.append(&mut self.frames);
        self.frames = frames;
        self.deadline.get_or_insert_with(tokio::time::Instant::now);
    }

    fn take(&mut self) -> Vec<Vec<u8>> {
        self.deadline = None;
        self.bytes = 0;
        std::mem::take(&mut self.frames)
    }
}

pub struct Supervisor {
    client: ServerClient,
    machine_key: String,
    factories: Vec<Box<dyn AdapterFactory>>,
    /// A chunked transfer interrupted by a disconnect, kept across reconnects so
    /// the next connection resumes from the last acked chunk rather than byte
    /// zero.
    pending_transfer: std::sync::Mutex<Option<PendingTransfer>>,
    /// Events batched but not yet flushed when the connection died, sent first
    /// on the next one rather than dropped with it.
    pending_batch: std::sync::Mutex<EventBatch>,
    /// Per-content-hash give-up tracker: size/attempts caps + tombstones so a
    /// poison transfer can't wedge the pipeline.
    guard: std::sync::Mutex<SendGuard>,
    /// Frames whose files have been fetched, back on their way. They outlive the
    /// connection that brought them.
    fetched_tx: mpsc::UnboundedSender<DaemonFrameDown>,
    fetched_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<DaemonFrameDown>>,
    /// Per-subsystem byte counters, shared with the HTTP client.
    counters: BandwidthCounters,
    /// Host CPU / memory / disk sampler for the heartbeat's `resources` block.
    resources: std::sync::Mutex<crate::resources::ResourceSampler>,
    /// Broadcast of connect edges; every adapter ctx holds a subscription.
    connected: tokio::sync::broadcast::Sender<()>,
    /// WS keepalive cadence; [`PING_INTERVAL`] outside tests.
    ping_interval: Duration,
    /// Set once the current connection has received its first `Reconcile`.
    /// A connection that got that far was healthy, so its failure starts the
    /// reconnect schedule over instead of inheriting the escalated delay of
    /// failures hours earlier.
    established: std::sync::atomic::AtomicBool,
    /// The in-flight purge of leaked claude jobs (see `purge_leaked_jobs`),
    /// aborted and restarted whenever a fresh archived list arrives.
    purge: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
    /// When each session's job removal was last queued and how many times
    /// it was found still on disk afterwards, so a refused `claude rm` is
    /// retried on a doubling gap (see [`purge_gap`]), not every heartbeat.
    purge_attempts: std::sync::Mutex<HashMap<String, PurgeAttempt>>,
}

/// One archived session's removal history, kept while its job dir is
/// still on disk and dropped as soon as it is gone.
#[derive(Debug, Clone, Copy)]
struct PurgeAttempt {
    /// When the last `Remove` was queued.
    at: tokio::time::Instant,
    /// How many earlier attempts left the job dir in place.
    failures: u32,
}

/// Gap to wait after `failures` unsuccessful attempts: [`PURGE_RETRY`]
/// doubled per failure, capped at [`PURGE_RETRY_MAX`].
fn purge_gap(failures: u32) -> Duration {
    let doubled = PURGE_RETRY.saturating_mul(1u32 << failures.min(16));
    doubled.min(PURGE_RETRY_MAX)
}

/// Split `ids` (the archived sessions whose job dir is still on disk) into
/// the ones due for a removal attempt now, recording that attempt. Ids no
/// longer listed have been removed: their history is forgotten, so a job
/// that leaks again starts from the first gap.
fn purge_due(
    attempts: &mut HashMap<String, PurgeAttempt>,
    ids: Vec<String>,
    now: tokio::time::Instant,
) -> Vec<String> {
    attempts.retain(|id, _| ids.contains(id));
    let mut due = Vec::new();
    for id in ids {
        match attempts.get_mut(&id) {
            None => {
                attempts.insert(id.clone(), PurgeAttempt { at: now, failures: 0 });
                due.push(id);
            }
            Some(attempt) if now.duration_since(attempt.at) >= purge_gap(attempt.failures) => {
                attempt.failures += 1;
                attempt.at = now;
                tracing::info!(
                    id = %id,
                    failures = attempt.failures,
                    next_gap_secs = purge_gap(attempt.failures).as_secs(),
                    "claude job still on disk after removal; retrying"
                );
                due.push(id);
            }
            Some(_) => {}
        }
    }
    due
}

impl Supervisor {
    #[must_use]
    pub fn new(
        client: ServerClient,
        machine_key: String,
        factories: Vec<Box<dyn AdapterFactory>>,
    ) -> Self {
        let counters = client.counters();
        let (fetched_tx, fetched_rx) = mpsc::unbounded_channel();
        Self {
            fetched_tx,
            fetched_rx: tokio::sync::Mutex::new(fetched_rx),
            client,
            machine_key,
            factories,
            pending_transfer: std::sync::Mutex::new(None),
            pending_batch: std::sync::Mutex::default(),
            guard: std::sync::Mutex::new(SendGuard::open_default()),
            counters,
            resources: std::sync::Mutex::new(crate::resources::ResourceSampler::new()),
            connected: tokio::sync::broadcast::Sender::new(CONNECT_SIGNAL_BUFFER),
            ping_interval: PING_INTERVAL,
            established: std::sync::atomic::AtomicBool::new(false),
            purge: std::sync::Mutex::new(None),
            purge_attempts: std::sync::Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    const fn with_ping_interval(mut self, interval: Duration) -> Self {
        self.ping_interval = interval;
        self
    }

    /// Run the connect/reconnect loop until `shutdown` fires.
    pub async fn run(self, shutdown: CancellationToken) {
        // The `CctuiAgent` tool socket outlives individual WS connections: a
        // session's tool call must not fail just because the daemon is between
        // reconnects.
        if crate::agenttool::is_available(&self.machine_key) {
            let path = crate::agenttool::socket_path();
            let client = self.client.clone();
            let machine_key = self.machine_key.clone();
            let shutdown = shutdown.clone();
            tokio::spawn(async move {
                if let Err(err) = crate::agenttool::serve(path, client, machine_key, shutdown).await
                {
                    tracing::warn!(%err, "CctuiAgent tool listener exited");
                }
            });
        }
        crate::adapters::uploads::fetch::clear_incoming();
        crate::configsweep::spawn_loop(shutdown.clone());
        crate::toolblock_followup::start(
            self.client.clone(),
            self.machine_key.clone(),
            shutdown.clone(),
        );
        crate::dispatch::start_result_relay(
            self.client.clone(),
            self.machine_key.clone(),
            shutdown.clone(),
        );

        // Adapters live for the life of the process, not of a connection: their
        // tokens own live session subprocesses (`opencode serve`, `codex
        // app-server`, headless claude), so tearing them down on a WS drop would
        // kill running work. The WS is only the transport.
        let mut running: HashMap<String, AdapterRunning> = HashMap::new();
        let (event_tx, adapter_rx) = mpsc::channel::<(String, AdapterEvent)>(256);
        let mut event_rx = spawn_observer(adapter_rx);
        crate::dispatch::register_event_sink(event_tx.clone());
        crate::guardwatch::start(event_tx.clone(), shutdown.clone());

        let mut backoff = Backoff::reconnect();
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            crate::loopwatch::beat(crate::loopwatch::Phase::Connecting);
            match self.run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx).await {
                Ok(()) if shutdown.is_cancelled() => {
                    tracing::info!("daemon WS closed for shutdown");
                    break;
                }
                Ok(()) => {
                    tracing::info!("daemon WS closed cleanly, reconnecting");
                    self.established.store(false, std::sync::atomic::Ordering::Relaxed);
                    backoff.reset();
                }
                Err(err) => {
                    // Only a clean close used to reset the schedule, so a link
                    // that lived for hours and then reset waited the 60 s cap
                    // on every drop, with spawns queued behind it.
                    if self.established.swap(false, std::sync::atomic::Ordering::Relaxed) {
                        backoff.reset();
                    }
                    let attempt = backoff.attempt();
                    tracing::warn!(%err, attempt, "daemon connection failed; retry in ~{:?}", backoff.peek());
                    crate::loopwatch::beat(crate::loopwatch::Phase::Backoff);
                    if !backoff.sleep(&shutdown).await {
                        break;
                    }
                }
            }
        }

        stop_adapters(&mut running).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn run_once(
        &self,
        shutdown: CancellationToken,
        running: &mut HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        event_rx: &mut mpsc::Receiver<(String, AdapterEvent)>,
    ) -> anyhow::Result<()> {
        let (mut sink, mut stream) = self.connect().await?.split();
        let mut hold = self.begin_connection();

        // Out-of-band frames the supervisor itself produces (currently the
        // `StageFilesResult` reply to a mid-chat attachment request),
        // fanned onto the same WS sink as adapter events.
        let (frame_up_tx, mut frame_up_rx) = mpsc::channel::<DaemonFrameUp>(64);
        crate::preview::set_uplink(Some(frame_up_tx.clone()));

        let mut scrub = scrub_until_reconcile(crate::transcript_scrub::last_config());

        let mut ping = tokio::time::interval(self.ping_interval);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick is due at once: the server learns what this daemon can do, and forgets
        // what the one before it could.
        let mut report_changes = crate::harness_update::changes();

        // Last time we heard *anything* from the server (text frame or the
        // auto-Pong to our Ping). Drives half-open detection on ping ticks.
        let mut last_rx = tokio::time::Instant::now();

        // Resume an interrupted transfer from its last acked chunk.
        let mut active: Option<PendingTransfer> = self.pending_transfer.lock().unwrap().take();
        if let Some(t) = active.as_mut() {
            t.rewind_to_ack();
        }

        let mut batch = std::mem::take(&mut *self.pending_batch.lock().unwrap());
        let mut unconfirmed = Unconfirmed::default();

        let outcome: anyhow::Result<()> = async {
            if active.is_some() {
                self.send_ahead(&mut sink, &mut batch, &mut unconfirmed).await?;
            }
            loop {
                crate::loopwatch::beat(crate::loopwatch::Phase::Serving);
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => {
                        let stopped = || adapters_stopped(running) && crate::guardwatch::settled();
                        self.flush_on_shutdown(&mut sink, batch.take(), event_rx, &scrub, stopped)
                            .await;
                        return Ok(());
                    }
                    msg = stream.next() => {
                        let Some(msg) = msg else { return Ok(()); };
                        let msg = msg?;
                        last_rx = tokio::time::Instant::now();
                        unconfirmed.on_frame(&msg);
                        if let Some(frame) = parse_frame(msg) {
                            if let DaemonFrameDown::ChunkAck { transfer_id, highest_contiguous_chunk } = &frame {
                                self.record_chunk_ack(&mut active, transfer_id, *highest_contiguous_chunk);
                            } else {
                                let frames = hold.admit(frame, tokio::time::Instant::now());
                                self.handle_frames(frames, running, event_tx, &frame_up_tx, &mut scrub, &shutdown).await;
                            }
                        }
                    }
                    Some(frame) = self.next_fetched() => {
                        // Not through `handle_frames`: it would be its own repeat there.
                        self.handle_frame(frame, running, event_tx, &frame_up_tx, &mut scrub, &shutdown).await;
                    }
                    () = wait_deadline(hold.deadline()) => {
                        self.handle_frames(hold.release(), running, event_tx, &frame_up_tx, &mut scrub, &shutdown).await;
                    }
                    // Ahead of the chunk branch, or a server round-trip times out
                    // behind a whole transfer.
                    Some(frame) = frame_up_rx.recv() => {
                        let payload = serde_json::to_string(&frame)?;
                        send_bounded(&mut sink, Message::Text(payload.into())).await?;
                    }
                    () = std::future::ready(()), if active.as_ref().is_some_and(PendingTransfer::has_unsent) => {
                        if let Some(t) = active.as_mut() {
                            let (frame, retransmit) = t.next_frame();
                            let payload = serde_json::to_string(&frame)?;
                            let subsystem =
                                if retransmit { Subsystem::Retransmit } else { Subsystem::Forward };
                            self.counters.add(subsystem, payload.len() as u64);
                            send_bounded(&mut sink, Message::Text(payload.into())).await?;
                        }
                    }
                    // The flush and the keepalive come before new events: under
                    // `biased`, a steady event stream would otherwise starve
                    // both, the server would hear nothing (not even a ping) and
                    // evict a live daemon. Each is ready only when due, so the
                    // event lane loses nothing.
                    // Flush the coalesced batch once its window elapses.
                    () = wait_deadline(batch.deadline), if active.is_none() => {
                        self.send_batch(&mut sink, &mut batch, &mut active, &mut unconfirmed)
                            .await?;
                    }
                    _ = ping.tick() => {
                        self.send_heartbeat(&mut sink, running, last_rx, unconfirmed.ping()).await?;
                    }
                    Ok(()) = report_changes.changed() => {
                        self.send_heartbeat(&mut sink, running, last_rx, unconfirmed.ping()).await?;
                    }
                    // Pause new events while a chunked transfer is in flight so a
                    // single WS carries one large transfer at a time.
                    Some((adapter_id, event)) = self.next_event(event_rx, hold.grace_end()), if active.is_none() => {
                        tracing::debug!(
                            %adapter_id,
                            kind = event_kind(&event),
                            local_id = event_local_id(&event),
                            "queued event",
                        );
                        if is_textless_thinking(&event) {
                            continue;
                        }
                        crate::signin_link::observe(&adapter_id, &event, event_tx);
                        // Redact secrets before the event reaches the wire / DB.
                        let event = scrub_event(event, &scrub);
                        match lane(&adapter_id, &event)? {
                            Lane::Batch => batch.push_event(adapter_id, event)?,
                            Lane::Immediate(payload) => {
                                self.counters.add(Subsystem::Forward, payload.len() as u64);
                                send_bounded(&mut sink, Message::Text(payload.into())).await?;
                            }
                            Lane::Drop => {}
                        }
                    }
                }
            }
        }
        .await;

        crate::loopwatch::beat(crate::loopwatch::Phase::Draining);
        self.serve_held(&mut hold, running, event_tx, &frame_up_tx, &mut scrub, &shutdown).await;
        crate::preview::set_uplink(None);
        batch.restore(unconfirmed);
        self.park_connection(active, batch);
        outcome
    }

    async fn next_fetched(&self) -> Option<DaemonFrameDown> {
        self.fetched_rx.lock().await.recv().await
    }

    /// `frame`, unless it names files this machine has to fetch first. Then it
    /// comes back through [`Self::next_fetched`], or its sender is told why not.
    fn unless_fetching(
        &self,
        frame: DaemonFrameDown,
        running: &HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
    ) -> Option<DaemonFrameDown> {
        use crate::adapters::uploads::fetch;
        let missing = fetch::missing(&frame);
        // What nobody here will take is refused at once, without its files.
        let taken = match &frame {
            DaemonFrameDown::Command { adapter_id, .. } => {
                running.contains_key(adapter_id)
                    && crate::adapter_probe::spawn_refusal(adapter_id).is_none()
            }
            _ => true,
        };
        if missing.is_empty() || !taken {
            return Some(frame);
        }
        let (client, machine_key) = (self.client.clone(), self.machine_key.clone());
        let (fetched_tx, event_tx, frame_up_tx) =
            (self.fetched_tx.clone(), event_tx.clone(), frame_up_tx.clone());
        tokio::spawn(async move {
            tracing::info!(files = missing.len(), "fetching attached files");
            match fetch::fetch(&client, &machine_key, &missing).await {
                Ok(()) => {
                    let _ = fetched_tx.send(frame);
                }
                Err(err) => {
                    let error = format!("{err:#}");
                    tracing::warn!(%error, "attached files not fetched");
                    not_fetched(frame, error, &event_tx, &frame_up_tx);
                }
            }
        });
        None
    }

    /// Each connection signals its adapters once, on its first `Reconcile`.
    fn begin_connection(&self) -> crate::framegate::Hold {
        crate::serverfeatures::reset();
        self.established.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::framegate::Hold::new(tokio::time::Instant::now())
    }

    /// The next adapter event. It stays queued until the connection's first
    /// `Reconcile`, or until `grace_end` with a server that sends none.
    async fn next_event(
        &self,
        event_rx: &mut mpsc::Receiver<(String, AdapterEvent)>,
        grace_end: tokio::time::Instant,
    ) -> Option<(String, AdapterEvent)> {
        if !self.established.load(std::sync::atomic::Ordering::Relaxed) {
            tokio::time::sleep_until(grace_end).await;
        }
        event_rx.recv().await
    }

    /// A connection that ends before its announcement or grace serves what it
    /// held, as it would have unheld; a shutting-down daemon launches nothing.
    async fn serve_held(
        &self,
        hold: &mut crate::framegate::Hold,
        running: &mut HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
        scrub: &mut CompiledPatterns,
        shutdown: &CancellationToken,
    ) {
        if !shutdown.is_cancelled() {
            self.handle_frames(hold.release(), running, event_tx, frame_up_tx, scrub, shutdown)
                .await;
        }
    }

    async fn connect(&self) -> anyhow::Result<WsStream> {
        let url = self.client.daemon_ws_url();
        tracing::info!(origin = crate::client::url_origin(&url), "connecting to daemon WS");
        let request = crate::client::daemon_ws_request(&url, &self.machine_key)?;
        match tokio::time::timeout(CONNECT_TIMEOUT, crate::client::connect_ws(request)).await {
            Ok(res) => res,
            Err(_) => anyhow::bail!(
                "daemon WS connect did not complete within {}s",
                CONNECT_TIMEOUT.as_secs()
            ),
        }
    }

    /// The connection is healthy: remember it for the reconnect schedule and
    /// signal the edge to every adapter (they re-announce their sessions).
    fn announce_connected(&self) {
        self.established.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.connected.send(());
        crate::machine_health::on_connected();
    }

    /// Drain the shutdown tail (buffered batch plus late adapter events) onto
    /// the wire, then close the socket.
    async fn flush_on_shutdown(
        &self,
        sink: &mut WsSink,
        batch: Vec<Vec<u8>>,
        event_rx: &mut mpsc::Receiver<(String, AdapterEvent)>,
        scrub: &CompiledPatterns,
        stopped: impl Fn() -> bool,
    ) {
        let frames = drain_for_shutdown(batch, event_rx, scrub, stopped).await;
        for msg in shutdown_messages(frames) {
            self.counters.add(Subsystem::Forward, msg.len() as u64);
            if let Err(err) = send_shutdown(sink, msg).await {
                tracing::warn!(%err, "shutdown tail did not reach the wire");
                break;
            }
        }
        if let Err(err) = send_shutdown(sink, Message::Close(None)).await {
            tracing::debug!(%err, "WS close frame not sent");
        }
    }

    fn record_chunk_ack(
        &self,
        active: &mut Option<PendingTransfer>,
        transfer_id: &str,
        highest_contiguous_chunk: Option<u32>,
    ) {
        if let Some(t) = active.as_mut()
            && t.id == transfer_id
        {
            let after = t.on_ack(highest_contiguous_chunk, &mut self.guard.lock().unwrap());
            match after {
                AfterAck::Sending => {}
                AfterAck::Done => *active = None,
                AfterAck::GaveUp => {
                    tracing::warn!(
                        transfer_id = %t.id,
                        attempts = MAX_ATTEMPTS,
                        sessions = ?t.session_ids(),
                        "give-up: the server keeps refusing the transfer; tombstoned and dropped",
                    );
                    *active = None;
                }
            }
        }
    }

    /// Send what is older than an interrupted transfer before that goes on: the
    /// server keeps the order in which things arrive.
    async fn send_ahead(
        &self,
        sink: &mut WsSink,
        batch: &mut EventBatch,
        unconfirmed: &mut Unconfirmed,
    ) -> anyhow::Result<()> {
        unconfirmed.sent(std::mem::take(&mut batch.content));
        for msg in shutdown_messages(batch.take()) {
            self.counters.add(Subsystem::Forward, msg.len() as u64);
            send_bounded(sink, msg).await?;
        }
        Ok(())
    }

    /// Send one coalesced batch: inline when it fits a frame, otherwise it
    /// becomes the active chunked transfer (unless tombstoned as poison).
    async fn send_batch(
        &self,
        sink: &mut WsSink,
        batch: &mut EventBatch,
        active: &mut Option<PendingTransfer>,
        unconfirmed: &mut Unconfirmed,
    ) -> anyhow::Result<()> {
        let frames = batch.take();
        let content = std::mem::take(&mut batch.content);
        if frames.is_empty() {
            return Ok(());
        }
        match prepare_serialized(coalesce(frames)) {
            Prepared::Chunked(t) => {
                if self.guard.lock().unwrap().is_tombstoned(&t.id) {
                    tracing::warn!(
                        transfer_id = %t.id,
                        sessions = ?t.session_ids(),
                        "give-up: skipping tombstoned poison transfer",
                    );
                } else {
                    *active = Some(t);
                }
            }
            Prepared::Frame(text) => {
                self.counters.add(Subsystem::Forward, text.len() as u64);
                unconfirmed.sent(content);
                send_bounded(sink, Message::Text(text.into())).await?;
            }
            Prepared::Binary(bytes) => {
                self.counters.add(Subsystem::Forward, bytes.len() as u64);
                unconfirmed.sent(content);
                send_bounded(sink, Message::Binary(bytes.into())).await?;
            }
            Prepared::Oversized(len) => {
                tracing::warn!(
                    bytes = len,
                    cap = MAX_PAYLOAD_BYTES,
                    "give-up: dropping payload over the size cap unsent",
                );
            }
        }
        Ok(())
    }

    /// Ping tick: detect a half-open connection (no server traffic, not even
    /// a Pong, within `LIVENESS_TIMEOUT`) and bail so the reconnect loop takes
    /// over; otherwise send the WS Ping plus the app-level heartbeat.
    async fn send_heartbeat(
        &self,
        sink: &mut WsSink,
        running: &HashMap<String, AdapterRunning>,
        last_rx: tokio::time::Instant,
        ping: Vec<u8>,
    ) -> anyhow::Result<()> {
        if last_rx.elapsed() > LIVENESS_TIMEOUT {
            anyhow::bail!(
                "no server traffic for {}s — WS half-open, reconnecting",
                last_rx.elapsed().as_secs()
            );
        }
        send_bounded(sink, Message::Ping(ping.into())).await?;
        // The WS Ping above keeps the socket warm, but the server only
        // advances `machines.last_seen_at` on an application frame; this
        // Heartbeat gives it a per-cadence signal to derive the machine
        // online/stale/offline tier from.
        let hb = DaemonFrameUp::Heartbeat {
            sent_at: chrono::Utc::now(),
            bandwidth: Some(self.counters.summary()),
            // Re-read per heartbeat: an operator who configures
            // the hook and restarts the daemon is picked up on
            // the next ping, with nothing to do server-side.
            update_hook: Some(crate::updatehook::configured()),
            // Sampled per heartbeat; `None` until the second
            // ping (CPU needs an interval) or off-Linux.
            resources: self.resources.lock().map_or(None, |mut s| s.sample()),
            claude_jobs: claude_jobs_root(running).map(|root| known_jobs(&root)),
            harness: Some(crate::harness_update::report()),
            mark_acks: Some(true),
            auth_recovery: Some(true),
            transcript_audit: Some(true),
            session_purge: Some(true),
            blob_fetch: Some(true),
            start_repeats: Some(true),
            bound_permission_requests: Some(true),
        };
        let payload = serde_json::to_string(&hb)?;
        self.counters.add(Subsystem::Heartbeat, payload.len() as u64);
        send_bounded(sink, Message::Text(payload.into())).await?;
        self.counters.persist();
        Ok(())
    }

    /// Keep what the dying connection still owed the wire for the next one.
    fn park_connection(&self, active: Option<PendingTransfer>, batch: EventBatch) {
        self.park_transfer(active);
        *self.pending_batch.lock().unwrap() = batch;
    }

    /// An unfinished transfer resumes next connection, unless it has burned
    /// `MAX_ATTEMPTS` without progress: then tombstone + drop it.
    fn park_transfer(&self, active: Option<PendingTransfer>) {
        if let Some(t) = active
            && !t.is_complete()
        {
            let progress = u64::from(t.resume_index());
            let mut guard = self.guard.lock().unwrap();
            let give_up = guard.note_failed_attempt(&t.id, progress);
            guard.flush();
            drop(guard);
            if give_up {
                tracing::warn!(
                    transfer_id = %t.id,
                    attempts = MAX_ATTEMPTS,
                    sessions = ?t.session_ids(),
                    "give-up: transfer never acked; tombstoned and dropped, pipeline advances",
                );
            } else {
                *self.pending_transfer.lock().unwrap() = Some(t);
            }
        }
    }

    async fn handle_frames(
        &self,
        frames: Vec<DaemonFrameDown>,
        running: &mut HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
        scrub: &mut CompiledPatterns,
        shutdown: &CancellationToken,
    ) {
        for frame in frames {
            // Before its files are fetched, or a second copy fetches them again.
            if let DaemonFrameDown::Command { adapter_id, command, .. } = &frame
                && let AdapterCommand::Spawn { command_id: Some(id), .. } = command.as_ref()
                && let Some(repeat) = crate::replyledger::start_repeated(*id)
            {
                answer_repeat(adapter_id.clone(), *id, repeat, event_tx, frame_up_tx);
                continue;
            }
            let reconciled = matches!(frame, DaemonFrameDown::Reconcile { .. });
            self.handle_frame(frame, running, event_tx, frame_up_tx, scrub, shutdown).await;
            // Announce the edge once the connection's first reconcile has built
            // (and subscribed) the adapters; `begin_connection` clears
            // `established`.
            if reconciled && !self.established.load(std::sync::atomic::Ordering::Relaxed) {
                self.announce_connected();
            }
        }
    }

    // Dispatch over every `DaemonFrameDown` variant (reconcile / spawn / command /
    // …); complexity is the breadth of the match arms, not nesting. Per-arm helpers
    // would be churn and obscure the frame-handling overview.
    #[allow(clippy::cognitive_complexity, clippy::too_many_lines)]
    async fn handle_frame(
        &self,
        frame: DaemonFrameDown,
        running: &mut HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        frame_up_tx: &mpsc::Sender<DaemonFrameUp>,
        scrub: &mut CompiledPatterns,
        shutdown: &CancellationToken,
    ) {
        if let Some(refusal) = crate::framegate::refusal(&frame, crate::serverfeatures::current()) {
            send_refusal(refusal, event_tx, frame_up_tx);
            return;
        }
        let Some(frame) = self.unless_fetching(frame, running, event_tx, frame_up_tx) else {
            return;
        };
        match frame {
            DaemonFrameDown::Features { off } => crate::serverfeatures::announce(&off),
            DaemonFrameDown::Lent { app, loan } => crate::lent_tool::announce(&app, loan),
            DaemonFrameDown::Reconcile { adapters, secret_scrub } => {
                crate::transcript_scrub::configure(&secret_scrub);
                *scrub = compile_scrub(&secret_scrub);
                self.reconcile(adapters, running, event_tx, shutdown);
            }
            DaemonFrameDown::Command { adapter_id, command, trace } => {
                let span =
                    crate::adapter_runtime::command_span(&adapter_id, &command, trace.as_ref());
                let _entered = span.enter();
                crate::user_redact::note_command(command.as_ref());
                crate::first_prompt::note_command(command.as_ref());
                if let cctui_proto::adapter::AdapterCommand::WatchPty { local_id, watch } =
                    command.as_ref()
                    && let Some(pty_watch_tx) =
                        running.get(&adapter_id).and_then(|r| r.pty_watch_tx.as_ref())
                {
                    if *watch {
                        crate::signin_link::replay(&adapter_id, local_id, event_tx);
                    }
                    match pty_watch_tx.try_send((local_id.clone(), *watch)) {
                        Ok(()) => tracing::info!(
                            %adapter_id, %local_id, watch, "pty watch routed off the command path"
                        ),
                        Err(err) => tracing::warn!(
                            %adapter_id, %local_id, watch, %err, "pty watch dropped"
                        ),
                    }
                    return;
                }
                if let cctui_proto::adapter::AdapterCommand::WatchText { local_id, watch } =
                    command.as_ref()
                {
                    crate::text_deltas::set(local_id, *watch);
                    tracing::info!(%adapter_id, %local_id, watch, "text watch toggled");
                    return;
                }
                if crate::guardwatch::handle_command(&adapter_id, command.as_ref(), event_tx) {
                    return;
                }
                if let AdapterCommand::Interrupt { local_id, .. } = command.as_ref() {
                    crate::childwatch::global().note_stopped(local_id);
                }
                if let cctui_proto::adapter::AdapterCommand::Interrupt { local_id, command_id } =
                    command.as_ref()
                    && let Some(interrupts) =
                        running.get(&adapter_id).and_then(|r| r.interrupts.as_ref())
                {
                    interrupts.push(local_id, *command_id);
                    tracing::info!(%adapter_id, %local_id, "interrupt routed off the command path");
                    return;
                }
                if let AdapterCommand::SendMessage { local_id, message_id: Some(id), .. } =
                    command.as_ref()
                    && !crate::callrepeat::first_sight(*id)
                {
                    tracing::info!(%adapter_id, %local_id, %id, "message was here before; dropped");
                    return;
                }
                if let AdapterCommand::Reply { command_id: Some(id), .. } = command.as_ref()
                    && let Some(repeat) = crate::replyledger::repeated(*id)
                {
                    answer_repeat(adapter_id, *id, repeat, event_tx, frame_up_tx);
                    return;
                }
                if let AdapterCommand::Reply {
                    local_id,
                    command_id: Some(id),
                    prompt_id: Some(prompt),
                    ..
                } = command.as_ref()
                    && !crate::promptids::may_be_open(local_id, prompt)
                {
                    tracing::info!(%adapter_id, %local_id, "answer to a question that is not open; refused");
                    let why = cctui_proto::adapter::ANSWERED_ALREADY.to_owned();
                    reject_command(adapter_id, *id, why, event_tx, frame_up_tx);
                    return;
                }
                if let AdapterCommand::Reply { local_id, text, command_id, .. } = command.as_ref()
                    && cctui_proto::injected::is_spoken_prompt(text)
                {
                    tracing::info!(
                        %adapter_id, %local_id, ?command_id, hop = "daemon received",
                        "voice delivery hop"
                    );
                }
                // `try_send`, never `send().await`: this runs inside the
                // transport `select!`, alongside the keepalive ping and the
                // socket read. Awaiting a full adapter channel here stalls
                // both, and the server evicts the daemon as dead.
                let refusal = matches!(command.as_ref(), AdapterCommand::Spawn { .. })
                    .then(|| crate::adapter_probe::spawn_refusal(&adapter_id))
                    .flatten();
                let command_id = command.command_id();
                let error = refusal.map_or_else(
                    || {
                        #[allow(clippy::option_if_let_else)] // `command` moves into one arm only
                        let outcome = match running.get(&adapter_id) {
                            None => Err(("is not running on this machine", command_id)),
                            Some(running) => {
                                crate::adapter_runtime::park_span(command_id, &span);
                                let routed = running.route_command(*command);
                                if routed.is_err() {
                                    drop(crate::adapter_runtime::take_span(command_id));
                                }
                                routed
                            }
                        };
                        outcome.err().and_then(|(reason, command_id)| {
                            tracing::warn!(%adapter_id, reason, "rejecting command");
                            command_id.map(|id| (id, format!("adapter {adapter_id} {reason}")))
                        })
                    },
                    |refusal| {
                        tracing::warn!(%adapter_id, %refusal, "refusing spawn");
                        command_id.map(|id| (id, refusal))
                    },
                );
                if let Some((command_id, error)) = error {
                    reject_command(adapter_id, command_id, error, event_tx, frame_up_tx);
                }
            }
            DaemonFrameDown::ResumeMarks { session_marks, archived } => {
                crate::configsweep::note_server_sessions(session_marks.iter().map(|(id, _)| id));
                // Fan the marks to every running adapter; each clamps the
                // sessions it owns and ignores ids it doesn't know. Best-effort
                // (`try_send`): the next connect resends them, and blocking the
                // transport loop on a busy adapter is never acceptable.
                for (adapter_id, running) in running.iter() {
                    if running
                        .commands_tx
                        .try_send(AdapterCommand::ResumeMarks { marks: session_marks.clone() })
                        .is_err()
                    {
                        tracing::warn!(%adapter_id, "adapter busy; resume marks dropped until next connect");
                    }
                }
                self.purge_archived_jobs(running, &archived);
            }
            DaemonFrameDown::TranscriptAck { adapter_id, session_marks } => {
                // An ack never takes the last free slots of the command
                // channel: a busy adapter would otherwise fill them with acks
                // and turn the next spawn away.
                if let Some(running) = running.get(&adapter_id)
                    && (running.commands_tx.capacity()
                        <= running.commands_tx.max_capacity() / ACK_HEADROOM_DIVISOR
                        || running
                            .commands_tx
                            .try_send(AdapterCommand::AckMarks { marks: session_marks })
                            .is_err())
                {
                    // A dropped ack only costs one more re-sent window.
                    tracing::debug!(%adapter_id, "adapter busy; transcript ack dropped");
                }
            }
            DaemonFrameDown::ArchivedJobs { session_ids } => {
                self.purge_archived_jobs(running, &session_ids);
            }
            DaemonFrameDown::StageFiles { request_id, adapter_id, local_id, uploads } => {
                let up = stage_files_result(request_id, &adapter_id, &local_id, &uploads);
                send_reply(frame_up_tx, up);
            }
            DaemonFrameDown::ListDirs { request_id, path } => {
                spawn_folder_reply(frame_up_tx.clone(), async move {
                    let listed = folder_read(move || crate::listdirs::list_dirs(&path)).await;
                    let (dirs, error) = value_or_error(listed);
                    DaemonFrameUp::ListDirsResult {
                        request_id,
                        ok: error.is_none(),
                        dirs: dirs.unwrap_or_default(),
                        error,
                    }
                });
            }
            DaemonFrameDown::GitInfo { request_id, path, include_dirty } => {
                spawn_folder_reply(frame_up_tx.clone(), async move {
                    let roots = crate::git::default_roots();
                    let resolved = crate::git::resolve_git_info(&path, &roots, include_dirty).await;
                    let (info, error) = value_or_error(resolved);
                    DaemonFrameUp::GitInfoResult { request_id, ok: error.is_none(), info, error }
                });
            }
            DaemonFrameDown::ReadFile { request_id, path, max_bytes, cwd } => {
                self.spawn_read_file(request_id, path, max_bytes, cwd, frame_up_tx.clone());
            }
            DaemonFrameDown::TranscriptAudit { request_id, dry_run } => {
                crate::transcript_scrub::serve_audit(request_id, dry_run, frame_up_tx.clone());
            }
            DaemonFrameDown::RunUpdateHook { run_id, version, release_url, serves } => {
                self.spawn_update_hook(run_id, version, release_url, serves);
            }
            DaemonFrameDown::HarnessUpdatePolicy { policy } => {
                crate::harness_update::set_policy(policy);
            }
            DaemonFrameDown::ChildOwner { child, parent } => {
                crate::agenttool::set_owner(&child, parent.as_deref());
            }
            DaemonFrameDown::DrainRestart { harness } => {
                if harness == cctui_proto::harness::HARNESS_CLAUDE_CODE {
                    crate::adapters::claude_code::version_gate::request_drain_restart();
                } else {
                    tracing::warn!(%harness, "drain restart is only implemented for claude-code");
                }
            }
            frame if crate::preview::is_preview_frame(&frame) => {
                crate::preview::handle_down(frame, frame_up_tx).await;
            }
            _ => {}
        }
    }

    /// Run the deployment's update hook off the frame loop.
    ///
    /// Deliberately not a correlated request: the hook restarts the server that
    /// sent the frame, so there is no reply to send back — progress goes over
    /// HTTP instead, to whichever server process is alive by then.
    fn spawn_update_hook(
        &self,
        run_id: uuid::Uuid,
        version: String,
        release_url: String,
        serves: Option<String>,
    ) {
        crate::updatehook::spawn(
            self.client.http(),
            self.client.base_url().to_owned(),
            self.machine_key.clone(),
            run_id,
            crate::updatehook::Release { version, url: release_url, serves },
        );
    }

    /// A file read may PUT up to 32 MiB to the blob store, so it runs off the
    /// frame loop.
    fn spawn_read_file(
        &self,
        request_id: uuid::Uuid,
        path: String,
        max_bytes: u64,
        cwd: Option<String>,
        frame_up_tx: mpsc::Sender<DaemonFrameUp>,
    ) {
        let client = self.client.clone();
        let machine_key = self.machine_key.clone();
        tokio::spawn(async move {
            let up = crate::readfile::handle(
                &client,
                &machine_key,
                request_id,
                &path,
                max_bytes,
                cwd.as_deref(),
            )
            .await;
            if frame_up_tx.send(up).await.is_err() {
                tracing::warn!("frame_up channel closed; dropping ReadFileResult");
            }
        });
    }

    fn binary_specs(
        &self,
        want: &HashMap<String, DaemonAdapterConfig>,
    ) -> std::collections::BTreeMap<String, crate::adapter_runtime::BinarySpec> {
        want.iter()
            .filter(|(_, cfg)| cfg.enabled)
            .filter_map(|(id, cfg)| {
                let factory = self.factories.iter().find(|f| f.id() == id)?;
                Some((id.clone(), factory.binary(&cfg.config)?))
            })
            .collect()
    }

    #[allow(clippy::cognitive_complexity)]
    fn reconcile(
        &self,
        adapters: Vec<DaemonAdapterConfig>,
        running: &mut HashMap<String, AdapterRunning>,
        event_tx: &mpsc::Sender<(String, AdapterEvent)>,
        shutdown: &CancellationToken,
    ) {
        let mut want: HashMap<String, DaemonAdapterConfig> =
            adapters.into_iter().map(|a| (a.adapter_id.to_string(), a)).collect();
        crate::adapter_probe::watch(self.binary_specs(&want));

        // Allow-list roots for agent-posted image markers, resolved
        // once per reconcile and shared by every adapter's event pump below.
        let image_roots = crate::imagepost::default_allowed_roots();

        // Stop adapters no longer in the manifest or disabled.
        let to_stop: Vec<String> = running
            .keys()
            .filter(|id| want.get(*id).is_none_or(|cfg| !cfg.enabled))
            .cloned()
            .collect();
        for id in to_stop {
            if let Some(r) = running.remove(&id) {
                r.shutdown.cancel();
                tracing::info!(adapter_id = %id, "stopped adapter");
            }
        }

        // Start adapters that should be running but aren't, and rebuild
        // adapters whose config changed since they were last (re)built —
        // without this a live mode switch (bg→sdk) is silently ignored until
        // the adapter is stopped or the daemon restarts.
        for (id, cfg) in want.drain() {
            if !cfg.enabled {
                continue;
            }
            if let Some(existing) = running.get(&id) {
                if existing.config == cfg.config {
                    // Unchanged — leave it running, don't churn it.
                    continue;
                }
                // Config changed: tear the old instance down and rebuild it
                // with the new config below. Cancel its token so the old
                // adapter task + event pump exit cleanly before the new
                // instance is spawned.
                if let Some(old) = running.remove(&id) {
                    old.shutdown.cancel();
                    // The old command sink is dropped here. Any command frame
                    // still queued in it (server → daemon → old adapter) but
                    // not yet consumed by the now-cancelled adapter is lost;
                    // surface that the way the unknown-adapter path does so a
                    // dropped command isn't silent.
                    let queued = old.commands_tx.max_capacity() - old.commands_tx.capacity();
                    if queued > 0 {
                        tracing::warn!(
                            adapter_id = %id,
                            queued,
                            "dropping in-flight commands for rebuilt adapter",
                        );
                    }
                    tracing::info!(adapter_id = %id, "config changed; rebuilding adapter");
                }
            }
            let Some(factory) = self.factories.iter().find(|f| f.id() == id) else {
                tracing::warn!(adapter_id = %id, "no factory compiled in for adapter");
                continue;
            };
            let token = shutdown.child_token();
            // Hand the adapter an authenticated server client + machine key so
            // its launch chokepoint can pull per-session gateway env.
            let (ctx, channels) = build_ctx(
                cfg.config.clone(),
                token.clone(),
                Some(self.client.clone()),
                Some(self.machine_key.clone()),
                &self.connected,
                factory.pty_watch(&cfg.config),
                factory.interrupts(&cfg.config),
            );
            let adapter = factory.build(cfg.config.clone());
            let adapter_id_for_pump = id.clone();
            let event_tx = event_tx.clone();
            let mut events_rx = channels.events_rx;
            // Pump per-adapter events into the shared event_tx with the adapter
            // id attached. Assistant messages pass through the image-marker
            // rewrite here — per-adapter task, so an upload can't stall
            // the WS loop; a non-marker message returns unchanged.
            let img_client = self.client.clone();
            let img_key = self.machine_key.clone();
            let img_roots = image_roots.clone();
            let pump = tokio::spawn(async move {
                while let Some(evt) = events_rx.recv().await {
                    let evt =
                        crate::imagepost::process_event(&img_client, &img_key, evt, &img_roots)
                            .await;
                    if event_tx.send((adapter_id_for_pump.clone(), evt)).await.is_err() {
                        break;
                    }
                }
            });
            let id_for_task = id.clone();
            let driver = tokio::spawn(async move {
                if let Err(err) = adapter.start(ctx).await {
                    tracing::error!(adapter_id = %id_for_task, %err, "adapter exited with error");
                }
            });
            let (maintenance, feeder) = crate::maintenance::MaintenanceLane::spawn(
                channels.commands_tx.clone(),
                token.clone(),
            );
            crate::toolblock_followup::register_adapter(&id, channels.commands_tx.clone());
            running.insert(
                id.clone(),
                AdapterRunning {
                    shutdown: token,
                    // Remember the config this instance was built from so the
                    // next reconcile can detect a change.
                    config: cfg.config,
                    commands_tx: channels.commands_tx,
                    maintenance: Some(maintenance),
                    pty_watch_tx: channels.pty_watch_tx,
                    interrupts: channels.interrupts,
                    tasks: vec![pump, driver, feeder],
                },
            );
            tracing::info!(adapter_id = %id, "started adapter");
        }
    }
}

/// A large serialized up-frame being sent as ordered chunks, with
/// enough state to resume after a disconnect: the content-hash id, the highest
/// chunk the server has acked, and the next chunk to hand this connection.
struct PendingTransfer {
    id: String,
    payload: Vec<u8>,
    total: u32,
    highest_acked: Option<u32>,
    cursor: u32,
    /// Codec the chunk bytes are compressed with, so the server decompresses the
    /// reassembled payload before parsing it. `None` = raw JSON.
    codec: Option<String>,
    /// Highest chunk index ever emitted, so a re-sent chunk after a resume is
    /// billed as a retransmit rather than forward.
    sent_high_water: Option<u32>,
    /// Chunks of this connection without an ack; the server acks each one, in order.
    in_flight: u32,
    /// How many of them were sent before the last restart: their `None` is old news.
    stale: u32,
    /// Going on from an ack of an earlier connection, which the server may have forgotten.
    resumed: bool,
    /// The server refused the transfer, or lost chunks it had acked on this connection.
    refused: bool,
}

/// What a chunk ack leaves of a transfer.
#[derive(Debug, PartialEq, Eq)]
enum AfterAck {
    Sending,
    Done,
    GaveUp,
}

impl PendingTransfer {
    /// Build a transfer for `payload` (already codec-compressed when `codec` is
    /// set), or `None` when it fits the single-message fast path.
    fn new(payload: Vec<u8>, codec: Option<String>) -> Option<Self> {
        if payload.len() <= cctui_proto::chunk::CHUNK_THRESHOLD {
            return None;
        }
        let id = cctui_proto::chunk::transfer_id(&payload);
        let total = cctui_proto::chunk::chunk_count(payload.len());
        Some(Self {
            id,
            payload,
            total,
            highest_acked: None,
            cursor: 0,
            codec,
            sent_high_water: None,
            in_flight: 0,
            stale: 0,
            resumed: false,
            refused: false,
        })
    }

    fn resume_index(&self) -> u32 {
        self.highest_acked.map_or(0, |h| h.saturating_add(1))
    }

    fn rewind_to_ack(&mut self) {
        self.cursor = self.resume_index();
        self.in_flight = 0;
        self.stale = 0;
        self.resumed = self.highest_acked.is_some();
    }

    const fn has_unsent(&self) -> bool {
        self.cursor < self.total
    }

    /// The next chunk frame, paired with whether it re-sends an already-emitted
    /// index (a retransmit) versus advancing new ground (forward) —.
    fn next_frame(&mut self) -> (DaemonFrameUp, bool) {
        let idx = self.cursor;
        let retransmit = self.sent_high_water.is_some_and(|hw| idx <= hw);
        let frame = cctui_proto::chunk::chunk_frame(
            &self.id,
            &self.payload,
            idx,
            self.total,
            self.codec.as_deref(),
        );
        self.cursor = self.cursor.saturating_add(1);
        self.in_flight = self.in_flight.saturating_add(1);
        if self.sent_high_water.is_none_or(|hw| idx > hw) {
            self.sent_high_water = Some(idx);
        }
        (frame, retransmit)
    }

    /// `None` says that the server has no first chunk: a new connection starts with an empty
    /// reassembler, and a refused chunk empties it. Then all of it is sent again, once.
    fn record_ack(&mut self, highest_contiguous: Option<u32>) {
        self.in_flight = self.in_flight.saturating_sub(1);
        let stale = self.stale > 0;
        self.stale = self.stale.saturating_sub(1);
        if let Some(h) = highest_contiguous {
            self.resumed = false;
            if self.highest_acked.is_none_or(|cur| h > cur) {
                self.highest_acked = Some(h);
            }
            // After a restart the server may hold more than was sent again.
            self.cursor = self.cursor.max(self.resume_index());
        } else if !stale {
            self.highest_acked = None;
            self.cursor = 0;
            self.stale = self.in_flight;
            self.refused = !std::mem::take(&mut self.resumed);
        }
    }

    /// Takes in one ack. A refusal counts as a failed attempt, or a server that refuses the
    /// transfer each time would be sent the same chunks for ever.
    fn on_ack(&mut self, highest_contiguous: Option<u32>, guard: &mut SendGuard) -> AfterAck {
        let progress = u64::from(self.resume_index());
        self.record_ack(highest_contiguous);
        if self.is_complete() {
            guard.complete(&self.id);
            guard.flush();
            return AfterAck::Done;
        }
        if !std::mem::take(&mut self.refused) {
            return AfterAck::Sending;
        }
        let gave_up = guard.note_failed_attempt(&self.id, progress);
        guard.flush();
        if gave_up { AfterAck::GaveUp } else { AfterAck::Sending }
    }

    fn is_complete(&self) -> bool {
        self.highest_acked == self.total.checked_sub(1)
    }

    /// Best-effort list of the session ids carried by this transfer, for the
    /// give-up diagnostic when it is tombstoned.
    fn session_ids(&self) -> Vec<String> {
        let raw = self.codec.as_deref().map_or_else(
            || Some(self.payload.clone()),
            |codec| cctui_proto::compress::decompress_codec(codec, &self.payload).ok(),
        );
        raw.and_then(|r| serde_json::from_slice::<DaemonFrameUp>(&r).ok())
            .map(|frame| frame_session_ids(&frame))
            .unwrap_or_default()
    }
}

/// Collect the distinct session local ids referenced by a wire frame, unwrapping
/// a `Batch` into its members.
fn frame_session_ids(frame: &DaemonFrameUp) -> Vec<String> {
    match frame {
        DaemonFrameUp::Event { event, .. } => {
            let id = event_local_id(event);
            if id.is_empty() { vec![] } else { vec![id.to_owned()] }
        }
        DaemonFrameUp::Batch { frames } => {
            let mut ids: Vec<String> = frames.iter().flat_map(frame_session_ids).collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        }
        _ => vec![],
    }
}

struct AdapterRunning {
    shutdown: CancellationToken,
    /// The adapter config this instance was built from. A reconcile compares
    /// the new manifest's config against this to decide rebuild-vs-leave-alone.
    config: serde_json::Value,
    /// Command sink the supervisor routes server `Command` frames into.
    commands_tx: mpsc::Sender<cctui_proto::adapter::AdapterCommand>,
    /// Low-priority lane for `Remove`s (server archives and the archived-job
    /// purge): they reach `commands_tx` one at a time, only when it is empty,
    /// so a backlog can never leave a spawn "command queue is full". `None`
    /// sends them straight into `commands_tx`.
    maintenance: Option<crate::maintenance::MaintenanceLane>,
    /// Out-of-band sink for `WatchPty`, so a live view can't be rejected with
    /// "command queue is full" or wait behind a 30s socket round-trip. `None`
    /// for adapters without a live view.
    pty_watch_tx: Option<mpsc::Sender<crate::adapter_runtime::PtyWatch>>,
    /// Out-of-band sink for `Interrupt`: never full, never behind a command.
    /// `None` for adapters that do not drain it.
    interrupts: Option<crate::adapter_runtime::InterruptQueue>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl AdapterRunning {
    /// Hand a server command to the adapter without waiting: a `Remove` to the
    /// maintenance lane, anything else (a spawn first of all) straight into the
    /// command channel, which removals therefore never fill. A refusal comes
    /// back as its reason and the refused command's id.
    fn route_command(
        &self,
        command: AdapterCommand,
    ) -> Result<(), (&'static str, Option<uuid::Uuid>)> {
        let refused = |err: mpsc::error::TrySendError<AdapterCommand>, full| match err {
            mpsc::error::TrySendError::Full(command) => (full, command.command_id()),
            mpsc::error::TrySendError::Closed(command) => {
                ("is shutting down", command.command_id())
            }
        };
        if let Some(lane) = self.maintenance.as_ref()
            && crate::maintenance::is_maintenance(&command)
        {
            return lane
                .try_push(command)
                .map_err(|err| refused(*err, "maintenance queue is full"));
        }
        if let (Some(lane), Some(local_id)) =
            (self.maintenance.as_ref(), crate::maintenance::woken(&command))
        {
            lane.keep(local_id);
        }
        self.commands_tx.try_send(command).map_err(|err| refused(err, "command queue is full"))
    }

    /// Cancel and wait for the tasks to observe it: a replacement must not
    /// overlap its predecessor, two codex `LogTail`s sharing one
    /// `codex-offsets.json` corrupt the offsets.
    async fn stop(mut self) {
        self.shutdown.cancel();
        let tasks = std::mem::take(&mut self.tasks);
        if tokio::time::timeout(ADAPTER_STOP_TIMEOUT, futures_util::future::join_all(tasks))
            .await
            .is_err()
        {
            tracing::warn!("adapter did not stop within {ADAPTER_STOP_TIMEOUT:?}");
        }
    }
}

impl Supervisor {
    /// Queue a `Remove` for every archived session whose claude job is still
    /// on disk and was not already attempted within [`PURGE_RETRY`].
    fn purge_archived_jobs(&self, running: &HashMap<String, AdapterRunning>, archived: &[String]) {
        let Some(claude) = running.get(CLAUDE_ADAPTER_ID) else { return };
        let Some(jobs_root) = claude_jobs_root(running) else { return };
        let leaked = purge_due(
            &mut self.purge_attempts.lock().unwrap(),
            leaked_jobs(&jobs_root, archived),
            tokio::time::Instant::now(),
        );
        if leaked.is_empty() {
            return;
        }
        let mut purge = self.purge.lock().unwrap();
        // One purge at a time: the fresh list supersedes whatever the
        // previous one was still working through.
        if let Some(previous) = purge.take() {
            previous.abort();
        }
        tracing::info!(count = leaked.len(), "removing claude jobs of archived sessions");
        let sink = claude
            .maintenance
            .clone()
            .map_or_else(|| PurgeSink::Direct(claude.commands_tx.clone()), PurgeSink::Lane);
        let task =
            tokio::spawn(purge_leaked_jobs(sink, claude.shutdown.clone(), jobs_root, leaked));
        *purge = Some(task.abort_handle());
    }
}

/// The claude adapter's jobs root, when the adapter is running.
fn claude_jobs_root(running: &HashMap<String, AdapterRunning>) -> Option<std::path::PathBuf> {
    let claude = running.get(CLAUDE_ADAPTER_ID)?;
    Some(claude.config.get("jobs_root").and_then(serde_json::Value::as_str).map_or_else(
        crate::adapters::claude_code::state::default_jobs_root,
        std::path::PathBuf::from,
    ))
}

/// Shorts of the job directories under `jobs_root`, sorted.
fn jobs_on_disk(jobs_root: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(jobs_root) else { return Vec::new() };
    let mut shorts: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| crate::configsweep::short_of(&e.file_name().to_string_lossy()))
        .collect();
    shorts.sort();
    shorts
}

/// Shorts with a job directory or a living `claude`, sorted: the CLI keeps no
/// directory for most of its background sessions.
fn known_jobs(jobs_root: &std::path::Path) -> Vec<String> {
    let mut shorts = jobs_on_disk(jobs_root);
    shorts.extend(running_jobs(jobs_root));
    shorts.sort();
    shorts.dedup();
    shorts
}

/// The CLI's session registry lies beside its jobs.
fn running_jobs(jobs_root: &std::path::Path) -> Vec<String> {
    let Some(claude_dir) = jobs_root.parent() else { return Vec::new() };
    crate::adapters::claude_code::session_registry::live_jobs(&claude_dir.join("sessions"))
        .into_iter()
        .filter(|job| crate::configsweep::short_of(job).as_deref() == Some(job))
        .collect()
}

/// Whether every adapter task has returned: the drivers ran their teardown
/// flush and the pumps forwarded every event the adapters emitted.
fn adapters_stopped(running: &HashMap<String, AdapterRunning>) -> bool {
    running.values().all(|r| r.tasks.iter().all(tokio::task::JoinHandle::is_finished))
}

async fn stop_adapters(running: &mut HashMap<String, AdapterRunning>) {
    let ids: Vec<String> = running.keys().cloned().collect();
    for id in ids {
        if let Some(r) = running.remove(&id) {
            r.stop().await;
            tracing::info!(adapter_id = %id, "stopped adapter for daemon shutdown");
        }
    }
}

impl Drop for AdapterRunning {
    /// A `CancellationToken` is not cancelled by being dropped, and the token is
    /// a child of the global shutdown token, so without this every dropped
    /// instance (notably the whole map, on a WS reconnect) would keep polling.
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Stage mid-chat attachments and build the `StageFilesResult` reply.
/// Filesystem-only and reuses the spawn-time staging dir, so it doesn't need the
/// running adapter beyond confirming the adapter is supported.
fn value_or_error<T>(result: anyhow::Result<T>) -> (Option<T>, Option<String>) {
    match result {
        Ok(value) => (Some(value), None),
        Err(err) => (None, Some(err.to_string())),
    }
}

fn stage_files_result(
    request_id: uuid::Uuid,
    adapter_id: &str,
    local_id: &str,
    uploads: &[cctui_proto::adapter::BootstrapFile],
) -> DaemonFrameUp {
    let supported = cctui_proto::adapter::harness_for_adapter(adapter_id)
        .is_some_and(|h| h.capabilities.mid_chat_files);
    let result = if supported {
        crate::adapters::claude_code::stage_mid_chat_files(local_id, uploads)
    } else {
        Err(anyhow::anyhow!("adapter {adapter_id} does not support mid-chat file staging"))
    };
    match result {
        Ok(paths) => {
            tracing::info!(%local_id, count = paths.len(), "staged mid-chat files");
            DaemonFrameUp::StageFilesResult { request_id, ok: true, paths, error: None }
        }
        Err(err) => {
            tracing::warn!(%local_id, %err, "mid-chat file staging failed");
            DaemonFrameUp::StageFilesResult {
                request_id,
                ok: false,
                paths: Vec::new(),
                error: Some(err.to_string()),
            }
        }
    }
}

/// Compile the effective scrub set from a synced [`SecretScrubConfig`]. The
/// correlation-suffix key is the daemon's `CCTUI_VAULT_KEY` if set (empty
/// otherwise, dropping the suffix — the daemon needn't hold the server key).
fn compile_scrub(cfg: &SecretScrubConfig) -> CompiledPatterns {
    let user: Vec<(String, String)> =
        cfg.patterns.iter().map(|p| (p.name.clone(), p.regex.clone())).collect();
    crate::adapters::traffic_rings::set_ring_scrub(&user);
    redact::compile(cfg.enabled, &user, &cctui_crypto::vault_key()).honouring_unredacted()
}

/// The scrub set until the connection's `Reconcile`: the last known settings,
/// else the defaults.
fn scrub_until_reconcile(last: Option<SecretScrubConfig>) -> CompiledPatterns {
    let defaults = || SecretScrubConfig { enabled: true, ..SecretScrubConfig::default() };
    compile_scrub(&last.unwrap_or_else(defaults))
}

/// Redact secrets out of an event by round-tripping it through JSON and running
/// [`redact::redact_json`] over every string leaf. User `<redacted>` spans are
/// masked first and always; the detector pass is skipped when scrubbing is
/// disabled. On the (structurally impossible) round-trip failure the event is
/// passed through unchanged rather than dropped.
pub(crate) fn scrub_event(event: AdapterEvent, scrub: &CompiledPatterns) -> AdapterEvent {
    let event = crate::first_prompt::mark(crate::user_redact::mask_event(event));
    let event = match event {
        AdapterEvent::TextDelta { local_id, item_id, delta } => {
            let delta = scrub_delta(&local_id, &item_id, &delta, scrub);
            return AdapterEvent::TextDelta { local_id, item_id, delta };
        }
        AdapterEvent::TurnEnd { ref local_id, .. }
        | AdapterEvent::SessionEnded { ref local_id, .. } => {
            held_deltas().forget(local_id);
            event
        }
        other => other,
    };
    if scrub.is_empty() {
        return event;
    }
    let event = match event {
        AdapterEvent::PtyChunk { local_id, data } => {
            return AdapterEvent::PtyChunk { local_id, data: scrub_pty_chunk(data, scrub) };
        }
        other => other,
    };
    let Ok(mut value) = serde_json::to_value(&event) else { return event };
    if redact::redact_json(&mut value, scrub) == 0 {
        return event;
    }
    serde_json::from_value(value).unwrap_or(event)
}

/// Raw tail of each item's delta stream: detectors only match a whole secret,
/// and the model streams one over several deltas.
static HELD_DELTAS: std::sync::OnceLock<std::sync::Mutex<crate::user_redact::Held>> =
    std::sync::OnceLock::new();

fn held_deltas() -> std::sync::MutexGuard<'static, crate::user_redact::Held> {
    HELD_DELTAS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn scrub_delta(local_id: &str, item_id: &str, delta: &str, scrub: &CompiledPatterns) -> String {
    let carry = held_deltas().take(local_id, item_id);
    let (emit, hold) = redact::split_streamed_secrets(&(carry + delta), scrub);
    if !hold.is_empty() {
        held_deltas().put(local_id, item_id, hold);
    }
    emit
}

/// PTY bytes ride as base64, which the high-entropy detector would mask whole:
/// scrub the decoded text instead, best-effort. Bytes that are no text, like a
/// letter cut by the frame, pass as they are.
fn scrub_pty_chunk(data: String, scrub: &CompiledPatterns) -> String {
    use base64::Engine as _;
    let engine = base64::engine::general_purpose::STANDARD;
    let Ok(bytes) = engine.decode(&data) else { return data };
    let mut out = Vec::with_capacity(bytes.len());
    let mut hits = 0;
    for chunk in bytes.utf8_chunks() {
        let mut value = serde_json::Value::from(chunk.valid());
        hits += redact::redact_json(&mut value, scrub);
        out.extend_from_slice(value.as_str().unwrap_or_default().as_bytes());
        out.extend_from_slice(chunk.invalid());
    }
    if hits == 0 { data } else { engine.encode(out) }
}

fn harness_models_supported() -> bool {
    crate::servercaps::server_supports(cctui_proto::capability::HARNESS_MODELS)
}

/// One event as its wire frame, or `None` when this server must not see it.
///
/// A server that does not advertise `harness_models` would fail the whole
/// batch on the kind, so codex's catalog goes out under the `codex_models`
/// name it knew and any other harness's catalog is held back entirely.
fn encode_event(
    adapter_id: String,
    event: AdapterEvent,
    harness_models: bool,
) -> serde_json::Result<Option<Vec<u8>>> {
    let (harness, catalog) = match event {
        AdapterEvent::HarnessModels { adapter_id: harness, catalog } if !harness_models => {
            (harness, catalog)
        }
        event => return serde_json::to_vec(&DaemonFrameUp::Event { adapter_id, event }).map(Some),
    };
    if harness != "codex" {
        tracing::debug!(%harness, "model catalog held back: the server predates harness_models");
        return Ok(None);
    }
    let mut frame = serde_json::to_value(DaemonFrameUp::Event {
        adapter_id,
        event: AdapterEvent::HarnessModels { adapter_id: harness, catalog },
    })?;
    if let Some(event) = frame.get_mut("event").and_then(serde_json::Value::as_object_mut) {
        event.insert("kind".to_owned(), serde_json::Value::String("codex_models".to_owned()));
        event.remove("adapter_id");
    }
    serde_json::to_vec(&frame).map(Some)
}

/// Where an event goes out: the micro-batch, its own frame right now, or
/// nowhere.
enum Lane {
    Batch,
    Immediate(String),
    Drop,
}

/// A text delta skips the batch window: it is worth nothing late. One whose
/// watcher left while it was queued is dropped.
fn lane(adapter_id: &str, event: &AdapterEvent) -> serde_json::Result<Lane> {
    let watched = match event {
        AdapterEvent::TextDelta { local_id, delta, .. } => {
            !delta.is_empty() && crate::text_deltas::wanted(local_id)
        }
        _ => return Ok(Lane::Batch),
    };
    if !watched {
        return Ok(Lane::Drop);
    }
    let frame = DaemonFrameUp::Event { adapter_id: adapter_id.to_owned(), event: event.clone() };
    serde_json::to_string(&frame).map(Lane::Immediate)
}

/// Events observed but not yet on the wire. Sized to ride out a reconnect
/// backoff or a chunked transfer without stalling the adapters behind it.
const UPLOAD_QUEUE: usize = 8192;

/// Observes every adapter event as it is emitted, whatever the link is doing:
/// a local `CctuiAgent` follow must not wait on the server connection.
fn spawn_observer(
    mut events: mpsc::Receiver<(String, AdapterEvent)>,
) -> mpsc::Receiver<(String, AdapterEvent)> {
    let (tx, rx) = mpsc::channel(UPLOAD_QUEUE);
    tokio::spawn(async move {
        let mut early = crate::early_prompts::EarlyPrompts::default();
        while let Some((adapter_id, mut event)) = events.recv().await {
            crate::promptids::name(&mut event);
            observe_event(&adapter_id, &event);
            let again = early.observe(&event);
            for event in std::iter::once(event).chain(again) {
                if tx.send((adapter_id.clone(), event)).await.is_err() {
                    return;
                }
            }
        }
    });
    rx
}

fn observe_event(adapter_id: &str, event: &AdapterEvent) {
    crate::childwatch::global().observe(event);
    crate::guardwatch::global().observe(adapter_id, event);
    crate::toolblock_followup::observe(adapter_id, event);
    crate::replyledger::observe(event);
}

/// Claude Code requests `thinking.display: "omitted"`, so the API returns
/// thinking blocks as a bare replay signature. They render as nothing and cost
/// a `stream_events` row each.
fn is_textless_thinking(event: &AdapterEvent) -> bool {
    let AdapterEvent::Message { payload, .. } = event else { return false };
    if payload.get("role").and_then(serde_json::Value::as_str) != Some("assistant_thinking") {
        return false;
    }
    payload.get("text").and_then(serde_json::Value::as_str).is_none_or(|t| t.trim().is_empty())
}

fn event_local_id(event: &AdapterEvent) -> &str {
    match event {
        AdapterEvent::SessionStarted { local_id, .. }
        | AdapterEvent::Message { local_id, .. }
        | AdapterEvent::ToolUse { local_id, .. }
        | AdapterEvent::SessionEnded { local_id, .. }
        | AdapterEvent::Status { local_id, .. }
        | AdapterEvent::PermissionRequest { local_id, .. }
        | AdapterEvent::PermissionNotPending { local_id, .. }
        | AdapterEvent::AskQuestion { local_id, .. }
        | AdapterEvent::AskResolved { local_id }
        | AdapterEvent::PlanRequest { local_id, .. }
        | AdapterEvent::PlanResolved { local_id }
        | AdapterEvent::TextDelta { local_id, .. }
        | AdapterEvent::GuardStepState { local_id, .. }
        | AdapterEvent::TurnEnd { local_id, .. } => local_id,
        _ => "",
    }
}

const fn event_kind(event: &AdapterEvent) -> &'static str {
    match event {
        AdapterEvent::SessionStarted { .. } => "session_started",
        AdapterEvent::Message { .. } => "message",
        AdapterEvent::ToolUse { .. } => "tool_use",
        AdapterEvent::SessionEnded { .. } => "session_ended",
        AdapterEvent::Status { .. } => "status",
        AdapterEvent::AskQuestion { .. } => "ask_question",
        AdapterEvent::AskResolved { .. } => "ask_resolved",
        AdapterEvent::PlanRequest { .. } => "plan_request",
        AdapterEvent::PlanResolved { .. } => "plan_resolved",
        AdapterEvent::TextDelta { .. } => "text_delta",
        AdapterEvent::GuardStepState { .. } => "guard_step_state",
        AdapterEvent::TurnEnd { .. } => "turn_end",
        _ => "other",
    }
}

/// Splice already-serialized frames into one wire frame: a lone frame as-is,
/// several as the JSON of a [`DaemonFrameUp::Batch`].
fn coalesce(mut frames: Vec<Vec<u8>>) -> Vec<u8> {
    if frames.len() == 1 {
        return frames.pop().expect("len checked");
    }
    let body: usize = frames.iter().map(|f| f.len() + 1).sum();
    let mut out = Vec::with_capacity(body + 32);
    out.extend_from_slice(br#"{"type":"batch","frames":["#);
    for (i, frame) in frames.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(frame);
    }
    out.extend_from_slice(b"]}");
    out
}

/// Collect every event still owed to the wire at shutdown: the in-flight
/// micro-batch, plus events the adapters emit during their teardown flush.
/// Quiet only counts once `stopped` reports every adapter done: a driver
/// mid-poll when shutdown lands emits its teardown events later than any quiet
/// window. Stops after [`SHUTDOWN_DRAIN_QUIET`] of quiet past that, or at
/// [`SHUTDOWN_DRAIN_MAX`], so a stuck adapter can't wedge teardown.
async fn drain_for_shutdown(
    batch: Vec<Vec<u8>>,
    event_rx: &mut mpsc::Receiver<(String, AdapterEvent)>,
    scrub: &CompiledPatterns,
    stopped: impl Fn() -> bool,
) -> Vec<Vec<u8>> {
    let mut frames = batch;
    let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN_MAX;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let settled = stopped();
        let wait = if settled { SHUTDOWN_DRAIN_QUIET } else { SHUTDOWN_DRAIN_POLL };
        match tokio::time::timeout(wait.min(deadline - now), event_rx.recv()).await {
            Ok(Some((adapter_id, event))) => {
                let event = scrub_event(event, scrub);
                if let Ok(Some(frame)) = encode_event(adapter_id, event, harness_models_supported())
                {
                    frames.push(frame);
                }
            }
            Ok(None) => break,
            Err(_) if settled => break,
            Err(_) => {}
        }
    }
    frames
}

const SHUTDOWN_MESSAGE_BUDGET: usize = cctui_proto::chunk::CHUNK_THRESHOLD - 64;

/// Shutdown runs no chunk-ack loop, so each message must fit in one WS frame.
fn shutdown_messages(frames: Vec<Vec<u8>>) -> Vec<Message> {
    let mut groups: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut open = 0usize;
    for frame in frames {
        let len = frame.len() + 1;
        if groups.is_empty() || open + len > SHUTDOWN_MESSAGE_BUDGET {
            groups.push(Vec::new());
            open = 0;
        }
        open += len;
        groups.last_mut().expect("a group was opened above").push(frame);
    }
    groups
        .into_iter()
        .filter_map(|group| {
            let msg = prepare_serialized(coalesce(group)).into_message();
            if msg.is_none() {
                tracing::warn!("a shutdown frame too large for one message was dropped");
            }
            msg
        })
        .collect()
}

/// The wire form a prepared frame takes: a ready-to-send text message, a
/// zstd-compressed binary message, or a chunked transfer to drive over the
/// connection with ack/resume.
enum Prepared {
    Frame(String),
    /// The raw zstd bytes a [`DaemonFrameUp::Compressed`] would carry, sent as a
    /// binary message instead of base64 in JSON.
    Binary(Vec<u8>),
    Chunked(PendingTransfer),
    /// Post-compression bytes over [`MAX_PAYLOAD_BYTES`]; dropped unsent.
    Oversized(usize),
}

impl Prepared {
    /// The single WS message this sends as, if it is one.
    fn into_message(self) -> Option<Message> {
        match self {
            Self::Frame(text) => Some(Message::Text(text.into())),
            Self::Binary(bytes) => Some(Message::Binary(bytes.into())),
            Self::Chunked(_) | Self::Oversized(_) => None,
        }
    }
}

/// Compress `inner` when worthwhile, then chunk the compressed bytes if they
/// still exceed the threshold. Composes compression with the
/// chunk transfer while preserving its ack/resume semantics.
#[cfg(test)]
fn prepare_send(inner: &DaemonFrameUp) -> anyhow::Result<Prepared> {
    Ok(prepare_serialized(serde_json::to_vec(inner)?))
}

fn prepare_serialized(json: Vec<u8>) -> Prepared {
    match cctui_proto::compress::maybe_compress(&json) {
        (bytes, Some(codec)) => classify(bytes, Some(codec.to_owned())),
        (_, None) => classify(json, None),
    }
}

/// Turn the final post-compression wire `bytes` into a send decision: over the
/// size cap → drop; over the chunk threshold → chunked transfer; else one frame.
fn classify(bytes: Vec<u8>, codec: Option<String>) -> Prepared {
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Prepared::Oversized(bytes.len());
    }
    if bytes.len() > cctui_proto::chunk::CHUNK_THRESHOLD {
        let transfer =
            PendingTransfer::new(bytes, codec).expect("bytes exceed the chunk threshold");
        Prepared::Chunked(transfer)
    } else if codec.is_some() {
        Prepared::Binary(bytes)
    } else {
        Prepared::Frame(String::from_utf8(bytes).expect("serde_json output is valid utf8"))
    }
}

const CLAUDE_ADAPTER_ID: &str = "claude-code";

/// Where the purge queues its removals: the adapter's maintenance lane, or its
/// command channel for an adapter built without one.
enum PurgeSink {
    Lane(crate::maintenance::MaintenanceLane),
    Direct(mpsc::Sender<AdapterCommand>),
}

impl PurgeSink {
    /// `asked` is when the removal was asked for.
    async fn send(&self, command: AdapterCommand, asked: tokio::time::Instant) -> Result<(), ()> {
        match self {
            Self::Lane(lane) => lane.push(command, asked).await.map_err(drop),
            Self::Direct(tx) => tx.send(command).await.map_err(drop),
        }
    }
}

/// Feed one `Remove` per leaked job into the claude adapter, at the adapter's
/// own pace. Each removal is slow (kill the worker, wait for it to exit, then
/// `claude rm`), so a backlog of hundreds (a daemon updated after weeks of
/// archives) takes minutes to hours: this must never run on the transport
/// loop, which has to keep pinging the server meanwhile. Skips jobs that
/// vanished in the meantime, so an overlapping purge can't double-remove.
/// Through the maintenance lane, the backlog also leaves the adapter's command
/// channel free for spawns (incident of 11/10/2026).
async fn purge_leaked_jobs(
    sink: PurgeSink,
    shutdown: CancellationToken,
    jobs_root: std::path::PathBuf,
    leaked: Vec<String>,
) {
    let total = leaked.len();
    let asked = tokio::time::Instant::now();
    let mut sent = 0usize;
    for local_id in leaked {
        if !still_there(&known_jobs(&jobs_root), &local_id) {
            continue;
        }
        let command = AdapterCommand::Remove {
            local_id,
            command_id: None,
            initiator: cctui_proto::adapter::RemoveInitiator::Automatic,
        };
        tokio::select! {
            () = shutdown.cancelled() => {
                tracing::info!(sent, total, "adapter stopped; leaked job purge interrupted");
                return;
            }
            res = sink.send(command, asked) => {
                if res.is_err() {
                    tracing::info!(sent, total, "adapter command channel closed; leaked job purge interrupted");
                    return;
                }
                sent += 1;
            }
        }
    }
    tracing::info!(sent, total, "queued removal of claude jobs of archived sessions");
}

/// Archived session ids that are [`still_there`].
fn leaked_jobs(jobs_root: &std::path::Path, archived: &[String]) -> Vec<String> {
    let known = known_jobs(jobs_root);
    archived.iter().filter(|id| still_there(&known, id)).cloned().collect()
}

/// Whether a claude session is among the [`known_jobs`], or its `claude` runs
/// as a child of this daemon, which is not.
fn still_there(known: &[String], local_id: &str) -> bool {
    crate::ownchild::runs(local_id)
        || crate::configsweep::short_of(local_id).is_some_and(|short| known.contains(&short))
}

/// A frame this build has no variant for is skipped, never fatal: a newer
/// server must be able to send one without dropping the connection.
fn parse_frame(msg: Message) -> Option<DaemonFrameDown> {
    let txt = match msg {
        Message::Text(t) => t.to_string(),
        Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
        // Close + ping/pong/etc are not application frames.
        _ => return None,
    };
    serde_json::from_str(&txt)
        .inspect_err(|err| tracing::debug!(%err, "ignoring unrecognised down-frame"))
        .ok()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    fn sol_catalog() -> cctui_proto::codex_catalog::CodexModelCatalog {
        cctui_proto::codex_catalog::CodexModelCatalog {
            models: vec![cctui_proto::codex_catalog::CodexModel {
                id: "gpt-5.6-sol".into(),
                model: "gpt-5.6-sol".into(),
                display_name: "GPT-5.6 Sol".into(),
                description: String::new(),
                hidden: false,
                is_default: true,
                supported_efforts: vec![],
                default_effort: String::new(),
                input_modalities: vec![],
                upgrade: None,
                minimal_client_version: None,
            }],
            client_version: None,
        }
    }

    #[test]
    fn a_capable_server_gets_harness_models_as_is() {
        let frame = super::encode_event(
            "gemini".into(),
            AdapterEvent::HarnessModels { adapter_id: "gemini".into(), catalog: sol_catalog() },
            true,
        )
        .unwrap()
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(v["event"]["kind"], "harness_models");
        assert_eq!(v["event"]["adapter_id"], "gemini");
    }

    #[test]
    fn an_older_server_gets_codex_models_under_its_old_name_and_nothing_else() {
        let frame = super::encode_event(
            "codex".into(),
            AdapterEvent::HarnessModels { adapter_id: "codex".into(), catalog: sol_catalog() },
            false,
        )
        .unwrap()
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&frame).unwrap();
        assert_eq!(v["event"]["kind"], "codex_models");
        assert!(v["event"].get("adapter_id").is_none(), "{v}");
        assert_eq!(v["event"]["catalog"]["models"][0]["id"], "gpt-5.6-sol");
        let back: DaemonFrameUp = serde_json::from_slice(&frame).unwrap();
        assert!(matches!(
            back,
            DaemonFrameUp::Event { event: AdapterEvent::HarnessModels { adapter_id, .. }, .. }
                if adapter_id == "codex"
        ));
        let held = super::encode_event(
            "gemini".into(),
            AdapterEvent::HarnessModels { adapter_id: "gemini".into(), catalog: sol_catalog() },
            false,
        )
        .unwrap();
        assert!(held.is_none());
        let other = super::encode_event(
            "gemini".into(),
            AdapterEvent::TurnEnd { local_id: "s".into(), ts: None },
            false,
        )
        .unwrap();
        assert!(other.is_some(), "only the catalog is gated here");
    }

    use cctui_proto::api::DaemonAdapterConfig;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
    use cctui_proto::chunk::{Accept, Reassembler};
    use cctui_proto::ws::DaemonFrameUp;

    use super::{
        AdapterRunning, AfterAck, Duration, LIVENESS_TIMEOUT, Lane, PING_INTERVAL, PendingTransfer,
        SendGuard, Supervisor, compile_scrub, is_textless_thinking, lane, scrub_event,
    };

    #[test]
    fn the_features_frame_parses_with_extra_fields_and_an_unknown_frame_is_skipped() {
        use tokio_tungstenite::tungstenite::Message;
        let json = r#"{"type":"features","off":["files"],"from_the_future":true}"#;
        match super::parse_frame(Message::Text(json.into())) {
            Some(cctui_proto::ws::DaemonFrameDown::Features { off }) => assert_eq!(off, ["files"]),
            other => panic!("expected Features, got {other:?}"),
        }
        let unknown = r#"{"type":"from_the_future","x":1}"#;
        assert!(super::parse_frame(Message::Text(unknown.into())).is_none());
    }
    use crate::adapter_runtime::{Adapter, AdapterCtx, AdapterFactory};
    use crate::client::ServerClient;

    #[test]
    fn textless_thinking_is_filtered() {
        let msg = |payload| cctui_proto::adapter::AdapterEvent::Message {
            local_id: "s".to_owned(),
            payload,
            turn_id: None,
        };
        let thinking = |text| serde_json::json!({ "role": "assistant_thinking", "text": text });

        assert!(is_textless_thinking(&msg(thinking(""))));
        assert!(is_textless_thinking(&msg(thinking("   \n "))));
        assert!(is_textless_thinking(&msg(serde_json::json!({ "role": "assistant_thinking" }))));
        assert!(is_textless_thinking(&msg(
            serde_json::json!({ "role": "assistant_thinking", "text": null })
        )));

        assert!(!is_textless_thinking(&msg(thinking("weighing the options"))));
        assert!(
            !is_textless_thinking(&msg(
                serde_json::json!({ "role": "assistant_redacted_thinking", "text": "" })
            )),
            "the redacted placeholder is a distinct role and must survive"
        );
        assert!(!is_textless_thinking(&msg(
            serde_json::json!({ "role": "assistant", "text": "" })
        )));
        assert!(!is_textless_thinking(&cctui_proto::adapter::AdapterEvent::ToolUse {
            local_id: "s".to_owned(),
            payload: serde_json::json!({ "tool": "Bash" }),
        }));
    }

    #[test]
    fn scrub_event_masks_tool_use_secret_before_send() {
        let cfg = cctui_proto::ws::SecretScrubConfig { enabled: true, ..Default::default() };
        let scrub = compile_scrub(&cfg);
        let event = cctui_proto::adapter::AdapterEvent::ToolUse {
            local_id: "sess-1".to_owned(),
            payload: serde_json::json!({
                "command": "export GH_TOKEN=ghp_ABCDEFGHIJKLMNOPQRSTUVWX0123",
            }),
        };
        let out = scrub_event(event, &scrub);
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWX0123"), "secret leaked: {json}");
        assert!(json.contains("[REDACTED:github_token"), "no placeholder: {json}");
    }

    fn pty_chunk_bytes(event: &AdapterEvent) -> Vec<u8> {
        use base64::Engine as _;
        let AdapterEvent::PtyChunk { data, .. } = event else {
            panic!("not a pty chunk: {event:?}")
        };
        base64::engine::general_purpose::STANDARD.decode(data).expect("data stays valid base64")
    }

    #[test]
    fn scrub_event_keeps_a_pty_repaint_intact() {
        use base64::Engine as _;
        use std::fmt::Write as _;
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let words = ["Read", "src/main.rs", "Bash", "cargo test", "Edit", "\u{2500}\u{2502}"];
        let mut repaint = String::from("\x1b[?2026h\x1b[2J\x1b[H");
        for row in 0..40_usize {
            let (line, colour, word) = (row + 1, row * 7 % 256, words[row % 6]);
            write!(repaint, "\x1b[{line};3H\x1b[38;5;{colour}m{word} {row:02}").unwrap();
        }
        repaint.push_str("\x1b[?2026l");
        let data = base64::engine::general_purpose::STANDARD.encode(&repaint);
        let event = AdapterEvent::PtyChunk { local_id: "s".to_owned(), data: data.clone() };
        let out = scrub_event(event, &scrub);
        assert!(matches!(&out, AdapterEvent::PtyChunk { data: d, .. } if *d == data), "{out:?}");
    }

    #[test]
    fn scrub_event_keeps_non_utf8_pty_bytes_intact() {
        use base64::Engine as _;
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let bytes: Vec<u8> = (0..=255_u8).cycle().take(4096).collect();
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let out = scrub_event(AdapterEvent::PtyChunk { local_id: "s".to_owned(), data }, &scrub);
        assert_eq!(pty_chunk_bytes(&out), bytes);
    }

    #[test]
    fn scrub_event_masks_a_secret_inside_pty_text() {
        use base64::Engine as _;
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let token = format!("{}{}", "ghp_ABCDEFGHIJKL", "MNOPQRSTUVWX0123");
        let frame = format!("\x1b[1m$ export GH_TOKEN={token}\x1b[0m\r\n");
        let data = base64::engine::general_purpose::STANDARD.encode(&frame);
        let out = scrub_event(AdapterEvent::PtyChunk { local_id: "s".to_owned(), data }, &scrub);
        let text = String::from_utf8(pty_chunk_bytes(&out)).unwrap();
        assert!(!text.contains(&token), "secret leaked: {text}");
        assert!(text.starts_with("\x1b[1m$ export GH_TOKEN=[REDACTED:github_token"), "{text}");
        assert!(text.ends_with("\x1b[0m\r\n"), "{text}");
    }

    #[test]
    fn scrub_event_masks_a_secret_in_a_frame_cut_inside_a_letter() {
        use base64::Engine as _;
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let token = format!("{}{}", "ghp_ABCDEFGHIJKL", "MNOPQRSTUVWX0123");
        let ends: [(&[u8], &[u8]); 3] = [(b"\xa9 ", b""), (b"", b" \xe2\x94"), (b"\x80", b"\xc3")];
        for (front, back) in ends {
            let frame = [front, token.as_bytes(), back].concat();
            let data = base64::engine::general_purpose::STANDARD.encode(&frame);
            let event = AdapterEvent::PtyChunk { local_id: "s".to_owned(), data };
            let bytes = pty_chunk_bytes(&scrub_event(event, &scrub));
            assert!(!bytes.windows(8).any(|w| w == b"ghp_ABCD"), "secret leaked: {bytes:?}");
            assert!(bytes.starts_with(front) && bytes.ends_with(back), "{bytes:?}");
        }
    }

    #[test]
    fn scrub_event_keeps_a_pty_sign_in_url_and_unredacted_span_but_masks_tokens() {
        use base64::Engine as _;
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&code_challenge=Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0&state=Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1UaVo6IqTxyPzA";
        let shielded = "<unredacted>Zq8Lm2Vx9Rt4Kp7Wb3Nc6Hd1Fg5Js0Ye8Ua2Xo4Iq7Tv</unredacted>";
        let token = format!("{}{}", "ghp_ABCDEFGHIJKL", "MNOPQRSTUVWX0123");
        let frame = format!("{url}\r\n{shielded}\r\n<unredacted>{token}</unredacted>\r\n");
        let data = base64::engine::general_purpose::STANDARD.encode(&frame);
        let out = scrub_event(AdapterEvent::PtyChunk { local_id: "s".to_owned(), data }, &scrub);
        let text = String::from_utf8(pty_chunk_bytes(&out)).unwrap();
        assert!(text.contains(url), "{text}");
        assert!(text.contains(shielded), "{text}");
        assert!(!text.contains(&token), "{text}");
        let link = AdapterEvent::SignInLink { local_id: "s".to_owned(), url: url.to_owned() };
        assert!(
            matches!(scrub_event(link, &scrub), AdapterEvent::SignInLink { url: u, .. } if u == url)
        );
    }

    #[test]
    fn scrub_event_never_relays_a_token_split_across_deltas() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let delta = |item: &str, text: &str| AdapterEvent::TextDelta {
            local_id: "split-s1".to_owned(),
            item_id: item.to_owned(),
            delta: text.to_owned(),
        };
        let mut shown = String::new();
        for chunk in ["found ghp_AB", "CDEFGHIJKL", "MNOPQRSTUVWX", "0123 in env"] {
            let AdapterEvent::TextDelta { delta, .. } = scrub_event(delta("m:0", chunk), &scrub)
            else {
                panic!("a delta stays a delta");
            };
            shown.push_str(&delta);
        }
        assert!(!shown.contains("ghp_AB"), "secret prefix leaked: {shown}");
        assert!(shown.contains("[REDACTED:github_token"), "{shown}");
        assert_eq!(shown.rsplit(']').next(), Some(" in "), "{shown}");

        let AdapterEvent::TextDelta { delta: next, .. } =
            scrub_event(delta("m:1", "fresh "), &scrub)
        else {
            panic!("a delta stays a delta");
        };
        assert_eq!(next, "fresh ", "another item's carry is not prepended");
    }

    #[test]
    fn scrub_event_never_relays_a_token_split_by_another_items_delta() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig {
            enabled: true,
            ..Default::default()
        });
        let show = |item: &str, text: &str| {
            let event = AdapterEvent::TextDelta {
                local_id: "split-s2".to_owned(),
                item_id: item.to_owned(),
                delta: text.to_owned(),
            };
            match scrub_event(event, &scrub) {
                AdapterEvent::TextDelta { delta, .. } => delta,
                other => panic!("a delta stays a delta: {other:?}"),
            }
        };
        let first = show("m:0", "found ghp_ABCDEFGHIJKL");
        let aside = show("m:1", "fresh te");
        let last = show("m:0", "MNOPQRSTUVWX0123 in env ");
        assert_eq!((first.as_str(), aside.as_str()), ("found ", "fresh "));
        assert!(last.starts_with("[REDACTED:github_token"), "{last}");
        assert!(last.ends_with("] in env "), "{last}");
        assert_eq!(show("m:1", "xt "), "text ");
    }

    #[tokio::test]
    async fn events_are_observed_while_nothing_uploads_them() {
        let watch = crate::childwatch::global().register_bound("pump-child-1");
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let _upload = super::spawn_observer(rx);
        for i in 0..64 {
            let event = AdapterEvent::AskResolved { local_id: format!("pump-other-{i}") };
            tx.send(("claude-code".to_owned(), event)).await.unwrap();
        }
        let ask = AdapterEvent::AskQuestion {
            local_id: "pump-child-1".to_owned(),
            question: "which one?".to_owned(),
            questions: None,
            preamble: None,
            prompt_id: None,
        };
        tx.send(("claude-code".to_owned(), ask)).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while watch.snapshot().and_then(|s| s.blocked).is_none() {
            assert!(tokio::time::Instant::now() < deadline, "the ask was never observed");
            watch.changed(Duration::from_millis(50)).await;
        }
    }

    #[test]
    fn an_empty_scrubbed_delta_is_not_sent() {
        crate::text_deltas::set("lane-empty", true);
        let delta = AdapterEvent::TextDelta {
            local_id: "lane-empty".to_owned(),
            item_id: "m:0".to_owned(),
            delta: String::new(),
        };
        assert!(matches!(lane("claude-code", &delta).unwrap(), Lane::Drop));
        crate::text_deltas::set("lane-empty", false);
    }

    #[test]
    fn scrub_event_is_noop_when_disabled() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig::default());
        let event = cctui_proto::adapter::AdapterEvent::Message {
            local_id: "s".to_owned(),
            payload: serde_json::json!({ "text": "ghp_ABCDEFGHIJKLMNOPQRSTUVWX0123" }),
            turn_id: None,
        };
        let out = scrub_event(event, &scrub);
        assert!(serde_json::to_string(&out).unwrap().contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWX0123"));
    }

    /// Records the config each `build` call was handed, so a test can assert
    /// whether (and with what config) an adapter was (re)built.
    #[derive(Clone, Default)]
    struct BuildRecorder {
        builds: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    struct StubAdapter;

    #[async_trait::async_trait]
    impl Adapter for StubAdapter {
        fn id(&self) -> &'static str {
            "stub"
        }
        async fn start(&self, ctx: AdapterCtx) -> anyhow::Result<()> {
            // Idle until cancelled so the spawned task doesn't error out.
            ctx.shutdown.cancelled().await;
            Ok(())
        }
    }

    struct StubFactory {
        recorder: BuildRecorder,
    }

    impl AdapterFactory for StubFactory {
        fn id(&self) -> &'static str {
            "stub"
        }
        fn build(&self, config: serde_json::Value) -> Box<dyn Adapter> {
            self.recorder.builds.lock().unwrap().push(config);
            Box::new(StubAdapter)
        }
    }

    fn cfg(mode: &str) -> DaemonAdapterConfig {
        DaemonAdapterConfig {
            adapter_id: "stub".into(),
            config: serde_json::json!({ "mode": mode }),
            enabled: true,
        }
    }

    #[tokio::test]
    async fn config_change_rebuilds_adapter_identical_does_not_churn() {
        let recorder = BuildRecorder::default();
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![Box::new(StubFactory { recorder: recorder.clone() })],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, _event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        // First reconcile: adapter starts → one build with mode=bg.
        supervisor.reconcile(vec![cfg("bg")], &mut running, &event_tx, &shutdown);
        let first_token = running.get("stub").expect("adapter running").shutdown.clone();
        assert_eq!(recorder.builds.lock().unwrap().len(), 1);

        // Identical reconcile: no churn — still one build, same instance.
        supervisor.reconcile(vec![cfg("bg")], &mut running, &event_tx, &shutdown);
        assert_eq!(recorder.builds.lock().unwrap().len(), 1, "identical config must not rebuild");
        assert!(!first_token.is_cancelled(), "identical config must not cancel the adapter");

        // Changed reconcile (mode bg→sdk): rebuild — second build with the new
        // config, old instance cancelled, fresh token in the map.
        supervisor.reconcile(vec![cfg("sdk")], &mut running, &event_tx, &shutdown);
        let builds = recorder.builds.lock().unwrap().clone();
        assert_eq!(builds.len(), 2, "config change must rebuild the adapter");
        assert_eq!(builds[1], serde_json::json!({ "mode": "sdk" }));
        assert!(first_token.is_cancelled(), "old adapter instance must be cancelled on rebuild");
        let new_token = &running.get("stub").expect("adapter still running").shutdown;
        assert!(!new_token.is_cancelled(), "rebuilt adapter must be live");
    }

    #[tokio::test]
    async fn command_for_unknown_adapter_fails_the_command_result() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let command_id = uuid::Uuid::new_v4();
        let spec = cctui_proto::adapter::SessionSpec {
            service_tier: None,
            adapter_id: "opencode".into(),
            working_dir: None,
            prompt: None,
            name: None,
            permission_mode: None,
            effort: None,
            model: None,
            env: std::collections::BTreeMap::new(),
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: None,
        };
        let frame = cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "opencode".to_owned(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::Spawn {
                spec,
                command_id: Some(command_id),
                session_id: Some(command_id),
            }),
            trace: None,
        };
        supervisor
            .handle_frame(frame, &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
            .await;
        match event_rx.recv().await {
            Some((
                adapter_id,
                cctui_proto::adapter::AdapterEvent::CommandResult { command_id: got, ok, error },
            )) => {
                assert_eq!(adapter_id, "opencode");
                assert_eq!(got, command_id);
                assert!(!ok);
                assert!(error.unwrap().contains("not running"));
            }
            other => panic!("expected a failed CommandResult, got {other:?}"),
        }
    }

    /// A `Command` for an adapter whose queue is full must neither block the
    /// transport loop nor vanish: the server-side waiter gets a failed result.
    #[tokio::test]
    async fn command_for_a_full_adapter_queue_is_rejected_not_awaited() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, _commands_rx) = mpsc::channel(1);
        // Fill the (never drained) queue.
        commands_tx
            .try_send(cctui_proto::adapter::AdapterCommand::ResumeMarks { marks: vec![] })
            .unwrap();
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let command_id = uuid::Uuid::new_v4();
        let frame = cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "claude-code".to_owned(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::Remove {
                local_id: "deadbeef-0000-0000-0000-000000000000".to_owned(),
                command_id: Some(command_id),
                initiator: cctui_proto::adapter::RemoveInitiator::User,
            }),
            trace: None,
        };
        let handled = supervisor.handle_frame(
            frame,
            &mut running,
            &event_tx,
            &frame_up_tx,
            &mut scrub,
            &shutdown,
        );
        tokio::time::timeout(Duration::from_secs(5), handled)
            .await
            .expect("handle_frame must not block on a full adapter queue");
        match event_rx.try_recv() {
            Ok((
                _,
                cctui_proto::adapter::AdapterEvent::CommandResult { command_id: got, ok, error },
            )) => {
                assert_eq!(got, command_id);
                assert!(!ok);
                assert!(error.unwrap().contains("queue is full"));
            }
            other => panic!("expected a failed CommandResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_reply_sent_twice_reaches_the_agent_once_and_is_answered_twice() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let command_id = uuid::Uuid::new_v4();
        let reply = || cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "claude-code".to_owned(),
            command: Box::new(AdapterCommand::Reply {
                local_id: "s".to_owned(),
                recover_auth: false,
                text: "water the plants".to_owned(),
                ask_picks: None,
                env: std::collections::BTreeMap::new(),
                command_id: Some(command_id),
                turn_id: None,
                prompt_id: None,
            }),
            trace: None,
        };
        for _ in 0..2 {
            supervisor
                .handle_frame(reply(), &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
                .await;
        }
        assert!(matches!(commands_rx.try_recv(), Ok(AdapterCommand::Reply { .. })));
        assert!(commands_rx.try_recv().is_err(), "once");
        assert!(event_rx.try_recv().is_err(), "its own result is still to come");

        super::observe_event(
            "claude-code",
            &AdapterEvent::CommandResult { command_id, ok: true, error: None },
        );
        supervisor
            .handle_frame(reply(), &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
            .await;
        assert!(commands_rx.try_recv().is_err(), "still once");
        assert!(matches!(
            event_rx.try_recv(),
            Ok((_, AdapterEvent::CommandResult { command_id: got, ok: true, .. })) if got == command_id
        ));
    }

    #[tokio::test]
    async fn a_start_that_arrives_twice_starts_one_session() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let command_id = uuid::Uuid::new_v4();
        let start = || cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "claude-code".to_owned(),
            command: Box::new(AdapterCommand::Spawn {
                spec: serde_json::from_value(serde_json::json!({ "adapter_id": "claude-code" }))
                    .unwrap(),
                command_id: Some(command_id),
                session_id: Some(uuid::Uuid::new_v4()),
            }),
            trace: None,
        };
        for _ in 0..2 {
            supervisor
                .handle_frames(
                    vec![start()],
                    &mut running,
                    &event_tx,
                    &frame_up_tx,
                    &mut scrub,
                    &shutdown,
                )
                .await;
        }
        assert!(matches!(commands_rx.try_recv(), Ok(AdapterCommand::Spawn { .. })));
        assert!(commands_rx.try_recv().is_err(), "once");
        assert!(event_rx.try_recv().is_err(), "its own result is still to come");

        super::observe_event(
            "claude-code",
            &AdapterEvent::CommandResult { command_id, ok: true, error: None },
        );
        supervisor
            .handle_frames(
                vec![start()],
                &mut running,
                &event_tx,
                &frame_up_tx,
                &mut scrub,
                &shutdown,
            )
            .await;
        assert!(commands_rx.try_recv().is_err(), "still once");
        assert!(matches!(
            event_rx.try_recv(),
            Ok((_, AdapterEvent::CommandResult { command_id: got, ok: true, .. })) if got == command_id
        ));
    }

    /// Tapped on a page that had no connection, while the question was answered elsewhere.
    #[tokio::test]
    async fn picks_of_a_question_that_is_gone_reach_no_other_one() {
        let session = "supervisor-late-picks";
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let (tx, rx) = mpsc::channel(8);
        let mut up = super::spawn_observer(rx);
        let plan = AdapterEvent::PlanRequest {
            local_id: session.to_owned(),
            plan: "drop the table".to_owned(),
            preamble: None,
            prompt_id: None,
        };
        tx.send(("claude-code".to_owned(), plan)).await.unwrap();
        let Some((_, AdapterEvent::PlanRequest { prompt_id: Some(open), .. })) = up.recv().await
        else {
            panic!("the plan goes up with an id")
        };
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let yes = |command_id, prompt_id| cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "claude-code".to_owned(),
            command: Box::new(AdapterCommand::Reply {
                local_id: session.to_owned(),
                recover_auth: false,
                text: "Yes".to_owned(),
                ask_picks: Some(vec![vec![0]]),
                prompt_id,
                env: std::collections::BTreeMap::new(),
                command_id: Some(command_id),
                turn_id: None,
            }),
            trace: None,
        };
        let late = uuid::Uuid::new_v4();
        let frame = yes(late, Some("the question before".to_owned()));
        supervisor
            .handle_frame(frame, &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
            .await;
        assert!(commands_rx.try_recv().is_err(), "it would accept the plan");
        assert!(matches!(
            event_rx.try_recv(),
            Ok((_, AdapterEvent::CommandResult { command_id, ok: false, error: Some(why) }))
                if command_id == late && why == cctui_proto::adapter::ANSWERED_ALREADY
        ));

        for prompt_id in [Some(open), None] {
            let frame = yes(uuid::Uuid::new_v4(), prompt_id);
            supervisor
                .handle_frame(frame, &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
                .await;
            assert!(matches!(commands_rx.try_recv(), Ok(AdapterCommand::Reply { .. })));
        }
    }

    /// A live view must never share the command queue's fate: with the command
    /// queue full, `WatchPty` still lands — on `pty_watch_tx`.
    #[tokio::test]
    async fn watch_pty_bypasses_a_full_command_queue() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, _commands_rx) = mpsc::channel(1);
        commands_tx
            .try_send(cctui_proto::adapter::AdapterCommand::ResumeMarks { marks: vec![] })
            .unwrap();
        let (pty_watch_tx, mut pty_watch_rx) = mpsc::channel(4);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: Some(pty_watch_tx),
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let frame = cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "claude-code".to_owned(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::WatchPty {
                local_id: "sess-1".to_owned(),
                watch: true,
            }),
            trace: None,
        };
        let handled = supervisor.handle_frame(
            frame,
            &mut running,
            &event_tx,
            &frame_up_tx,
            &mut scrub,
            &shutdown,
        );
        tokio::time::timeout(Duration::from_secs(5), handled)
            .await
            .expect("handle_frame must not block");
        assert_eq!(pty_watch_rx.try_recv().unwrap(), ("sess-1".to_owned(), true));
        assert!(event_rx.try_recv().is_err(), "no rejection result for a routed watch");
    }

    #[tokio::test]
    async fn interrupt_bypasses_a_full_command_queue_and_coalesces() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, _commands_rx) = mpsc::channel(1);
        commands_tx
            .try_send(cctui_proto::adapter::AdapterCommand::ResumeMarks { marks: vec![] })
            .unwrap();
        let interrupts = crate::adapter_runtime::InterruptQueue::default();
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "codex".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: Some(interrupts.clone()),
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let followed = crate::childwatch::global().register_bound("interrupt-child-1");
        let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for command_id in [first, second] {
            let frame = cctui_proto::ws::DaemonFrameDown::Command {
                adapter_id: "codex".to_owned(),
                command: Box::new(cctui_proto::adapter::AdapterCommand::Interrupt {
                    local_id: "interrupt-child-1".to_owned(),
                    command_id: Some(command_id),
                }),
                trace: None,
            };
            let handled = supervisor.handle_frame(
                frame,
                &mut running,
                &event_tx,
                &frame_up_tx,
                &mut scrub,
                &shutdown,
            );
            tokio::time::timeout(Duration::from_secs(5), handled)
                .await
                .expect("handle_frame must not block");
        }
        assert!(event_rx.try_recv().is_err(), "an interrupt is never rejected for a full queue");
        crate::childwatch::global().note_turn_end("interrupt-child-1");
        let later = std::time::Instant::now() + crate::childwatch::DONE_TEXT_GRACE;
        let crate::childwatch::Assessment::Finished(outcome) =
            followed.snapshot().unwrap().assess(later)
        else {
            panic!("the interrupted turn is over");
        };
        assert!(outcome.error.is_some(), "a parent must learn that its child was stopped");
        assert_eq!(
            interrupts.drain(),
            vec![crate::adapter_runtime::PendingInterrupt {
                local_id: "interrupt-child-1".to_owned(),
                command_ids: vec![first, second],
            }],
        );
    }

    /// An adapter with no live view keeps the command path, so `WatchPty`
    /// still answers "unsupported" rather than silently vanishing.
    #[tokio::test]
    async fn watch_pty_without_a_pty_watch_channel_stays_on_the_command_path() {
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, _event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let (commands_tx, mut commands_rx) = mpsc::channel(4);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "no-live-view".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let frame = cctui_proto::ws::DaemonFrameDown::Command {
            adapter_id: "no-live-view".to_owned(),
            command: Box::new(cctui_proto::adapter::AdapterCommand::WatchPty {
                local_id: "sess-1".to_owned(),
                watch: true,
            }),
            trace: None,
        };
        supervisor
            .handle_frame(frame, &mut running, &event_tx, &frame_up_tx, &mut scrub, &shutdown)
            .await;
        assert!(matches!(
            commands_rx.try_recv(),
            Ok(cctui_proto::adapter::AdapterCommand::WatchPty { watch: true, .. })
        ));
    }

    #[tokio::test]
    async fn a_transcript_ack_reaches_the_named_adapter_and_an_unknown_frame_is_ignored() {
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({}),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let (event_tx, _event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let marks = vec![("sess-1".to_owned(), 4096_u64)];
        for adapter_id in ["claude-code", "codex"] {
            supervisor
                .handle_frame(
                    cctui_proto::ws::DaemonFrameDown::TranscriptAck {
                        adapter_id: adapter_id.to_owned(),
                        session_marks: marks.clone(),
                    },
                    &mut running,
                    &event_tx,
                    &frame_up_tx,
                    &mut scrub,
                    &CancellationToken::new(),
                )
                .await;
        }
        match commands_rx.try_recv() {
            Ok(cctui_proto::adapter::AdapterCommand::AckMarks { marks: got }) => {
                assert_eq!(got, marks);
            }
            other => panic!("expected AckMarks, got {other:?}"),
        }
        assert!(commands_rx.try_recv().is_err(), "an ack for another adapter is dropped");

        // A frame from a newer server must be skipped, not close the socket.
        let unknown = tokio_tungstenite::tungstenite::Message::Text(
            r#"{"type":"some_future_frame","whatever":1}"#.into(),
        );
        assert!(super::parse_frame(unknown).is_none());
    }

    #[tokio::test]
    async fn resume_marks_removes_leaked_jobs_of_archived_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let jobs = tmp.path().join("jobs");
        std::fs::create_dir_all(jobs.join("deadbeef")).unwrap();
        std::fs::create_dir_all(jobs.join("cafebabe")).unwrap();
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({ "jobs_root": jobs.to_str().unwrap() }),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        let (event_tx, _event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let frame = cctui_proto::ws::DaemonFrameDown::ResumeMarks {
            session_marks: vec![],
            archived: vec![
                "deadbeef-0000-0000-0000-000000000000".to_owned(),
                "12345678-0000-0000-0000-000000000000".to_owned(),
                "cafebabe-0000-0000-0000-000000000000".to_owned(),
            ],
        };
        supervisor
            .handle_frame(
                frame,
                &mut running,
                &event_tx,
                &frame_up_tx,
                &mut scrub,
                &CancellationToken::new(),
            )
            .await;
        // The purge runs on its own task, so the commands arrive asynchronously.
        let mut removed = Vec::new();
        while removed.len() < 2 {
            let cmd = tokio::time::timeout(Duration::from_secs(5), commands_rx.recv())
                .await
                .expect("purge must queue the leaked removals")
                .expect("command channel open");
            match cmd {
                cctui_proto::adapter::AdapterCommand::Remove {
                    local_id,
                    command_id,
                    initiator,
                } => {
                    assert!(command_id.is_none());
                    assert_eq!(initiator, cctui_proto::adapter::RemoveInitiator::Automatic);
                    removed.push(local_id);
                }
                // The marks fan-out precedes the purge.
                cctui_proto::adapter::AdapterCommand::ResumeMarks { .. } => {}
                other => panic!("expected Remove, got {other:?}"),
            }
        }
        assert_eq!(
            removed,
            vec![
                "deadbeef-0000-0000-0000-000000000000".to_owned(),
                "cafebabe-0000-0000-0000-000000000000".to_owned(),
            ]
        );
        tokio::task::yield_now().await;
        assert!(commands_rx.try_recv().is_err(), "a session without a job dir must not be removed");
    }

    /// Archived while the machine was away, in a mode that leaves no job on disk.
    #[tokio::test]
    async fn an_archive_that_missed_the_machine_ends_a_child_of_the_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let running = claude_running(tmp.path(), commands_tx);
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let id = |n: u8| format!("0b5e55ed-0000-4000-8000-00000000000{n}");
        let own = crate::ownchild::OwnChild::hold(&id(1));
        drop(crate::ownchild::OwnChild::hold(&id(2)));
        supervisor.purge_archived_jobs(&running, &[id(1), id(2)]);
        assert_eq!(expect_removals(&mut commands_rx, 1).await, [id(1)]);
        tokio::task::yield_now().await;
        assert!(commands_rx.try_recv().is_err(), "one that is over is left alone");
        drop(own);
    }

    fn claude_running(
        jobs: &std::path::Path,
        commands_tx: mpsc::Sender<AdapterCommand>,
    ) -> std::collections::HashMap<String, AdapterRunning> {
        let mut running = std::collections::HashMap::new();
        running.insert(
            "claude-code".to_owned(),
            AdapterRunning {
                shutdown: CancellationToken::new(),
                config: serde_json::json!({ "jobs_root": jobs.to_str().unwrap() }),
                commands_tx,
                maintenance: None,
                pty_watch_tx: None,
                interrupts: None,
                tasks: Vec::new(),
            },
        );
        running
    }

    async fn expect_removals(
        commands_rx: &mut mpsc::Receiver<AdapterCommand>,
        count: usize,
    ) -> Vec<String> {
        let mut removed = Vec::new();
        while removed.len() < count {
            let cmd = tokio::time::timeout(Duration::from_secs(5), commands_rx.recv())
                .await
                .expect("purge must queue the leaked removals")
                .expect("command channel open");
            match cmd {
                AdapterCommand::Remove { local_id, command_id, initiator } => {
                    assert!(command_id.is_none());
                    assert_eq!(initiator, cctui_proto::adapter::RemoveInitiator::Automatic);
                    removed.push(local_id);
                }
                other => panic!("expected Remove, got {other:?}"),
            }
        }
        removed
    }

    #[tokio::test(start_paused = true)]
    async fn archived_jobs_frame_removes_leaked_jobs_once_per_retry_window() {
        let tmp = tempfile::tempdir().unwrap();
        let jobs = tmp.path().join("jobs");
        std::fs::create_dir_all(jobs.join("deadbeef")).unwrap();
        std::fs::create_dir_all(jobs.join("cafebabe")).unwrap();
        let (commands_tx, mut commands_rx) = mpsc::channel(8);
        let mut running = claude_running(&jobs, commands_tx);
        let (event_tx, _event_rx) = mpsc::channel(8);
        let (frame_up_tx, _frame_up_rx) = mpsc::channel(8);
        let mut scrub = cctui_crypto::redact::CompiledPatterns::disabled();
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![],
        );
        let frame = || cctui_proto::ws::DaemonFrameDown::ArchivedJobs {
            session_ids: vec![
                "deadbeef-0000-0000-0000-000000000000".to_owned(),
                "12345678-0000-0000-0000-000000000000".to_owned(),
                "cafebabe-0000-0000-0000-000000000000".to_owned(),
            ],
        };
        supervisor
            .handle_frame(
                frame(),
                &mut running,
                &event_tx,
                &frame_up_tx,
                &mut scrub,
                &CancellationToken::new(),
            )
            .await;
        assert_eq!(
            expect_removals(&mut commands_rx, 2).await,
            vec![
                "deadbeef-0000-0000-0000-000000000000".to_owned(),
                "cafebabe-0000-0000-0000-000000000000".to_owned(),
            ]
        );
        tokio::task::yield_now().await;
        assert!(commands_rx.try_recv().is_err(), "a session without a job dir must not be removed");

        // The next heartbeat's answer names the same jobs (`claude rm` may
        // have refused); they are not re-queued inside the retry window.
        supervisor
            .handle_frame(
                frame(),
                &mut running,
                &event_tx,
                &frame_up_tx,
                &mut scrub,
                &CancellationToken::new(),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(commands_rx.try_recv().is_err(), "removal must not repeat every heartbeat");
    }

    #[test]
    fn purge_gap_doubles_and_caps() {
        assert_eq!(super::purge_gap(0), Duration::from_mins(10));
        assert_eq!(super::purge_gap(1), Duration::from_mins(20));
        assert_eq!(super::purge_gap(3), Duration::from_mins(80));
        assert_eq!(super::purge_gap(8), Duration::from_hours(24));
        assert_eq!(super::purge_gap(40), Duration::from_hours(24));
    }

    /// A job that stays on disk after each attempt (a root-owned file, a
    /// worktree occupied by a live session) is retried on a doubling gap,
    /// and its history is forgotten once the dir is gone.
    #[test]
    fn purge_due_backs_off_while_the_job_stays_on_disk() {
        let mut attempts = std::collections::HashMap::new();
        let job = || vec!["deadbeef".to_owned()];
        let t0 = tokio::time::Instant::from_std(std::time::Instant::now());
        assert_eq!(super::purge_due(&mut attempts, job(), t0), job(), "first sighting is due");
        assert!(super::purge_due(&mut attempts, job(), t0 + Duration::from_mins(9)).is_empty());
        assert_eq!(super::purge_due(&mut attempts, job(), t0 + Duration::from_mins(10)), job());
        // Second failure: the gap is now 20 minutes.
        let t1 = t0 + Duration::from_mins(10);
        assert!(super::purge_due(&mut attempts, job(), t1 + Duration::from_mins(19)).is_empty());
        assert_eq!(super::purge_due(&mut attempts, job(), t1 + Duration::from_mins(20)), job());
        assert_eq!(attempts["deadbeef"].failures, 2);
        // The dir is gone (or the session is no longer archived): forgotten,
        // so a fresh leak of the same id starts over at the first gap.
        assert!(super::purge_due(&mut attempts, vec![], t1 + Duration::from_mins(21)).is_empty());
        assert!(attempts.is_empty());
        assert_eq!(super::purge_due(&mut attempts, job(), t1 + Duration::from_mins(22)), job());
        assert_eq!(attempts["deadbeef"].failures, 0);
    }

    #[test]
    fn jobs_on_disk_lists_job_dirs_only() {
        let tmp = tempfile::tempdir().unwrap();
        let jobs = tmp.path().join("jobs");
        std::fs::create_dir_all(jobs.join("deadbeef")).unwrap();
        std::fs::create_dir_all(jobs.join("cafebabe")).unwrap();
        std::fs::create_dir_all(jobs.join("not-a-short")).unwrap();
        std::fs::write(jobs.join("pins.json"), "{}").unwrap();
        std::fs::write(jobs.join("0badf00d"), "").unwrap();
        assert_eq!(super::jobs_on_disk(&jobs), vec!["cafebabe".to_owned(), "deadbeef".to_owned()]);
        assert!(super::jobs_on_disk(&tmp.path().join("missing")).is_empty());
    }

    #[test]
    fn a_living_claude_without_a_job_dir_counts_until_it_has_ended() {
        let tmp = tempfile::tempdir().unwrap();
        let (jobs, sessions) = (tmp.path().join("jobs"), tmp.path().join("sessions"));
        std::fs::create_dir_all(jobs.join("deadbeef")).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let entry = |job: &str, pid: u32| {
            std::fs::write(
                sessions.join(format!("{job}.json")),
                serde_json::json!({ "pid": pid, "jobId": job }).to_string(),
            )
            .unwrap();
        };
        entry("cafebabe", child.id());
        entry("deadbeef", child.id());
        entry("not-a-short", child.id());
        let archived = ["cafebabe-0000-0000-0000-000000000000".to_owned()];
        assert_eq!(super::known_jobs(&jobs), ["cafebabe", "deadbeef"]);
        assert_eq!(super::leaked_jobs(&jobs, &archived), archived);

        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(super::known_jobs(&jobs), ["deadbeef"]);
        assert!(super::leaked_jobs(&jobs, &archived).is_empty());
    }

    /// A claude-code stand-in that never drains its command channel, the way
    /// the real adapter looks while it serialises `Remove`s (kill, wait for the
    /// worker, `claude rm`: tens of seconds each).
    struct StuckAdapter;

    #[async_trait::async_trait]
    impl Adapter for StuckAdapter {
        fn id(&self) -> &'static str {
            "claude-code"
        }
        async fn start(&self, ctx: AdapterCtx) -> anyhow::Result<()> {
            // Hold `ctx.commands` open without ever receiving from it.
            ctx.shutdown.cancelled().await;
            Ok(())
        }
    }

    struct StuckFactory;

    impl AdapterFactory for StuckFactory {
        fn id(&self) -> &'static str {
            "claude-code"
        }
        fn build(&self, _config: serde_json::Value) -> Box<dyn Adapter> {
            Box::new(StuckAdapter)
        }
    }

    /// The paused clock makes the connect ceiling deterministic: nothing else
    /// can make progress, so time advances to the timeout rather than elapsing.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_ws_upgrade_fails_the_connect_instead_of_hanging() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stall = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
            drop(sock);
        });

        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        let err = supervisor
            .run_once(CancellationToken::new(), &mut running, &event_tx, &mut event_rx)
            .await
            .expect_err("a stalled upgrade must fail the connect");
        assert!(err.to_string().contains("did not complete within"), "{err}");
        stall.abort();
    }

    /// Until then the server knows only what the daemon before could do.
    #[tokio::test]
    async fn a_new_connection_begins_with_a_heartbeat() {
        use futures_util::StreamExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let first = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            loop {
                let msg = ws.next().await.unwrap().unwrap();
                // Tests beside this one send through the same process.
                if let tokio_tungstenite::tungstenite::Message::Text(text) = msg
                    && text.contains(r#""type":"heartbeat""#)
                {
                    // Open until it has been looked at: an end would come first now and then.
                    return (text.to_string(), ws);
                }
            }
        });
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        let run =
            supervisor.run_once(CancellationToken::new(), &mut running, &event_tx, &mut event_rx);
        let (first, _open) = tokio::select! {
            first = tokio::time::timeout(PING_INTERVAL / 4, first) => first.expect("at once").unwrap(),
            _ = run => panic!("the connection ended"),
        };
        assert!(first.contains("blob_fetch"), "{first}");
    }

    /// A `ResumeMarks` archiving more jobs than the 64-deep command channel
    /// holds must not block the transport loop: pings keep flowing.
    #[tokio::test]
    async fn resume_marks_backlog_does_not_starve_pings() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        const BACKLOG: usize = 500; // load_archived's LIMIT
        const PING: Duration = Duration::from_millis(50);

        let tmp = tempfile::tempdir().unwrap();
        let jobs = tmp.path().join("jobs");
        let archived: Vec<String> =
            (0..BACKLOG).map(|i| format!("{i:08x}-0000-0000-0000-000000000000")).collect();
        for id in &archived {
            std::fs::create_dir_all(jobs.join(&id[..8])).unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![Box::new(StuckFactory)],
        )
        .with_ping_interval(PING);
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        let jobs_root = jobs.to_str().unwrap().to_owned();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let reconcile = serde_json::json!({
                "type": "reconcile",
                "adapters": [{
                    "adapter_id": "claude-code",
                    "config": { "jobs_root": jobs_root },
                    "enabled": true,
                }],
                "secret_scrub": [],
            });
            ws.send(Message::Text(reconcile.to_string().into())).await.unwrap();
            let marks =
                cctui_proto::ws::DaemonFrameDown::ResumeMarks { session_marks: vec![], archived };
            ws.send(Message::Text(serde_json::to_string(&marks).unwrap().into())).await.unwrap();

            // Count keepalives over a window worth forty ping intervals; the
            // bar below is a quarter of that, to ride out a loaded test host.
            let window = PING * 40;
            let deadline = tokio::time::Instant::now() + window;
            let mut pings = 0usize;
            loop {
                let Ok(next) = tokio::time::timeout_at(deadline, ws.next()).await else { break };
                match next {
                    Some(Ok(Message::Ping(_))) => pings += 1,
                    Some(Ok(_)) => {}
                    _ => break,
                }
            }
            // Finish the close handshake so the daemon sees a clean Close
            // rather than a connection reset.
            ws.close(None).await.ok();
            while let Some(Ok(_)) = ws.next().await {}
            pings
        });

        // A frozen loop never reads the server's Close either, so bound the
        // wait: a timeout here is the freeze, not a slow test.
        let run = supervisor.run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx);
        // Only the return matters: a loop that answers the Close is alive.
        let _ = tokio::time::timeout(PING * 600, run)
            .await
            .expect("transport loop froze: it never read the server's Close");
        let pings = server.await.unwrap();
        assert!(
            pings >= 10,
            "expected keepalive pings throughout the purge of {BACKLOG} jobs, got {pings}"
        );
        super::stop_adapters(&mut running).await;
    }

    #[tokio::test]
    async fn queued_events_go_out_under_the_settings_of_their_connection() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        let event = AdapterEvent::ToolUse {
            local_id: "s".to_owned(),
            payload: serde_json::json!({ "command": "queued acme-0042" }),
        };
        event_tx.send(("claude-code".to_owned(), event)).await.unwrap();

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            // A server that is slow to read the settings.
            tokio::time::sleep(super::BATCH_WINDOW * 3).await;
            let reconcile = serde_json::json!({
                "type": "reconcile",
                "adapters": [],
                "secret_scrub": {
                    "enabled": true,
                    "patterns": [{ "name": "acme", "regex": "acme-[0-9]{4}" }],
                },
            });
            ws.send(Message::Text(reconcile.to_string().into())).await.unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                if text.as_str().contains("queued") {
                    return text.as_str().to_owned();
                }
            }
            panic!("the event never came");
        });
        let run = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let sent = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                sent = server => sent.unwrap(),
                _ = run => panic!("the connection ended before the event was sent"),
            }
        })
        .await
        .expect("the event follows the settings");
        assert!(sent.contains("queued [REDACTED:acme"), "{sent}");
    }

    #[test]
    fn a_connection_starts_with_the_last_settings_or_the_defaults() {
        let off = cctui_proto::ws::SecretScrubConfig::default();
        assert!(super::scrub_until_reconcile(Some(off)).is_empty(), "switched off stays off");
        assert!(!super::scrub_until_reconcile(None).is_empty(), "on by default");
    }

    fn ended(local_id: &str) -> (String, AdapterEvent) {
        let reason = cctui_proto::adapter::EndReason::Completed;
        ("claude-code".to_owned(), AdapterEvent::SessionEnded { local_id: local_id.into(), reason })
    }

    /// A reset inside the batch window must not lose what was batched, and
    /// what the adapters emit while the link is down follows it on reconnect.
    #[tokio::test]
    async fn events_from_a_reconnect_gap_land_on_the_next_connection() {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        // Built once per process, which takes longer than the server below waits.
        let _ = super::scrub_until_reconcile(None);
        event_tx.send(ended("batched-1")).await.unwrap();
        let reset = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let reconcile = serde_json::json!({ "type": "reconcile", "adapters": [] });
            ws.send(Message::Text(reconcile.to_string().into())).await.unwrap();
            tokio::time::sleep(super::BATCH_WINDOW / 5).await;
            drop(ws);
            listener
        });
        let first = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let _ = tokio::time::timeout(Duration::from_secs(10), first)
            .await
            .expect("the dropped link ends the connection");
        let listener = reset.await.unwrap();
        assert!(event_rx.try_recv().is_err(), "the event had moved into the batch");
        assert_eq!(supervisor.pending_batch.lock().unwrap().frames.len(), 1, "parked, not dropped");

        event_tx.send(ended("offline-2")).await.unwrap();
        // This server never sends a `Reconcile`; the events reach it all the same.
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let mut seen = Vec::new();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                seen.extend(
                    ["batched-1", "offline-2"].into_iter().filter(|id| text.as_str().contains(id)),
                );
                if seen.len() == 2 {
                    break;
                }
            }
            seen
        });
        let second = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let seen = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                seen = server => seen.unwrap(),
                _ = second => panic!("the connection ended before the gap was delivered"),
            }
        })
        .await
        .expect("the gap's events reach the new connection");
        assert_eq!(seen, ["batched-1", "offline-2"]);
    }

    #[test]
    fn only_a_pong_to_a_later_ping_confirms_a_frame() {
        let mut held = super::Unconfirmed::default();
        held.sent(vec![b"a".to_vec(), b"b".to_vec()]);
        let ping = held.ping();
        held.sent(vec![b"c".to_vec()]);
        held.confirm(b"");
        assert_eq!(held.frames.len(), 3);
        held.confirm(&ping);
        assert_eq!(held.frames, [b"c".to_vec()], "written after the ping: still open");
        held.confirm(&ping);
        assert_eq!(held.frames.len(), 1);
        held.confirm(&held.ping());
        assert!(held.frames.is_empty());
        assert_eq!(held.bytes, 0);
    }

    /// A message written into a connection that then turns out dead was never
    /// confirmed, so the next connection carries it again; its status is not.
    #[tokio::test]
    async fn content_a_dead_connection_swallowed_is_sent_on_the_next_one() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;

        async fn read_until(
            listener: tokio::net::TcpListener,
            needle: &'static str,
        ) -> (tokio::net::TcpListener, String) {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(text) = msg
                    && text.as_str().contains(needle)
                {
                    return (listener, text.as_str().to_owned());
                }
            }
            panic!("{needle} never arrived");
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        let message = AdapterEvent::Message {
            local_id: "s".into(),
            payload: serde_json::json!({ "role": "assistant", "text": "swallowed" }),
            turn_id: None,
        };
        let started = AdapterEvent::SessionStarted {
            local_id: "begun-in-the-gap".into(),
            meta: cctui_proto::adapter::SessionMeta::default(),
        };
        event_tx.send(("codex".to_owned(), started)).await.unwrap();
        event_tx.send(("codex".to_owned(), message)).await.unwrap();
        event_tx.send(ended("ended-once")).await.unwrap();

        let server = tokio::spawn(read_until(listener, "swallowed"));
        let first = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let _ = tokio::time::timeout(Duration::from_secs(10), first)
            .await
            .expect("the dropped link ends the connection");
        let (listener, _) = server.await.unwrap();

        let server = tokio::spawn(read_until(listener, "swallowed"));
        let second = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let (_, resent) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                read = server => read.unwrap(),
                _ = second => panic!("the connection ended before the message came again"),
            }
        })
        .await
        .expect("the message reaches the new connection");
        assert!(!resent.contains("ended-once"), "{resent}");
        let start = resent.find("begun-in-the-gap").expect("the server must meet the session");
        assert!(start < resent.find("swallowed").unwrap(), "{resent}");
    }

    #[tokio::test]
    async fn what_is_older_than_an_interrupted_transfer_goes_out_before_it() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![],
        );
        let older = AdapterEvent::Message {
            local_id: "s".into(),
            payload: serde_json::json!({ "role": "assistant", "text": "older" }),
            turn_id: None,
        };
        supervisor.pending_batch.lock().unwrap().push_event("codex".into(), older).unwrap();
        let newer = PendingTransfer::new(vec![0; cctui_proto::chunk::CHUNK_THRESHOLD + 1], None);
        *supervisor.pending_transfer.lock().unwrap() = newer;

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                for sent in ["older", "transfer_id"] {
                    if text.as_str().contains(sent) {
                        return sent;
                    }
                }
            }
            panic!("neither arrived");
        });
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();
        let connection = Box::pin(supervisor.run_once(
            CancellationToken::new(),
            &mut running,
            &event_tx,
            &mut event_rx,
        ));
        let first = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                biased;
                first = server => first.unwrap(),
                _ = connection => panic!("the connection ended first"),
            }
        });
        assert_eq!(first.await.expect("something arrives"), "older");
    }

    fn chunk_parts(frame: DaemonFrameUp) -> (String, u32, u32, String) {
        match frame {
            DaemonFrameUp::Chunk { transfer_id, chunk_index, total_chunks, data, .. } => {
                (transfer_id, chunk_index, total_chunks, data)
            }
            _ => panic!("expected a chunk frame"),
        }
    }

    #[test]
    fn small_frames_take_the_single_message_fast_path() {
        assert!(PendingTransfer::new(vec![0u8; 1024], None).is_none());
        assert!(
            PendingTransfer::new(vec![0u8; cctui_proto::chunk::CHUNK_THRESHOLD], None).is_none()
        );
        assert!(
            PendingTransfer::new(vec![0u8; cctui_proto::chunk::CHUNK_THRESHOLD + 1], None)
                .is_some()
        );
    }

    #[test]
    fn resume_completes_20mb_transfer_across_repeated_disconnects() {
        // The ticket's acceptance test: a 20MB event over a link killed every
        // few chunks must still complete by resuming from the last acked chunk.
        let payload: Vec<u8> =
            (0..20 * 1024 * 1024).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let mut sender = PendingTransfer::new(payload.clone(), None).expect("20MB must chunk");
        let total = sender.total;
        let mut server = Reassembler::new(64 * 1024 * 1024);
        let mut completed: Option<Vec<u8>> = None;
        let mut connections = 0u32;
        let mut sends = 0u32;
        let kill_after = 5u32;
        let mut guard = 0u32;
        while completed.is_none() {
            guard += 1;
            assert!(guard < 100_000, "resume loop failed to converge");
            connections += 1;
            sender.rewind_to_ack();
            let mut sent_this_conn = 0u32;
            while sender.has_unsent() {
                let (id, idx, tot, data) = chunk_parts(sender.next_frame().0);
                sends += 1;
                match server.accept(&id, idx, tot, &data) {
                    Accept::Pending(highest) => sender.record_ack(highest),
                    Accept::Complete(bytes) => {
                        completed = Some(bytes);
                        break;
                    }
                    Accept::Restart => sender.record_ack(None),
                }
                sent_this_conn += 1;
                if sent_this_conn >= kill_after {
                    break;
                }
            }
        }
        assert_eq!(completed.unwrap(), payload, "resumed transfer must be byte-exact");
        assert!(connections > 1, "completing must have spanned multiple connections");
        // Resuming past the acked prefix means no chunk is ever re-sent.
        assert_eq!(sends, total, "resume must not re-upload already-acked chunks");
    }

    fn synth_event(i: usize) -> DaemonFrameUp {
        DaemonFrameUp::Event {
            adapter_id: "claude-code".into(),
            event: cctui_proto::adapter::AdapterEvent::Message {
                local_id: format!("sess-{}", i % 4),
                payload: serde_json::json!({ "text": format!("event number {i}"), "n": i }),
                turn_id: None,
            },
        }
    }

    fn hi_entropy_event(rng: &mut u64, i: usize) -> DaemonFrameUp {
        let bytes: Vec<u8> = (0..12_500)
            .map(|_| {
                *rng ^= *rng << 13;
                *rng ^= *rng >> 7;
                *rng ^= *rng << 17;
                *rng as u8
            })
            .collect();
        let blob = hex::encode(bytes);
        DaemonFrameUp::Event {
            adapter_id: "claude-code".into(),
            event: cctui_proto::adapter::AdapterEvent::Message {
                local_id: format!("s{i}"),
                payload: serde_json::json!({ "n": i, "blob": blob }),
                turn_id: None,
            },
        }
    }

    #[test]
    fn coalesce_single_stays_event_many_becomes_batch() {
        let one = super::coalesce(vec![ser(&synth_event(0))]);
        assert_eq!(one, ser(&synth_event(0)), "a lone frame is sent as serialized");
        let batch = super::coalesce((0..3).map(|i| ser(&synth_event(i))).collect());
        let frames = (0..3).map(synth_event).collect();
        assert_eq!(batch, ser(&DaemonFrameUp::Batch { frames }), "matches serde's Batch");
        match serde_json::from_slice(&batch).unwrap() {
            DaemonFrameUp::Batch { frames } => assert_eq!(frames.len(), 3),
            _ => panic!("expected a batch"),
        }
    }

    fn ser(frame: &DaemonFrameUp) -> Vec<u8> {
        serde_json::to_vec(frame).unwrap()
    }

    #[test]
    fn compressed_batch_is_a_binary_message_of_raw_zstd() {
        let events: Vec<DaemonFrameUp> = (0..200).map(synth_event).collect();
        let json = ser(&DaemonFrameUp::Batch { frames: events });
        let prepared = super::prepare_serialized(json.clone());
        let super::Prepared::Binary(bytes) = prepared else {
            panic!("a compressible batch must go out binary")
        };
        assert!(bytes.len() < json.len());
        assert_eq!(cctui_proto::compress::decompress_codec("zstd", &bytes).unwrap(), json);
        let msg = super::prepare_serialized(json).into_message().unwrap();
        assert!(matches!(msg, tokio_tungstenite::tungstenite::Message::Binary(_)));
    }

    #[test]
    fn uncompressible_frame_falls_back_to_text() {
        let json = ser(&synth_event(1));
        let msg = super::prepare_serialized(json.clone()).into_message().unwrap();
        let tokio_tungstenite::tungstenite::Message::Text(text) = msg else {
            panic!("small frame stays text")
        };
        assert_eq!(text.as_bytes(), json.as_slice());
    }

    #[test]
    fn small_batch_sends_plain_uncompressed_frame() {
        // One small event flushes as a plain Event frame — never compressed and
        // never chunked, so tiny frames aren't taxed with zstd overhead.
        let prepared = super::prepare_send(&synth_event(1)).unwrap();
        let super::Prepared::Frame(text) = prepared else { panic!("small frame must not chunk") };
        let back: DaemonFrameUp = serde_json::from_str(&text).unwrap();
        assert!(matches!(back, DaemonFrameUp::Event { .. }), "small frame stays a plain Event");
    }

    #[test]
    fn oversized_payload_is_dropped_without_chunking() {
        // Over the 32 MiB cap → Oversized (dropped); at the cap → normal chunk.
        let over = vec![0u8; super::MAX_PAYLOAD_BYTES + 1];
        assert!(matches!(super::classify(over, None), super::Prepared::Oversized(_)));
        let at_cap = vec![0u8; super::MAX_PAYLOAD_BYTES];
        assert!(matches!(super::classify(at_cap, None), super::Prepared::Chunked(_)));
    }

    #[test]
    fn session_ids_lists_batch_members_for_the_give_up_log() {
        let mut rng = 0x1234_5678_9abc_def0_u64;
        let batch =
            super::coalesce((0..800).map(|i| ser(&hi_entropy_event(&mut rng, i))).collect());
        let super::Prepared::Chunked(t) = super::prepare_serialized(batch) else {
            panic!("a large batch must chunk");
        };
        let ids = t.session_ids();
        assert!(!ids.is_empty(), "the give-up log must name the affected sessions");
        assert!(ids.iter().all(|s| s.starts_with('s')), "ids are the batch's local ids");
    }

    #[test]
    fn text_delta_skips_the_batch_while_watched_and_is_dropped_otherwise() {
        let delta = || cctui_proto::adapter::AdapterEvent::TextDelta {
            local_id: "lane-s1".to_owned(),
            item_id: "m:0".to_owned(),
            delta: "Hel".to_owned(),
        };
        assert!(matches!(lane("claude-code", &delta()).unwrap(), Lane::Drop));
        crate::text_deltas::set("lane-s1", true);
        let Lane::Immediate(payload) = lane("claude-code", &delta()).unwrap() else {
            panic!("a watched delta must go out on its own frame");
        };
        assert!(payload.contains(r#""kind":"text_delta""#), "{payload}");
        assert!(payload.contains(r#""delta":"Hel""#), "{payload}");
        crate::text_deltas::set("lane-s1", false);
        let message = cctui_proto::adapter::AdapterEvent::Message {
            local_id: "lane-s1".to_owned(),
            payload: serde_json::json!({"role": "assistant", "text": "Hello"}),
            turn_id: None,
        };
        assert!(matches!(lane("claude-code", &message).unwrap(), Lane::Batch));
    }

    #[test]
    fn heartbeat_prepares_as_immediate_plain_frame() {
        // Heartbeats never enter the batch buffer (the ping arm sends them
        // directly); prepared, one is a small plain frame, proving the control
        // path is never delayed or wrapped by batching.
        let hb = DaemonFrameUp::Heartbeat {
            sent_at: chrono::Utc::now(),
            bandwidth: None,
            update_hook: None,
            resources: None,
            claude_jobs: None,
            harness: None,
            mark_acks: None,
            auth_recovery: None,
            transcript_audit: None,
            session_purge: None,
            blob_fetch: None,
            start_repeats: None,
            bound_permission_requests: None,
        };
        let super::Prepared::Frame(text) = super::prepare_send(&hb).unwrap() else {
            panic!("heartbeat must not chunk")
        };
        assert!(text.contains(r#""type":"heartbeat""#));
    }

    #[test]
    fn batched_compressed_chunked_20mb_resumes_across_disconnects() {
        // The acceptance test, extended for a ~20MB batch of
        // events is coalesced, compressed, and chunked; a link killed every few
        // chunks must still complete by resuming, and the server-side reassemble
        // → decompress → parse must recover the exact batch.
        let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
        let events: Vec<DaemonFrameUp> = (0..800).map(|i| hi_entropy_event(&mut rng, i)).collect();
        let want = events.len();
        let inner = super::coalesce(events.iter().map(ser).collect());
        let super::Prepared::Chunked(mut sender) = super::prepare_serialized(inner) else {
            panic!("a 20MB batch must chunk")
        };
        let codec = sender.codec.clone();
        assert_eq!(codec.as_deref(), Some("zstd"), "large batch must be zstd-tagged");
        let total = sender.total;

        let mut server = Reassembler::new(128 * 1024 * 1024);
        let mut compressed: Option<Vec<u8>> = None;
        let mut sends = 0u32;
        let mut connections = 0u32;
        let mut guard = 0u32;
        while compressed.is_none() {
            guard += 1;
            assert!(guard < 100_000, "resume loop failed to converge");
            connections += 1;
            sender.rewind_to_ack();
            let mut sent_this_conn = 0u32;
            while sender.has_unsent() {
                let (id, idx, tot, data) = chunk_parts(sender.next_frame().0);
                sends += 1;
                match server.accept(&id, idx, tot, &data) {
                    Accept::Pending(highest) => sender.record_ack(highest),
                    Accept::Complete(bytes) => {
                        compressed = Some(bytes);
                        break;
                    }
                    Accept::Restart => sender.record_ack(None),
                }
                sent_this_conn += 1;
                if sent_this_conn >= 4 {
                    break;
                }
            }
        }
        assert!(connections > 1, "completing must span multiple connections");
        assert_eq!(sends, total, "resume must not re-upload acked chunks");
        let joined = cctui_proto::compress::decompress_codec("zstd", &compressed.unwrap()).unwrap();
        let back: DaemonFrameUp = serde_json::from_slice(&joined).unwrap();
        match back {
            DaemonFrameUp::Batch { frames } => assert_eq!(frames.len(), want),
            _ => panic!("reassembled payload must be the original batch"),
        }
    }

    #[test]
    fn next_frame_flags_resent_chunks_as_retransmit() {
        // First pass: every chunk is forward (never emitted before).
        let mut t =
            PendingTransfer::new(vec![9u8; cctui_proto::chunk::CHUNK_SIZE * 3 + 1], None).unwrap();
        assert_eq!(t.total, 4);
        for _ in 0..4 {
            assert!(!t.next_frame().1, "first emission of a chunk is forward");
        }
        // A disconnect acked chunk 0 only; resume rewinds to chunk 1. Chunks 1..3
        // were already emitted, so re-sending them is a retransmit.
        t.record_ack(Some(0));
        t.rewind_to_ack();
        for expected_idx in 1..4 {
            let (frame, retransmit) = t.next_frame();
            assert!(retransmit, "re-sending an already-emitted chunk is a retransmit");
            let (_, idx, _, _) = chunk_parts(frame);
            assert_eq!(idx, expected_idx);
        }
    }

    #[test]
    fn forward_event_frame_bytes_are_counted() {
        use crate::counters::{BandwidthCounters, Subsystem};
        // The batch-flush arm accounts a plain (non-chunked) event frame as
        // forward-path bytes; assert the accounting the arm performs.
        let counters = BandwidthCounters::new();
        let super::Prepared::Frame(text) = super::prepare_send(&synth_event(1)).unwrap() else {
            panic!("small event must be a plain frame")
        };
        counters.add(Subsystem::Forward, text.len() as u64);
        assert_eq!(counters.summary().forward, text.len() as u64);
        assert!(counters.summary().forward > 0);
    }

    /// A transfer cut after any number of its four chunks arrives once and whole on the next
    /// connection, whose server knows none of them, with one, two or eight chunks on the way
    /// at a time. No chunk goes out twice but those sent before the server said so.
    #[test]
    fn a_transfer_cut_by_a_reconnect_completes_on_the_new_connection() {
        let payload = vec![9u8; cctui_proto::chunk::CHUNK_SIZE * 3 + 1];
        for sent_before in 0..4 {
            for window in [1, 2, 8] {
                let mut guard = SendGuard::open(None);
                let mut sender = PendingTransfer::new(payload.clone(), None).unwrap();
                for index in 0..sent_before {
                    sender.next_frame();
                    assert_eq!(sender.on_ack(Some(index), &mut guard), AfterAck::Sending);
                }
                sender.rewind_to_ack();
                let mut server = Reassembler::new(64 * 1024 * 1024);
                let mut acks = std::collections::VecDeque::new();
                let mut arrived = Vec::new();
                let mut sent = 0;
                let mut end = AfterAck::Sending;
                while end == AfterAck::Sending {
                    if sender.has_unsent() && acks.len() < window {
                        sent += 1;
                        let (id, idx, total, data) = chunk_parts(sender.next_frame().0);
                        acks.push_back(match server.accept(&id, idx, total, &data) {
                            Accept::Pending(highest) => highest,
                            Accept::Complete(bytes) => {
                                arrived.push(bytes);
                                Some(total - 1)
                            }
                            Accept::Restart => None,
                        });
                    } else {
                        let ack = acks.pop_front().expect("nothing to send and nothing to hear");
                        end = sender.on_ack(ack, &mut guard);
                    }
                }
                assert_eq!(end, AfterAck::Done, "cut after {sent_before}, {window} at a time");
                assert!(
                    arrived == [payload.clone()],
                    "cut after {sent_before}, {window} at a time"
                );
                assert!(sent <= 4 + window, "{sent} chunks, cut after {sent_before}");
            }
        }
    }

    /// A server that refuses the first chunk, or loses the transfer at the third each time, gets
    /// it a few times and not for ever.
    #[test]
    fn a_transfer_refused_again_and_again_is_given_up() {
        let answers: [fn(u32) -> Option<u32>; 2] = [|_| None, |index| (index < 2).then_some(index)];
        for answer in answers {
            let mut guard = SendGuard::open(None);
            let payload = vec![9u8; cctui_proto::chunk::CHUNK_SIZE * 3 + 1];
            let mut sender = PendingTransfer::new(payload, None).unwrap();
            let mut sent = 0;
            let mut end = AfterAck::Sending;
            while end == AfterAck::Sending {
                assert!(sender.has_unsent() && sent < 20, "stuck or endless after {sent} chunks");
                sent += 1;
                let (_, index, _, _) = chunk_parts(sender.next_frame().0);
                end = sender.on_ack(answer(index), &mut guard);
            }
            assert_eq!(end, AfterAck::GaveUp);
            assert!(guard.is_tombstoned(&sender.id));
        }
    }

    /// After a new link the server sends a waiting reply again and starts its clock anew.
    #[tokio::test]
    async fn a_held_reply_is_said_to_be_held_on_every_repeat() {
        let id = uuid::Uuid::new_v4();
        let held = AdapterEvent::ReplyHeld { local_id: "s".to_owned(), command_id: id };
        assert_eq!(crate::replyledger::repeated(id), None);
        let (event_tx, mut events) = tokio::sync::mpsc::channel(4);
        let (up_tx, _up) = tokio::sync::mpsc::channel(4);
        for known in [false, true, true] {
            if known {
                crate::replyledger::observe(&held);
            }
            let repeat = crate::replyledger::repeated(id).expect("it was here before");
            super::answer_repeat("claude-code".to_owned(), id, repeat, &event_tx, &up_tx);
            let said = events.try_recv().ok();
            assert_eq!(
                matches!(said, Some((_, AdapterEvent::ReplyHeld { command_id, .. })) if command_id == id),
                known
            );
        }
    }

    #[test]
    fn record_ack_is_monotonic_and_marks_completion() {
        let mut t =
            PendingTransfer::new(vec![7u8; cctui_proto::chunk::CHUNK_SIZE * 3 + 1], None).unwrap();
        assert_eq!(t.total, 4);
        t.record_ack(Some(2));
        // A stale lower ack must not rewind progress.
        t.record_ack(Some(1));
        assert_eq!(t.resume_index(), 3);
        assert!(!t.is_complete());
        t.record_ack(Some(3));
        assert!(t.is_complete());
    }

    #[test]
    fn liveness_timeout_allows_at_least_two_missed_pings() {
        // The daemon pings every PING_INTERVAL and the server auto-pongs, so
        // last_rx refreshes each interval. The liveness window must span
        // several pings or a single dropped pong would trigger a needless
        // reconnect.
        assert!(
            LIVENESS_TIMEOUT >= PING_INTERVAL * 2,
            "LIVENESS_TIMEOUT must tolerate >=2 missed pings to avoid flapping"
        );
    }

    #[tokio::test]
    async fn words_take_what_waits_before_them_along_at_once() {
        let mut batch = super::EventBatch::default();
        let left = |batch: &super::EventBatch| {
            batch.deadline.unwrap().saturating_duration_since(tokio::time::Instant::now())
        };
        let tool = cctui_proto::adapter::AdapterEvent::ToolUse {
            local_id: "s".into(),
            payload: serde_json::json!({}),
        };
        batch.push_event("a".into(), tool.clone()).unwrap();
        assert!(left(&batch) > super::BATCH_WINDOW / 2, "a tool call waits for company");
        batch.push_event("a".into(), msg_event("s")).unwrap();
        assert!(left(&batch) <= super::WORDS_WINDOW);
        batch.push_event("a".into(), tool).unwrap();
        assert!(left(&batch) <= super::WORDS_WINDOW, "nothing puts it off again");
        assert_eq!(batch.take().len(), 3, "in one frame, in order");
    }

    fn msg_event(local_id: &str) -> cctui_proto::adapter::AdapterEvent {
        cctui_proto::adapter::AdapterEvent::Message {
            local_id: local_id.to_owned(),
            payload: serde_json::json!({ "text": "tail" }),
            turn_id: None,
        }
    }

    #[tokio::test]
    async fn shutdown_drain_keeps_batch_and_flushes_late_tail() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig::default());
        let (tx, mut rx) = mpsc::channel::<(String, cctui_proto::adapter::AdapterEvent)>(8);
        // A late teardown-flush event lands after the drain begins.
        tx.send(("claude-code".to_owned(), msg_event("late"))).await.unwrap();
        drop(tx);
        let batch = vec![ser(&synth_event(0))];
        let frames = super::drain_for_shutdown(batch, &mut rx, &scrub, || true).await;
        assert_eq!(frames.len(), 2, "the in-flight batch plus the drained tail must survive");
        let ids: Vec<String> = frames
            .iter()
            .map(|f| match serde_json::from_slice::<DaemonFrameUp>(f).unwrap() {
                DaemonFrameUp::Event { event, .. } => super::event_local_id(&event).to_owned(),
                _ => panic!("drain must produce Event frames"),
            })
            .collect();
        assert_eq!(ids, vec!["sess-0", "late"], "batch first, then the drained tail, in order");
    }

    #[tokio::test]
    async fn shutdown_drain_stops_when_all_senders_drop() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig::default());
        let (tx, mut rx) = mpsc::channel::<(String, cctui_proto::adapter::AdapterEvent)>(8);
        drop(tx);
        let started = tokio::time::Instant::now();
        let frames = super::drain_for_shutdown(Vec::new(), &mut rx, &scrub, || true).await;
        assert!(frames.is_empty());
        assert!(
            started.elapsed() < super::SHUTDOWN_DRAIN_MAX,
            "a closed channel must end the drain before the hard cap"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_drain_waits_for_an_adapter_still_flushing() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig::default());
        let (tx, mut rx) = mpsc::channel::<(String, cctui_proto::adapter::AdapterEvent)>(8);
        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stopped.clone();
        tokio::spawn(async move {
            tokio::time::sleep(super::SHUTDOWN_DRAIN_QUIET * 2).await;
            tx.send(("claude-code".to_owned(), msg_event("end"))).await.unwrap();
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(super::SHUTDOWN_DRAIN_MAX).await;
            drop(tx);
        });
        let started = tokio::time::Instant::now();
        let frames = super::drain_for_shutdown(Vec::new(), &mut rx, &scrub, || {
            stopped.load(std::sync::atomic::Ordering::SeqCst)
        })
        .await;
        assert_eq!(frames.len(), 1, "an event emitted past the quiet window still drains");
        assert!(
            started.elapsed() < super::SHUTDOWN_DRAIN_QUIET * 4,
            "once the adapters stopped, quiet ends the drain before the hard cap"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_drain_gives_up_on_an_adapter_that_never_stops() {
        let scrub = compile_scrub(&cctui_proto::ws::SecretScrubConfig::default());
        let (_tx, mut rx) = mpsc::channel::<(String, cctui_proto::adapter::AdapterEvent)>(8);
        let started = tokio::time::Instant::now();
        let frames = super::drain_for_shutdown(Vec::new(), &mut rx, &scrub, || false).await;
        assert!(frames.is_empty());
        let elapsed = started.elapsed();
        assert!(elapsed >= super::SHUTDOWN_DRAIN_MAX, "waited for the adapters: {elapsed:?}");
        assert!(elapsed < super::SHUTDOWN_DRAIN_MAX + super::SHUTDOWN_DRAIN_QUIET, "{elapsed:?}");
    }

    fn shutdown_local_ids(messages: Vec<tokio_tungstenite::tungstenite::Message>) -> Vec<String> {
        use tokio_tungstenite::tungstenite::Message;
        let mut ids = Vec::new();
        for msg in messages {
            let bytes = match msg {
                Message::Text(t) => t.as_str().as_bytes().to_vec(),
                Message::Binary(b) => cctui_proto::compress::zstd_decompress(&b).unwrap(),
                other => panic!("unexpected shutdown message {other:?}"),
            };
            let frames = match serde_json::from_slice::<DaemonFrameUp>(&bytes).unwrap() {
                DaemonFrameUp::Batch { frames } => frames,
                frame => vec![frame],
            };
            for frame in frames {
                let DaemonFrameUp::Event { event, .. } = frame else { panic!("expected events") };
                let ended =
                    matches!(event, cctui_proto::adapter::AdapterEvent::SessionEnded { .. });
                let tag = if ended { "end:" } else { "" };
                ids.push(format!("{tag}{}", super::event_local_id(&event)));
            }
        }
        ids
    }

    #[test]
    fn shutdown_tail_past_the_chunk_threshold_still_delivers_session_ended() {
        let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
        let ended = |id: &str| {
            ser(&DaemonFrameUp::Event {
                adapter_id: "claude-code".into(),
                event: cctui_proto::adapter::AdapterEvent::SessionEnded {
                    local_id: id.to_owned(),
                    reason: cctui_proto::adapter::EndReason::Completed,
                },
            })
        };
        let mut frames = vec![ended("first")];
        frames.extend((0..40).map(|i| ser(&hi_entropy_event(&mut rng, i))));
        frames.push(ended("last"));
        let total: usize = frames.iter().map(Vec::len).sum();
        assert!(total > cctui_proto::chunk::CHUNK_THRESHOLD, "tail must exceed one frame");

        let messages = super::shutdown_messages(frames);
        assert!(messages.len() > 1, "split across several messages");
        let ids = shutdown_local_ids(messages);
        let mut want = vec!["end:first".to_owned()];
        want.extend((0..40).map(|i| format!("s{i}")));
        want.push("end:last".to_owned());
        assert_eq!(ids, want, "every frame survives, in drain order");
    }

    #[test]
    fn small_shutdown_tail_stays_one_message() {
        let frames: Vec<Vec<u8>> = (0..3).map(|i| ser(&synth_event(i))).collect();
        let messages = super::shutdown_messages(frames);
        assert_eq!(messages.len(), 1);
        assert_eq!(shutdown_local_ids(messages), ["sess-0", "sess-1", "sess-2"]);
        assert!(super::shutdown_messages(Vec::new()).is_empty());
    }

    #[test]
    fn parse_frame_decodes_text_and_binary_and_skips_control() {
        use tokio_tungstenite::tungstenite::Message;
        let json = r#"{"type":"ack","seq":7}"#;
        for msg in [Message::Text(json.into()), Message::Binary(json.as_bytes().to_vec().into())] {
            match super::parse_frame(msg) {
                Some(cctui_proto::ws::DaemonFrameDown::Ack { seq }) => assert_eq!(seq, 7),
                other => panic!("expected Ack, got {other:?}"),
            }
        }
        assert!(super::parse_frame(Message::Ping(Vec::new().into())).is_none());
        assert!(super::parse_frame(Message::Close(None)).is_none());
    }

    #[test]
    fn a_newer_servers_extra_fields_on_a_known_frame_are_ignored() {
        use tokio_tungstenite::tungstenite::Message;
        let json = r#"{"type":"ack","seq":7,"from_the_future":{"x":1}}"#;
        match super::parse_frame(Message::Text(json.into())) {
            Some(cctui_proto::ws::DaemonFrameDown::Ack { seq }) => assert_eq!(seq, 7),
            other => panic!("expected Ack, got {other:?}"),
        }
    }

    /// Counts adapter instances that are live at the same time. `peak > 1`
    /// means two codex `LogTail`s would share one `codex-offsets.json`.
    #[derive(Clone, Default)]
    struct LiveTracker {
        live: Arc<Mutex<usize>>,
        peak: Arc<Mutex<usize>>,
        sessions: Arc<Mutex<usize>>,
        builds: Arc<Mutex<usize>>,
        connects: Arc<Mutex<usize>>,
        commands: Arc<Mutex<Vec<&'static str>>>,
    }

    impl LiveTracker {
        fn live(&self) -> usize {
            *self.live.lock().unwrap()
        }
        fn peak(&self) -> usize {
            *self.peak.lock().unwrap()
        }
        fn sessions(&self) -> usize {
            *self.sessions.lock().unwrap()
        }
        fn builds(&self) -> usize {
            *self.builds.lock().unwrap()
        }
        fn connects(&self) -> usize {
            *self.connects.lock().unwrap()
        }
        fn commands(&self) -> Vec<&'static str> {
            self.commands.lock().unwrap().clone()
        }
    }

    struct TrackedAdapter {
        tracker: LiveTracker,
    }

    #[async_trait::async_trait]
    impl Adapter for TrackedAdapter {
        fn id(&self) -> &'static str {
            "stub"
        }
        async fn start(&self, mut ctx: AdapterCtx) -> anyhow::Result<()> {
            {
                let mut live = self.tracker.live.lock().unwrap();
                *live += 1;
                let mut peak = self.tracker.peak.lock().unwrap();
                *peak = (*peak).max(*live);
            }
            // Stands in for a session subprocess whose lifetime is bound to the
            // adapter token, the way `opencode serve` and `codex app-server` are.
            *self.tracker.sessions.lock().unwrap() += 1;
            loop {
                tokio::select! {
                    () = ctx.shutdown.cancelled() => break,
                    edge = ctx.connected.recv() => {
                        if edge.is_ok() {
                            *self.tracker.connects.lock().unwrap() += 1;
                        }
                    }
                    Some(command) = ctx.commands.recv() => {
                        self.tracker.commands.lock().unwrap().push(command.kind_name());
                    }
                }
            }
            *self.tracker.sessions.lock().unwrap() -= 1;
            *self.tracker.live.lock().unwrap() -= 1;
            Ok(())
        }
    }

    struct TrackedFactory {
        tracker: LiveTracker,
    }

    impl AdapterFactory for TrackedFactory {
        fn id(&self) -> &'static str {
            "stub"
        }
        fn build(&self, _config: serde_json::Value) -> Box<dyn Adapter> {
            *self.tracker.builds.lock().unwrap() += 1;
            Box::new(TrackedAdapter { tracker: self.tracker.clone() })
        }
    }

    async fn wait_until(mut cond: impl FnMut() -> bool) {
        for _ in 0..1000 {
            if cond() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("condition never held");
    }

    fn tracked() -> (Supervisor, LiveTracker) {
        let tracker = LiveTracker::default();
        let supervisor = Supervisor::new(
            ServerClient::new("http://localhost"),
            "machine-key".to_string(),
            vec![Box::new(TrackedFactory { tracker: tracker.clone() })],
        );
        (supervisor, tracker)
    }

    /// Accept one WS connection, send a `Reconcile` for the stub adapter, then
    /// close — the server-rollout shape of a disconnect.
    async fn serve_one_reconcile(listener: &tokio::net::TcpListener) {
        serve_and_close(listener, &[]).await;
    }

    async fn serve_and_close(listener: &tokio::net::TcpListener, after: &[serde_json::Value]) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;

        let (sock, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
        let reconcile = serde_json::json!({
            "type": "reconcile",
            "adapters": [{ "adapter_id": "stub", "config": { "mode": "bg" }, "enabled": true }],
            "secret_scrub": [],
        });
        for frame in std::iter::once(&reconcile).chain(after) {
            ws.send(Message::Text(frame.to_string().into())).await.unwrap();
        }
        ws.close(None).await.unwrap();
    }

    #[tokio::test]
    async fn reconnect_keeps_adapters_and_their_live_sessions_running() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let tracker = LiveTracker::default();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![Box::new(TrackedFactory { tracker: tracker.clone() })],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        let server = tokio::spawn(async move {
            serve_one_reconcile(&listener).await;
            listener
        });
        supervisor
            .run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx)
            .await
            .unwrap();
        let listener = server.await.unwrap();
        let token = running.get("stub").expect("adapter running").shutdown.clone();
        wait_until(|| tracker.sessions() == 1).await;

        assert!(!token.is_cancelled(), "a WS disconnect must not cancel a live adapter");
        assert_eq!(tracker.sessions(), 1, "a WS disconnect must not kill a live session");
        assert!(!shutdown.is_cancelled());

        let server = tokio::spawn(async move { serve_one_reconcile(&listener).await });
        supervisor
            .run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx)
            .await
            .unwrap();
        server.await.unwrap();

        let after = running.get("stub").expect("adapter still running").shutdown.clone();
        assert!(!after.is_cancelled(), "the reconnect must not cancel the adapter");
        assert_eq!(tracker.sessions(), 1, "the live session must survive the reconnect");
        assert_eq!(tracker.builds(), 1, "a reconnect with unchanged config must not rebuild");
        assert_eq!(tracker.peak(), 1, "only one instance may own codex-offsets.json at a time");

        super::stop_adapters(&mut running).await;
        assert!(after.is_cancelled());
        assert_eq!(tracker.sessions(), 0, "daemon shutdown must stop the session");
        assert!(running.is_empty());
    }

    #[tokio::test]
    async fn every_connect_signals_the_adapter_including_the_first() {
        let mut listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let tracker = LiveTracker::default();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![Box::new(TrackedFactory { tracker: tracker.clone() })],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        for expected in 1..=3 {
            let server = tokio::spawn(async move {
                serve_one_reconcile(&listener).await;
                listener
            });
            supervisor
                .run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx)
                .await
                .unwrap();
            listener = server.await.unwrap();
            wait_until(|| tracker.connects() == expected).await;
        }
        assert_eq!(tracker.builds(), 1, "three connects, one adapter build");
        assert_eq!(tracker.connects(), 3, "one signal per connection, no more");
    }

    #[tokio::test]
    async fn a_connection_that_drops_during_the_hold_still_serves_what_it_held() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let tracker = LiveTracker::default();
        let supervisor = Supervisor::new(
            ServerClient::new(format!("http://{addr}")),
            "machine-key".to_string(),
            vec![Box::new(TrackedFactory { tracker: tracker.clone() })],
        );
        let shutdown = CancellationToken::new();
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        let resume = serde_json::json!({
            "type": "command", "adapter_id": "stub",
            "command": { "kind": "resume", "local_id": "s" }
        });
        let server = tokio::spawn(async move { serve_and_close(&listener, &[resume]).await });
        supervisor
            .run_once(shutdown.clone(), &mut running, &event_tx, &mut event_rx)
            .await
            .unwrap();
        server.await.unwrap();
        wait_until(|| tracker.connects() == 1).await;
        wait_until(|| tracker.commands() == ["resume"]).await;
        super::stop_adapters(&mut running).await;
    }

    #[tokio::test]
    async fn dropping_a_running_adapter_cancels_it() {
        let (supervisor, tracker) = tracked();
        let shutdown = CancellationToken::new();
        let (event_tx, _event_rx) = mpsc::channel(8);
        let mut running: std::collections::HashMap<String, AdapterRunning> =
            std::collections::HashMap::new();

        supervisor.reconcile(vec![cfg("bg")], &mut running, &event_tx, &shutdown);
        let token = running.get("stub").expect("adapter running").shutdown.clone();
        wait_until(|| tracker.live() == 1).await;

        drop(running);
        assert!(token.is_cancelled(), "dropping the map must cancel, not orphan, the adapter");
        wait_until(|| tracker.live() == 0).await;
    }

    #[test]
    fn mid_chat_staging_accepts_every_harness_and_refuses_unknown() {
        use base64::Engine;
        let file = cctui_proto::adapter::BootstrapFile {
            name: "note.txt".into(),
            content_b64: base64::engine::general_purpose::STANDARD.encode(b"hi"),
            blob: None,
        };
        for adapter in cctui_proto::adapter::KNOWN_ADAPTERS {
            let local_id = format!("test-{}", uuid::Uuid::new_v4());
            let up = super::stage_files_result(
                uuid::Uuid::new_v4(),
                adapter,
                &local_id,
                std::slice::from_ref(&file),
            );
            let DaemonFrameUp::StageFilesResult { ok, paths, .. } = up else { panic!() };
            assert!(ok, "{adapter}");
            assert_eq!(paths.len(), 1, "{adapter}");
            let _ = std::fs::remove_dir_all(crate::adapters::uploads::session_dir(&local_id));
        }
        let up = super::stage_files_result(uuid::Uuid::new_v4(), "kilo", "test-x", &[file]);
        let DaemonFrameUp::StageFilesResult { ok, .. } = up else { panic!() };
        assert!(!ok, "an adapter outside the harness table stages nothing");
    }

    #[tokio::test]
    async fn send_reply_on_a_full_channel_does_not_block_and_still_delivers() {
        let (tx, mut rx) = mpsc::channel::<DaemonFrameUp>(1);
        let reply = |request_id| DaemonFrameUp::StageFilesResult {
            request_id,
            ok: true,
            paths: Vec::new(),
            error: None,
        };
        let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        super::send_reply(&tx, reply(first));
        super::send_reply(&tx, reply(second));
        for expected in [first, second] {
            let got = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let DaemonFrameUp::StageFilesResult { request_id, .. } = got else { panic!() };
            assert_eq!(request_id, expected);
        }
    }
}
