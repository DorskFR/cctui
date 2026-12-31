use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::WebSocket;
use axum::extract::{State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response;
use axum::response::IntoResponse;
use cctui_proto::adapter::AdapterEvent;
use cctui_proto::chunk::Reassembler;
use cctui_proto::ws::{DaemonFrameDown, DaemonFrameUp};
use cctui_server_kernel::auth::{Keepalive, SocketCredential};
use futures_util::StreamExt;
use futures_util::stream::SplitStream;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::bumps::Bumps;
use super::conn_limit::{ConnGuard, DAEMON_CONNS};
use super::daemon_lost::{PENDING_DAEMON_LOST, schedule_daemon_lost};
use super::decode::{MAX_TRANSFER_BYTES, STALE_TRANSFER};
use super::frames::process_frame;
use super::ingest::{Ingest, RETRY_DELAYS, ingest_run, is_outage, lost_to_outage, retrying};
use super::ownership::{SessionOwners, announced, claim_announced, try_admit};
use super::reconcile::{load_reconcile, load_resume_marks, load_scrub_config};
use crate::context::SessionsContext;
pub use crate::targets::daemon::transport::*;

const BUMP_FLUSH: Duration = Duration::from_secs(1);

/// Interrupts are coalesced upstream and drained first, so a handful is plenty.
const PRIORITY_CAPACITY: usize = 16;

/// Starts that ask at the same moment whether the daemon is there.
const PINGS_CAPACITY: usize = 16;

// ---- /api/v1/daemon/ws ----

#[tracing::instrument(target = "otel", skip_all)]
pub async fn ws<S: SessionsContext>(
    ws: WebSocketUpgrade,
    State(state): State<S>,
    headers: axum::http::HeaderMap,
) -> Result<response::Response, StatusCode> {
    let token = bearer_token(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let principal =
        state.auth_config().validate_principal(&token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let credential = SocketCredential::new(state.auth_config().clone(), token, &principal.ctx);
    let (ctx, bound) = (principal.ctx, principal.bound);
    let Some(machine_id) = ctx.machine_id else {
        return Err(StatusCode::FORBIDDEN);
    };
    let user_id = ctx.user_id;
    let cap = state.config().max_daemon_ws_conns;
    let shared = dispatch_machine(&state, machine_id).await;
    let guard = if shared {
        Some(ConnGuard::exempt())
    } else {
        DAEMON_CONNS.acquire(ctx.key_id, cap, std::time::Instant::now())
    };
    let Some(guard) = guard else {
        tracing::warn!(
            %machine_id,
            cap,
            "daemon WS refused: machine already holds the maximum concurrent connections",
        );
        return Err(StatusCode::TOO_MANY_REQUESTS);
    };
    Ok(ws
        .on_upgrade(move |socket| {
            let identity = Identity { machine_id, user_id, bound };
            handle(socket, state, identity, shared, guard, credential)
        })
        .into_response())
}

/// Every dispatched worker pod authenticates against the user's single
/// `dispatch` machine, so a whole fleet shares one machine id and — on the
/// pre-ephemeral-key path — one key. A per-key cap would refuse them, so they
/// stay uncapped; the dispatcher bounds how many pods exist.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
async fn dispatch_machine<S: SessionsContext>(state: &S, machine_id: Uuid) -> bool {
    sqlx::query_scalar::<_, String>("SELECT kind FROM machines WHERE id = $1")
        .bind(machine_id)
        .fetch_optional(state.pool())
        .await
        .ok()
        .flatten()
        .is_some_and(|kind| kind == "dispatch")
}

/// Who a daemon connection authenticated as. `bound` is the session a
/// dispatched worker's key is confined to.
struct Identity {
    machine_id: Uuid,
    user_id: Uuid,
    bound: Option<String>,
}

async fn handle<S: SessionsContext>(
    socket: WebSocket,
    state: S,
    identity: Identity,
    shared: bool,
    guard: ConnGuard,
    credential: SocketCredential,
) {
    let machine_id = identity.machine_id;
    let (keepalive, lapse) = Keepalive::new(DAEMON_KEEPALIVE, credential);
    let (sink, mut stream) = socket.split();
    let (tx, rx) = mpsc::channel::<DaemonFrameDown>(64);
    let (priority_tx, priority_rx) = mpsc::channel::<DaemonFrameDown>(PRIORITY_CAPACITY);
    let (pings_tx, pings_rx) = mpsc::channel(PINGS_CAPACITY);
    let mut conn = Conn::new(state, identity, shared);
    conn.state.bus().register_daemon_pings(conn.id, pings_tx);
    conn.register(&tx, priority_tx).await;
    if !send_initial_frames(&conn.state, machine_id, &tx).await {
        tracing::warn!(%machine_id, "daemon WS closed: its settings could not be loaded");
        conn.close(&tx).await;
        return;
    }
    if !shared {
        crate::inbox::deliver::wake_machine(&conn.state, machine_id);
        crate::owed_stops::machine_back(conn.state.pool(), machine_id).await;
    }
    let mut outbound = tokio::spawn(outbound_pump(sink, rx, priority_rx, pings_rx, keepalive));
    let flusher = spawn_bump_flusher(&conn.bumps, conn.state.pool(), conn.state.bus());
    let read = conn.read_loop(&mut stream, &tx);
    match until_ended(read, &mut outbound, guard.evicted(), lapse.wait()).await {
        Ended::Reader => {}
        Ended::Outbound => {
            tracing::warn!(%machine_id, "daemon WS closed: its outbound socket stopped");
        }
        Ended::Displaced => {
            tracing::warn!(
                %machine_id,
                "daemon WS displaced by a newer connection from the same machine",
            );
        }
        Ended::Lapsed => {
            tracing::warn!(%machine_id, "daemon WS closed: its key was revoked or changed");
        }
    }
    conn.close(&tx).await;
    outbound.abort();
    flusher.abort();
    conn.bumps.flush_reviving(conn.state.pool(), conn.state.bus()).await;
}

#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Reader,
    Outbound,
    Displaced,
    Lapsed,
}

async fn until_ended(
    read: impl Future<Output = ()>,
    outbound: &mut tokio::task::JoinHandle<()>,
    displaced: impl Future<Output = ()>,
    lapsed: impl Future<Output = ()>,
) -> Ended {
    tokio::select! {
        () = read => Ended::Reader,
        _ = outbound => Ended::Outbound,
        () = displaced => Ended::Displaced,
        () = lapsed => Ended::Lapsed,
    }
}

/// One daemon WS connection.
struct Conn<S: SessionsContext> {
    state: S,
    machine_id: Uuid,
    user_id: Uuid,
    /// This connection's own routing address. The machine id groups the
    /// dispatched pods; only this distinguishes them.
    id: Uuid,
    /// The machine id is the user's `dispatch` machine, which every dispatched
    /// worker pod authenticates as.
    shared: bool,
    /// Sessions this connection announced. Several daemons can share one
    /// machine id (every dispatched worker pod authenticates as the user's
    /// `dispatch` machine), so the close path may only end these, never the
    /// machine's whole roster.
    announced: Arc<Mutex<HashSet<String>>>,
    owners: SessionOwners,
    bumps: Arc<Bumps>,
}

impl<S: SessionsContext> Conn<S> {
    fn new(state: S, Identity { machine_id, user_id, bound }: Identity, shared: bool) -> Self {
        Self {
            state,
            machine_id,
            user_id,
            id: Uuid::new_v4(),
            shared,
            announced: Arc::default(),
            owners: SessionOwners::new(machine_id, user_id).bound_to(bound),
            bumps: Arc::new(Bumps::default()),
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn register(
        &self,
        tx: &mpsc::Sender<DaemonFrameDown>,
        priority_tx: mpsc::Sender<DaemonFrameDown>,
    ) {
        let (state, machine_id) = (&self.state, self.machine_id);
        // Register the daemon for command fan-out with the bus. If a
        // stale entry exists, overwrite it (newest connection wins).
        // A replacement or downgraded daemon must advertise support again.
        state.auth_recovery_daemons().remove(&machine_id);
        // Several daemons share that machine, and each says it at once.
        if !self.shared {
            super::heartbeat::record_blob_fetch(state.pool(), machine_id, None).await;
        }
        if self.shared {
            state.bus().register_daemon(machine_id, self.id, tx.clone());
        } else {
            state.bus().register_exclusive_daemon(machine_id, self.id, tx.clone());
        }
        state.bus().register_daemon_priority(self.id, priority_tx);
        if !self.shared {
            PENDING_DAEMON_LOST.cancel_machine(machine_id);
        }
        // Replica-aware presence: record this pod as the WS owner so a
        // peer replica can forward daemon-targeted requests here.
        state
            .register_conn(cctui_server_kernel::extras_types::Kind::Daemon, machine_id, self.id)
            .await;
        report_connect_flap(state, machine_id, self.user_id).await;
        crate::events::record(
            state,
            crate::events::Event::new(
                crate::events::kind::MACHINE_DAEMON_CONNECTED,
                crate::events::Actor::Daemon,
            )
            .machine(machine_id)
            .user(self.user_id)
            .detail(serde_json::json!({ "connection_id": self.id })),
        );
    }

    async fn read_loop(
        &mut self,
        stream: &mut SplitStream<WebSocket>,
        tx: &mpsc::Sender<DaemonFrameDown>,
    ) {
        let mut reader =
            InboundReader::new(stream, DAEMON_READ_TIMEOUT, DAEMON_LIVENESS_CHECK).await;
        let mut reasm = Reassembler::new(MAX_TRANSFER_BYTES);
        loop {
            reasm.evict_older_than(STALE_TRANSFER);
            let inbound = match reader.next().await {
                data @ (Inbound::Data(_) | Inbound::Binary(_)) => data,
                Inbound::Pong(ping) => {
                    if !self.state.bus().resolve_pong(ping) {
                        self.wake_queued();
                    }
                    continue;
                }
                Inbound::Skip => continue,
                Inbound::Done => break,
                Inbound::Idle => {
                    note_idle_eviction(&self.state, self.machine_id);
                    break;
                }
            };
            let Some(frame) = decode_inbound(inbound) else { continue };
            match leaves_of(frame, &mut reasm, tx).await {
                Leaves::Frames(leaves) => {
                    if !self.ingest_leaves(leaves).await {
                        break;
                    }
                }
                Leaves::Dropped => {}
                Leaves::Closed => break,
            }
        }
    }

    /// The daemon can take the starts that wait for it.
    fn wake_queued(&self) {
        if !self.shared {
            crate::inbox::deliver::wake_machine(&self.state, self.machine_id);
        }
    }

    /// `false` when an outage of the database lost something the daemon can send
    /// again. The connection then ends before a later transcript mark is stored:
    /// on the next one the daemon resumes from the last stored mark.
    async fn ingest_leaves(&mut self, leaves: Vec<DaemonFrameUp>) -> bool {
        let (machine_id, user_id) = (self.machine_id, self.user_id);
        let mut run: Vec<Ingest> = Vec::new();
        for frame in leaves {
            if let Some((local_id, anchors)) = announced(&frame) {
                self.owners.adopt(self.state.pool(), local_id, &anchors).await;
            }
            if let Some(local_id) = session_scope(&frame) {
                match admitted(&mut self.owners, self.state.pool(), local_id).await {
                    Some(true) => {}
                    Some(false) => continue,
                    None => return false,
                }
            }
            if !takes_preview(
                &mut self.owners,
                self.state.pool(),
                self.state.bus(),
                self.id,
                &frame,
            )
            .await
            {
                continue;
            }
            let frame = match Ingest::take(frame) {
                Ok(ingest) => {
                    run.push(ingest);
                    continue;
                }
                Err(frame) => *frame,
            };
            if !ingest_run(&self.state, &self.bumps, machine_id, user_id, &mut run).await
                || !self.handle_frame(frame).await
            {
                return false;
            }
        }
        ingest_run(&self.state, &self.bumps, machine_id, user_id, &mut run).await
    }

    /// One frame that is not a held-back event; `false` as in
    /// [`Self::ingest_leaves`].
    async fn handle_frame(&mut self, frame: DaemonFrameUp) -> bool {
        let (state, conn_id) = (&self.state, self.id);
        if matches!(&frame, DaemonFrameUp::Heartbeat { start_repeats: Some(true), .. })
            && state.bus().note_knows_repeats(conn_id)
        {
            self.wake_queued();
        }
        if matches!(&frame, DaemonFrameUp::Heartbeat { bound_permission_requests: Some(true), .. })
        {
            state.bus().note_bound_permission_requests(conn_id);
        }
        let announce = announced_session(&frame).map(str::to_owned);
        if let Some(local_id) = &announce {
            state.bus().bind_session_conn(local_id, conn_id);
        }
        let trace = frame_trace(&frame);
        let usage =
            matches!(&frame, DaemonFrameUp::Event { event: AdapterEvent::TokenUsage { .. }, .. });
        if let Err(err) =
            process_frame(state, &self.bumps, self.machine_id, self.user_id, frame).await
        {
            tracing::warn!(%err, %trace, "process_frame error");
            if usage && lost_to_outage(&err) {
                return false;
            }
        }
        if let Some(local_id) = announce
            && claim_announced(&mut self.owners, state.pool(), state.bus(), conn_id, &local_id)
                .await
        {
            // First announcement only: these frames repeat constantly and
            // the presence row is a DB upsert.
            let first = self.announced.lock().is_ok_and(|mut set| set.insert(local_id.clone()));
            if first {
                PENDING_DAEMON_LOST.announced(&local_id);
            }
            if first && let Ok(session) = Uuid::parse_str(&local_id) {
                let kind = cctui_server_kernel::extras_types::Kind::Session;
                state.register_conn(kind, session, conn_id).await;
            }
        }
        true
    }

    /// Cleanup. Only drop the entry if it is STILL OURS. During a reconnect
    /// race the daemon's new connection may have already overwritten the bus
    /// registry with its own `tx` ("newest wins" in [`Conn::register`]); an
    /// unconditional remove would delete that live channel, so every command
    /// would silently fail `NoDaemon` while events kept flowing (they go through
    /// `process_frame`, which never touches the connection registry). The
    /// bus's `unregister_daemon` applies the same-channel guard. The
    /// presence row mirrors it, with its own pod guard for the cross-pod twin
    /// of the same race.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn close(&self, tx: &mpsc::Sender<DaemonFrameDown>) {
        let (state, machine_id) = (&self.state, self.machine_id);
        let sessions: Vec<String> =
            self.announced.lock().map(|mut set| set.drain().collect()).unwrap_or_default();
        // Session rows belong to THIS connection, so they go whether or not the
        // machine entry was still ours.
        for session in sessions.iter().filter_map(|s| Uuid::parse_str(s).ok()) {
            let kind = cctui_server_kernel::extras_types::Kind::Session;
            state.unregister_conn(kind, session, self.id).await;
        }
        // Detach, don't close: a rolling restart reconnects the daemon (maybe
        // on another pod) and it re-announces these previews by id. Those of a
        // session it brought back on a newer connection are already served there.
        for session in &sessions {
            if !on_another_conn(state.bus(), machine_id, session, self.id) {
                state.preview_detach_session(session).await;
            }
        }
        state.preview_drop_streams_of(self.id);
        let newest = state.bus().unregister_daemon(machine_id, self.id, tx);
        if newest {
            state.auth_recovery_daemons().remove(&machine_id);
            state.preview_detach_machine(machine_id).await;
            let kind = cctui_server_kernel::extras_types::Kind::Daemon;
            state.unregister_conn(kind, machine_id, self.id).await;
            crate::events::record(
                state,
                crate::events::Event::new(
                    crate::events::kind::MACHINE_DAEMON_DISCONNECTED,
                    crate::events::Actor::Daemon,
                )
                .severity(crate::events::Severity::Warn)
                .machine(machine_id)
                .user(self.user_id)
                .detail(serde_json::json!({
                    "connection_id": self.id,
                    "announced_sessions": sessions.len(),
                })),
            );
        } else if let Some(survivor) = state.bus().machine_conn(machine_id) {
            let kind = cctui_server_kernel::extras_types::Kind::Daemon;
            state.hand_off_conn(kind, machine_id, self.id, survivor);
        }
        // A shared machine's other connections are siblings, not this daemon's
        // replacement, so its sessions are still owed a mark.
        if newest || self.shared {
            schedule_daemon_lost(state, machine_id, self.id, self.shared, sessions);
        }
    }
}

/// Whether `conn` may act on the session of a preview frame; true for any other
/// frame. A port opened for a session of its own makes it the session's connection.
async fn takes_preview(
    owners: &mut SessionOwners,
    pool: &sqlx::PgPool,
    bus: &crate::bus::Bus,
    conn: Uuid,
    frame: &DaemonFrameUp,
) -> bool {
    let Some(local_id) = preview_session(frame) else { return true };
    if !owners.reaches(pool, local_id).await {
        return false;
    }
    if matches!(frame, DaemonFrameUp::PreviewOpen { .. }) {
        claim_announced(owners, pool, bus, conn, local_id).await;
    }
    true
}

/// Whether a connection of `machine` other than `conn` has `session` by now.
fn on_another_conn(bus: &crate::bus::Bus, machine: Uuid, session: &str, conn: Uuid) -> bool {
    bus.session_conn(machine, session).is_some_and(|holder| holder != conn)
}

/// The session a preview frame opens or closes a port for.
fn preview_session(frame: &DaemonFrameUp) -> Option<&str> {
    match frame {
        DaemonFrameUp::PreviewOpen { session_id, .. }
        | DaemonFrameUp::PreviewClose { session_id, .. } => Some(session_id),
        _ => None,
    }
}

/// Every flapping connect re-emits under one collapse key: flaps from all replicas land
/// on one notice, and repeats update it instead of pinging again.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id, machine_id = %machine_id))]
async fn report_connect_flap<S: SessionsContext>(state: &S, machine_id: Uuid, user_id: Uuid) {
    let Some(flap) = state.connect_tracker().record(machine_id) else {
        return;
    };
    let window_mins = crate::bandwidth_watch::CONNECT_FLAP_WINDOW.as_secs() / 60;
    tracing::error!(
        %machine_id,
        connects = flap.connects,
        window_mins,
        "daemon WS crashloop suspected — machine reconnecting rapidly",
    );
    let name: String =
        sqlx::query_scalar("SELECT COALESCE(display_name, name) FROM machines WHERE id = $1")
            .bind(machine_id)
            .fetch_optional(state.pool())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| machine_id.to_string());
    let connects = flap.connects;
    state.emit_detached(Some(user_id), move |owner| {
        cctui_server_kernel::notify_types::NewNotification {
            severity: "high",
            tags: Some("rotating_light".to_owned()),
            machine_id: Some(machine_id),
            collapse_key: Some(format!("crashloop:{machine_id}")),
            body: Some(format!(
                "machine {name} ({machine_id}) opened {connects} daemon WS connections \
                 in the last {window_mins} minutes — its daemon is likely crashlooping",
            )),
            ..cctui_server_kernel::notify_types::NewNotification::new(
                owner,
                cctui_server_kernel::notify_types::kind::SYSTEM_ALERT,
                format!("Daemon crashloop: {name}"),
            )
        }
    });
}

/// Whether a frame of `local_id` may be processed; `None` when an outage of the
/// database outlasts the retries, so that nobody can tell.
async fn admitted(owners: &mut SessionOwners, pool: &sqlx::PgPool, local_id: &str) -> Option<bool> {
    let mut answer = try_admit(owners, pool, local_id).await;
    for delay in RETRY_DELAYS {
        if !answer.as_ref().is_err_and(is_outage) {
            break;
        }
        tokio::time::sleep(delay).await;
        answer = try_admit(owners, pool, local_id).await;
    }
    match answer {
        Ok(admitted) => Some(admitted),
        Err(err) => {
            tracing::warn!(%err, %local_id, "session ownership lookup failed; frame not taken");
            (!is_outage(&err)).then_some(false)
        }
    }
}

/// Tell a new connection what is switched off, its adapters, the masking and
/// where its transcripts stand.
///
/// `false` when one of them cannot be loaded. The connection must end then: a
/// daemon that hears nothing would send on without masking, or without the rows
/// the server is missing.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn send_initial_frames<S: SessionsContext>(
    state: &S,
    machine_id: Uuid,
    tx: &mpsc::Sender<DaemonFrameDown>,
) -> bool {
    // Ahead of Reconcile: the daemon must know what is off before any launch.
    if tx.send(features_frame(state.config().features)).await.is_err() {
        tracing::warn!("daemon tx closed before features");
    }
    let adapters = match retrying(|| load_reconcile(state, machine_id)).await {
        Ok(adapters) => adapters,
        Err(err) => {
            tracing::error!(%err, "load_reconcile failed");
            return false;
        }
    };
    let secret_scrub = match retrying(|| load_scrub_config(state, machine_id)).await {
        Ok(secret_scrub) => secret_scrub,
        Err(err) => {
            tracing::error!(%err, "load_scrub_config failed");
            return false;
        }
    };
    if tx.send(DaemonFrameDown::Reconcile { adapters, secret_scrub }).await.is_err() {
        tracing::warn!("daemon tx closed before reconcile");
    }

    for app in state.bus().lending().at_machine(machine_id) {
        if tx.send(app.ticket()).await.is_err() {
            tracing::warn!("daemon tx closed before a loan");
        }
    }

    // Resume marks must follow Reconcile: the daemon needs its adapters live to
    // route the marks to before it can clamp their tail cursors.
    match retrying(|| load_resume_marks(state, machine_id)).await {
        Ok(session_marks) if !session_marks.is_empty() => {
            let frame = DaemonFrameDown::ResumeMarks { session_marks, archived: Vec::new() };
            if tx.send(frame).await.is_err() {
                tracing::warn!("daemon tx closed before resume marks");
            }
        }
        Ok(_) => {}
        Err(err) => {
            tracing::error!(%err, "load_resume_marks failed");
            return false;
        }
    }
    true
}

fn features_frame(features: cctui_proto::features::FeatureSet) -> DaemonFrameDown {
    DaemonFrameDown::Features { off: features.disabled().map(|f| f.name().to_owned()).collect() }
}

fn spawn_bump_flusher(
    bumps: &Arc<Bumps>,
    pool: &sqlx::PgPool,
    bus: &crate::bus::Bus,
) -> tokio::task::JoinHandle<()> {
    let (bumps, pool, bus) = (Arc::clone(bumps), pool.clone(), bus.clone());
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(BUMP_FLUSH);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            bumps.flush_reviving(&pool, &bus).await;
        }
    })
}

fn note_idle_eviction<S: SessionsContext>(state: &S, machine_id: Uuid) {
    tracing::warn!(%machine_id, "daemon WS idle past read timeout — evicting");
    let count = state.eviction_tracker().record(machine_id);
    if count >= crate::bandwidth_watch::EVICTION_THRESHOLD {
        tracing::error!(
            %machine_id,
            evictions = count,
            window_mins = crate::bandwidth_watch::EVICTION_WINDOW.as_secs() / 60,
            "daemon WS eviction loop — machine evicted repeatedly; \
             suspected re-upload/re-connect loop",
        );
    }
}

#[cfg(test)]
mod tests {
    use cctui_proto::features::{Feature, FeatureSet};
    use cctui_proto::ws::DaemonFrameDown;

    fn off_of(features: FeatureSet) -> Vec<String> {
        match super::features_frame(features) {
            DaemonFrameDown::Features { off } => off,
            other => panic!("expected Features, got {other:?}"),
        }
    }

    #[test]
    fn the_features_frame_names_exactly_the_switched_off_features() {
        assert!(off_of(FeatureSet::all()).is_empty());
        let core = off_of(FeatureSet::none());
        assert_eq!(core.len(), Feature::ALL.len());
        assert!(core.iter().any(|f| f == "files"));
        let set = FeatureSet::all().without(Feature::Rooms).without(Feature::Voice);
        assert_eq!(off_of(set), ["rooms", "voice"]);
    }

    #[tokio::test]
    async fn an_outage_leaves_open_whose_session_it_is() {
        use uuid::Uuid;
        let pool = cctui_server_kernel::test_support::unreachable_pool();
        let mut owners = super::SessionOwners::new(Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(super::admitted(&mut owners, &pool, "s").await, None);
    }

    #[tokio::test]
    async fn a_dead_connection_gives_up_only_the_sessions_no_newer_one_has() {
        use super::on_another_conn;
        use uuid::Uuid;

        let bus = crate::bus::Bus::new(Box::new(crate::bus::NoopTransport));
        let (machine, old, new) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (old_tx, _old_rx) = tokio::sync::mpsc::channel(1);
        let (new_tx, _new_rx) = tokio::sync::mpsc::channel(1);
        bus.register_exclusive_daemon(machine, old, old_tx);
        bus.bind_session_conn("back", old);
        bus.bind_session_conn("gone", old);
        assert!(!on_another_conn(&bus, machine, "back", old));

        bus.register_exclusive_daemon(machine, new, new_tx);
        bus.bind_session_conn("back", new);
        assert!(on_another_conn(&bus, machine, "back", old));
        assert!(!on_another_conn(&bus, machine, "gone", old));
        assert!(!on_another_conn(&bus, machine, "never announced", old));
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_ends_when_its_socket_stops_taking_writes() {
        use super::{DAEMON_KEEPALIVE, DAEMON_WRITE_TIMEOUT, Ended, outbound_pump, until_ended};
        use axum::extract::ws::Message;
        use std::future::pending;

        let socket =
            Box::pin(futures_util::sink::unfold((), |(), _: Message| pending::<Result<(), ()>>()));
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (_priority_tx, priority_rx) = tokio::sync::mpsc::channel(4);
        let (_pings_tx, pings_rx) = tokio::sync::mpsc::channel(4);
        tx.try_send(DaemonFrameDown::Features { off: Vec::new() }).unwrap();
        let (keepalive, _lapse) = cctui_server_kernel::auth::Keepalive::new(
            DAEMON_KEEPALIVE,
            cctui_server_kernel::auth::AlwaysHolds,
        );
        let mut outbound =
            tokio::spawn(outbound_pump(socket, rx, priority_rx, pings_rx, keepalive));

        let ended = tokio::time::timeout(
            DAEMON_WRITE_TIMEOUT * 2,
            until_ended(pending(), &mut outbound, pending(), pending()),
        )
        .await
        .expect("a connection whose socket stopped taking writes must end");
        assert_eq!(ended, Ended::Outbound);
        assert!(tx.is_closed(), "the bus can no longer queue on the dead connection");
    }
}
