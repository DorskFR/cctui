//! Dial-out WS run loop.
//!
//! Connect out to `/api/v1/dispatcher/ws`, send `Hello` + periodic `Heartbeat`,
//! and handle `Dispatch`/`Status`/`Cancel` frames by driving a [`Dispatcher`].
//! Reconnect backoff + half-open detection follow the daemon's pattern so a
//! NAT'd dispatcher recovers the same way.

use std::sync::Arc;
use std::time::Duration;

use cctui_proto::backoff::Backoff;
use cctui_proto::ws::{DISPATCHER_FEATURE_DEDUP_CHECK, DispatcherFrameDown, DispatcherFrameUp};
use futures_util::{Sink, SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_util::sync::CancellationToken;

use crate::client::ServerClient;
use crate::dispatcher::{Dispatcher, HandleState};

const PING_INTERVAL: Duration = Duration::from_secs(20);
const LIVENESS_TIMEOUT: Duration = Duration::from_mins(1);

pub struct Runner<D: Dispatcher> {
    client: ServerClient,
    /// Read on every connection attempt, so a rotated key is used on the next
    /// reconnect.
    key: cctui_secrets::Secret,
    spawner: Arc<D>,
    /// Replies outlive the connection their frame came in on: one still
    /// queued when it closes goes out on the next.
    replies_tx: mpsc::UnboundedSender<DispatcherFrameUp>,
    replies: tokio::sync::Mutex<mpsc::UnboundedReceiver<DispatcherFrameUp>>,
}

impl<D: Dispatcher + 'static> Runner<D> {
    #[must_use]
    pub fn new(client: ServerClient, key: cctui_secrets::Secret, spawner: D) -> Self {
        let (replies_tx, replies) = mpsc::unbounded_channel();
        Self {
            client,
            key,
            spawner: Arc::new(spawner),
            replies_tx,
            replies: tokio::sync::Mutex::new(replies),
        }
    }

    /// Connect/reconnect until `shutdown` fires.
    pub async fn run(self, shutdown: CancellationToken) {
        let mut backoff = Backoff::reconnect();
        loop {
            if shutdown.is_cancelled() {
                return;
            }
            match self.run_once(shutdown.clone()).await {
                Ok(()) => {
                    tracing::info!("dispatcher WS closed cleanly, reconnecting");
                    backoff.reset();
                }
                Err(err) => {
                    let attempt = backoff.attempt();
                    tracing::warn!(%err, attempt, "dispatcher connection failed; retry in ~{:?}", backoff.peek());
                    if !backoff.sleep(&shutdown).await {
                        return;
                    }
                }
            }
        }
    }

    /// Each frame runs on its own task, so a slow dispatch never holds back
    /// the frames behind it; a task outlives a dropped connection, and its
    /// dispatch reply goes out on the next one.
    async fn run_once(&self, shutdown: CancellationToken) -> anyhow::Result<()> {
        let request = self.client.dispatcher_ws_request(&self.key.get())?;
        tracing::info!("connecting to dispatcher WS");
        let (ws, _) = tokio_tungstenite::connect_async(request).await?;
        let (mut sink, mut stream) = ws.split();

        let hello = DispatcherFrameUp::Hello {
            kind: self.spawner.kind().to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        send_frame(&mut sink, &hello).await?;
        if self.spawner.supports_dedup_check() {
            let features = vec![DISPATCHER_FEATURE_DEDUP_CHECK.to_owned()];
            send_frame(&mut sink, &DispatcherFrameUp::Capabilities { features }).await?;
        }

        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ping.tick().await;
        let mut last_rx = tokio::time::Instant::now();
        let mut replies = self.replies.lock().await;
        let (alive, mut in_flight) = mpsc::channel::<()>(1);

        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    drop(alive);
                    loop {
                        tokio::select! {
                            biased;
                            Some(up) = replies.recv() => self.send_or_keep(&mut sink, up).await?,
                            None = in_flight.recv() => break,
                        }
                    }
                    while let Ok(up) = replies.try_recv() {
                        self.send_or_keep(&mut sink, up).await?;
                    }
                    let _ = sink.send(Message::Close(None)).await;
                    return Ok(());
                }
                Some(up) = replies.recv() => self.send_or_keep(&mut sink, up).await?,
                msg = stream.next() => {
                    let Some(msg) = msg else { return Ok(()); };
                    let msg = msg?;
                    last_rx = tokio::time::Instant::now();
                    if let Some(frame) = parse_frame(msg) {
                        let spawner = Arc::clone(&self.spawner);
                        let tx = self.replies_tx.clone();
                        let alive = alive.clone();
                        tokio::spawn(async move {
                            let _ = tx.send(handle_frame(spawner.as_ref(), frame).await);
                            drop(alive);
                        });
                    }
                }
                _ = ping.tick() => {
                    if last_rx.elapsed() > LIVENESS_TIMEOUT {
                        anyhow::bail!(
                            "no server traffic for {}s — WS half-open, reconnecting",
                            last_rx.elapsed().as_secs()
                        );
                    }
                    sink.send(Message::Ping(Vec::new().into())).await?;
                    let hb = DispatcherFrameUp::Heartbeat { sent_at: chrono::Utc::now() };
                    send_frame(&mut sink, &hb).await?;
                }
            }
        }
    }

    /// Send a reply, keeping a dispatch reply that could not be sent for the
    /// next connection: the server settles a dispatch it never saw confirmed
    /// by its request id, while any other reply is moot once its request has
    /// timed out.
    async fn send_or_keep<S>(&self, sink: &mut S, up: DispatcherFrameUp) -> anyhow::Result<()>
    where
        S: Sink<Message, Error = tungstenite::Error> + Unpin,
    {
        let sent = send_frame(sink, &up).await;
        if sent.is_err() && matches!(up, DispatcherFrameUp::DispatchResult { .. }) {
            let _ = self.replies_tx.send(up);
        }
        sent
    }
}

async fn send_frame<S>(sink: &mut S, up: &DispatcherFrameUp) -> anyhow::Result<()>
where
    S: Sink<Message, Error = tungstenite::Error> + Unpin,
{
    sink.send(Message::Text(serde_json::to_string(up)?.into())).await?;
    Ok(())
}

async fn status_frame<D: Dispatcher>(
    spawner: &D,
    request_id: uuid::Uuid,
    handle: String,
) -> DispatcherFrameUp {
    match spawner.status(&handle).await {
        Ok((state, reason)) => {
            let worker_exit = if state == HandleState::Failed {
                spawner.worker_exit(&handle).await
            } else {
                None
            };
            DispatcherFrameUp::StatusResult {
                request_id,
                handle,
                state: Some(state.as_str().to_owned()),
                error: reason,
                worker_exit,
            }
        }
        Err(err) => DispatcherFrameUp::StatusResult {
            request_id,
            handle,
            state: None,
            error: Some(err.to_string()),
            worker_exit: None,
        },
    }
}

#[allow(clippy::cognitive_complexity)]
async fn dispatch_frame<D: Dispatcher>(
    spawner: &D,
    request_id: uuid::Uuid,
    spec: &cctui_proto::ws::WireDispatchSpec,
) -> DispatcherFrameUp {
    let session_id = spec.session_id.clone();
    match spawner.dispatch(spec).await {
        Ok(out) => {
            tracing::info!(%session_id, handle = %out.handle, status = %out.status, "dispatched worker");
            let queue_position = match out.status.as_str() {
                "queued" | "deduplicated" => spawner.queue_position(&out.handle).await,
                _ => None,
            };
            DispatcherFrameUp::DispatchResult {
                request_id,
                session_id,
                handle: out.handle,
                namespace: out.namespace,
                status: Some(out.status),
                queue_position,
                exposure: out.exposure,
                error: None,
            }
        }
        Err(err) => {
            tracing::warn!(%session_id, %err, "dispatch failed");
            DispatcherFrameUp::DispatchResult {
                request_id,
                session_id,
                handle: String::new(),
                namespace: None,
                status: None,
                queue_position: None,
                exposure: None,
                error: Some(err.to_string()),
            }
        }
    }
}

async fn dedup_check_frame<D: Dispatcher>(
    spawner: &D,
    request_id: uuid::Uuid,
    spec: &cctui_proto::ws::WireDispatchSpec,
) -> DispatcherFrameUp {
    let (joined, error) = spawner
        .dedup_check(spec)
        .await
        .map_or_else(|err| (None, Some(err.to_string())), |joined| (joined, None));
    let Some(out) = joined else {
        return DispatcherFrameUp::DedupCheckResult {
            request_id,
            handle: None,
            namespace: None,
            queue_position: None,
            exposure: None,
            error,
        };
    };
    let queue_position = spawner.queue_position(&out.handle).await;
    DispatcherFrameUp::DedupCheckResult {
        request_id,
        handle: Some(out.handle),
        namespace: out.namespace,
        queue_position,
        exposure: out.exposure,
        error: None,
    }
}

/// Drive a server-sent frame against the dispatcher, producing the reply
/// frame. Errors are reported back in-band (never panic the loop) so the
/// server can surface a dispatch failure instead of hanging.
async fn handle_frame<D: Dispatcher>(spawner: &D, frame: DispatcherFrameDown) -> DispatcherFrameUp {
    match frame {
        DispatcherFrameDown::Dispatch { request_id, spec } => {
            dispatch_frame(spawner, request_id, &spec).await
        }
        DispatcherFrameDown::Status { request_id, handle } => {
            status_frame(spawner, request_id, handle).await
        }
        DispatcherFrameDown::DedupCheck { request_id, spec } => {
            dedup_check_frame(spawner, request_id, &spec).await
        }
        DispatcherFrameDown::Cancel { request_id, handle } => match spawner.cancel(&handle).await {
            Ok(()) => DispatcherFrameUp::CancelResult { request_id, handle, ok: true, error: None },
            Err(err) => DispatcherFrameUp::CancelResult {
                request_id,
                handle,
                ok: false,
                error: Some(err.to_string()),
            },
        },
        _ => {
            tracing::warn!("unknown dispatcher frame; ignoring");
            DispatcherFrameUp::Heartbeat { sent_at: chrono::Utc::now() }
        }
    }
}

/// A frame this build cannot read is skipped, never fatal to the connection.
fn parse_frame(msg: Message) -> Option<DispatcherFrameDown> {
    let txt = match msg {
        Message::Text(t) => t.to_string(),
        Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
        _ => return None,
    };
    serde_json::from_str(&txt)
        .inspect_err(|err| tracing::warn!(%err, "unreadable dispatcher frame; ignoring"))
        .ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp, WireDispatchSpec};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    use super::{LIVENESS_TIMEOUT, PING_INTERVAL, Runner};
    use crate::client::ServerClient;
    use crate::dispatcher::{Dispatcher, HandleState, SpawnOutcome};

    #[test]
    fn liveness_timeout_allows_at_least_two_missed_pings() {
        assert!(LIVENESS_TIMEOUT >= PING_INTERVAL * 2);
    }

    /// Holds every dispatch until `release` fires.
    struct HeldDispatch {
        release: Arc<Notify>,
    }

    impl Dispatcher for HeldDispatch {
        fn kind(&self) -> &'static str {
            "test"
        }

        async fn dispatch(&self, spec: &WireDispatchSpec) -> anyhow::Result<SpawnOutcome> {
            self.release.notified().await;
            Ok(SpawnOutcome {
                handle: format!("jobs/{}", spec.session_id),
                status: "dispatched".into(),
                namespace: None,
                exposure: None,
            })
        }

        async fn status(&self, _handle: &str) -> anyhow::Result<(HandleState, Option<String>)> {
            Ok((HandleState::Running, None))
        }

        async fn cancel(&self, _handle: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    async fn send_down(ws: &mut WebSocketStream<TcpStream>, frame: &DispatcherFrameDown) {
        ws.send(Message::Text(serde_json::to_string(frame).unwrap().into())).await.unwrap();
    }

    async fn next_up(ws: &mut WebSocketStream<TcpStream>) -> DispatcherFrameUp {
        let read = async {
            loop {
                let Message::Text(text) = ws.next().await.unwrap().unwrap() else { continue };
                let up: DispatcherFrameUp = serde_json::from_str(text.as_str()).unwrap();
                if !matches!(up, DispatcherFrameUp::Heartbeat { .. }) {
                    return up;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), read)
            .await
            .expect("the dispatcher answers within 5s")
    }

    #[tokio::test]
    async fn a_status_frame_is_answered_while_a_dispatch_is_in_flight() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let release = Arc::new(Notify::new());
        let runner = Runner::new(
            ServerClient::new(format!("http://{addr}"), "test"),
            cctui_secrets::Secret::fixed("dispatcher-key", "dk-test"),
            HeldDispatch { release: release.clone() },
        );
        let shutdown = CancellationToken::new();
        let run = tokio::spawn(runner.run(shutdown.clone()));
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(matches!(next_up(&mut ws).await, DispatcherFrameUp::Hello { .. }));

        let dispatch_id = uuid::Uuid::new_v4();
        let spec = WireDispatchSpec {
            session_id: "held".into(),
            timeout_minutes: None,
            reply_url: None,
            dedup_key: None,
            profile: None,
            payload: serde_json::json!({}),
            traceparent: None,
        };
        send_down(&mut ws, &DispatcherFrameDown::Dispatch { request_id: dispatch_id, spec }).await;
        let status_id = uuid::Uuid::new_v4();
        let probe = DispatcherFrameDown::Status { request_id: status_id, handle: "jobs/x".into() };
        send_down(&mut ws, &probe).await;

        let first = next_up(&mut ws).await;
        let DispatcherFrameUp::StatusResult { request_id, .. } = &first else {
            panic!("the probe is answered behind a held dispatch: {first:?}");
        };
        assert_eq!(*request_id, status_id);
        release.notify_one();
        let second = next_up(&mut ws).await;
        let DispatcherFrameUp::DispatchResult { request_id, error, .. } = &second else {
            panic!("the held dispatch is answered once released: {second:?}");
        };
        assert_eq!((*request_id, error.as_deref()), (dispatch_id, None));

        shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), run).await.unwrap().unwrap();
    }

    /// Counts dispatches, signals `started`, and holds each until `release`
    /// fires.
    struct CountedDispatch {
        started: Arc<Notify>,
        release: Arc<Notify>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Dispatcher for CountedDispatch {
        fn kind(&self) -> &'static str {
            "test"
        }

        async fn dispatch(&self, spec: &WireDispatchSpec) -> anyhow::Result<SpawnOutcome> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.started.notify_one();
            self.release.notified().await;
            Ok(SpawnOutcome {
                handle: format!("jobs/{}", spec.session_id),
                status: "dispatched".into(),
                namespace: None,
                exposure: None,
            })
        }

        async fn status(&self, _handle: &str) -> anyhow::Result<(HandleState, Option<String>)> {
            Ok((HandleState::Running, None))
        }

        async fn cancel(&self, _handle: &str) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_dispatch_reply_lost_with_its_connection_is_replayed_once_on_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runner = Runner::new(
            ServerClient::new(format!("http://{addr}"), "test"),
            cctui_secrets::Secret::fixed("dispatcher-key", "dk-test"),
            CountedDispatch {
                started: started.clone(),
                release: release.clone(),
                calls: calls.clone(),
            },
        );
        let shutdown = CancellationToken::new();
        let run = tokio::spawn(runner.run(shutdown.clone()));

        let (tcp, _) = listener.accept().await.unwrap();
        let mut first = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(matches!(next_up(&mut first).await, DispatcherFrameUp::Hello { .. }));
        let dispatch_id = uuid::Uuid::new_v4();
        let spec = WireDispatchSpec {
            session_id: "lost-ack".into(),
            timeout_minutes: None,
            reply_url: None,
            dedup_key: None,
            profile: None,
            payload: serde_json::json!({}),
            traceparent: None,
        };
        send_down(&mut first, &DispatcherFrameDown::Dispatch { request_id: dispatch_id, spec })
            .await;
        tokio::time::timeout(std::time::Duration::from_secs(5), started.notified()).await.unwrap();
        first.close(None).await.unwrap();
        let closed = async { while first.next().await.is_some() {} };
        tokio::time::timeout(std::time::Duration::from_secs(5), closed).await.unwrap();
        drop(first);

        let (tcp, _) = listener.accept().await.unwrap();
        let mut second = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(matches!(next_up(&mut second).await, DispatcherFrameUp::Hello { .. }));
        release.notify_one();
        let replayed = next_up(&mut second).await;
        let DispatcherFrameUp::DispatchResult { request_id, handle, error, .. } = &replayed else {
            panic!("the lost dispatch reply is replayed on the new connection: {replayed:?}");
        };
        assert_eq!(
            (*request_id, handle.as_str(), error.as_deref()),
            (dispatch_id, "jobs/lost-ack", None)
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "replaying never respawns");

        shutdown.cancel();
        let rest = async {
            loop {
                match second.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let up: DispatcherFrameUp = serde_json::from_str(text.as_str()).unwrap();
                        assert!(
                            matches!(up, DispatcherFrameUp::Heartbeat { .. }),
                            "the reply is sent only once: {up:?}"
                        );
                    }
                    Some(Ok(_)) => {}
                    _ => return,
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), rest).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), run).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn only_a_dispatch_reply_that_failed_to_send_is_kept_for_the_next_connection() {
        let runner = Runner::new(
            ServerClient::new("http://127.0.0.1:9", "test"),
            cctui_secrets::Secret::fixed("dispatcher-key", "dk-test"),
            HeldDispatch { release: Arc::new(Notify::new()) },
        );
        let dead = || {
            Box::pin(futures_util::sink::unfold((), |(), _: Message| async {
                Err::<(), _>(tokio_tungstenite::tungstenite::Error::ConnectionClosed)
            }))
        };
        let request_id = uuid::Uuid::new_v4();
        let dispatched = DispatcherFrameUp::DispatchResult {
            request_id,
            session_id: "s".into(),
            handle: "jobs/s".into(),
            namespace: None,
            status: Some("dispatched".into()),
            queue_position: None,
            exposure: None,
            error: None,
        };
        let status = DispatcherFrameUp::StatusResult {
            request_id: uuid::Uuid::new_v4(),
            handle: "jobs/s".into(),
            state: Some("running".into()),
            error: None,
            worker_exit: None,
        };
        assert!(runner.send_or_keep(&mut dead(), dispatched).await.is_err());
        assert!(runner.send_or_keep(&mut dead(), status).await.is_err());

        let (first, rest) = {
            let mut kept = runner.replies.lock().await;
            (kept.try_recv(), kept.try_recv())
        };
        let Ok(DispatcherFrameUp::DispatchResult { request_id: again, .. }) = first else {
            panic!("the unsent dispatch reply is kept");
        };
        assert_eq!(again, request_id);
        assert!(rest.is_err(), "a status reply is dropped");
    }

    /// A live worker for dedup key `live`, a failing read for `broken`, none
    /// otherwise.
    struct LiveDedup;

    impl Dispatcher for LiveDedup {
        fn kind(&self) -> &'static str {
            "test"
        }

        async fn dispatch(&self, _spec: &WireDispatchSpec) -> anyhow::Result<SpawnOutcome> {
            anyhow::bail!("a dedup check never dispatches")
        }

        async fn status(&self, _handle: &str) -> anyhow::Result<(HandleState, Option<String>)> {
            Ok((HandleState::Running, None))
        }

        async fn cancel(&self, _handle: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn queue_position(&self, _handle: &str) -> Option<u32> {
            Some(3)
        }

        fn supports_dedup_check(&self) -> bool {
            true
        }

        async fn dedup_check(
            &self,
            spec: &WireDispatchSpec,
        ) -> anyhow::Result<Option<SpawnOutcome>> {
            match spec.dedup_key.as_deref() {
                Some("live") => Ok(Some(SpawnOutcome {
                    handle: "jobs/live".into(),
                    status: "deduplicated".into(),
                    namespace: Some("ns".into()),
                    exposure: None,
                })),
                Some("broken") => anyhow::bail!("reading WorkerProfile"),
                _ => Ok(None),
            }
        }
    }

    fn keyed(dedup_key: &str) -> WireDispatchSpec {
        WireDispatchSpec {
            session_id: "fresh".into(),
            timeout_minutes: None,
            reply_url: None,
            dedup_key: Some(dedup_key.into()),
            profile: None,
            payload: serde_json::json!({}),
            traceparent: None,
        }
    }

    #[tokio::test]
    async fn the_dedup_check_is_announced_answered_and_an_unknown_frame_is_skipped() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let runner = Runner::new(
            ServerClient::new(format!("http://{addr}"), "test"),
            cctui_secrets::Secret::fixed("dispatcher-key", "dk-test"),
            LiveDedup,
        );
        let shutdown = CancellationToken::new();
        let run = tokio::spawn(runner.run(shutdown.clone()));
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        assert!(matches!(next_up(&mut ws).await, DispatcherFrameUp::Hello { .. }));
        let DispatcherFrameUp::Capabilities { features } = next_up(&mut ws).await else {
            panic!("capabilities follow the hello");
        };
        assert_eq!(features, [cctui_proto::ws::DISPATCHER_FEATURE_DEDUP_CHECK]);

        let unknown = String::from(r#"{"type":"from_a_newer_server"}"#);
        ws.send(Message::Text(unknown.into())).await.unwrap();

        for (key, want_handle, want_error) in
            [("live", Some("jobs/live"), false), ("gone", None, false), ("broken", None, true)]
        {
            let request_id = uuid::Uuid::new_v4();
            let check = DispatcherFrameDown::DedupCheck { request_id, spec: keyed(key) };
            send_down(&mut ws, &check).await;
            let reply = next_up(&mut ws).await;
            let DispatcherFrameUp::DedupCheckResult {
                request_id: answered,
                handle,
                namespace,
                queue_position,
                error,
                ..
            } = reply
            else {
                panic!("a dedup check is answered in kind: {reply:?}");
            };
            assert_eq!(answered, request_id);
            assert_eq!(handle.as_deref(), want_handle, "{key}");
            assert_eq!(error.is_some(), want_error, "{key}");
            let joined = want_handle.is_some();
            assert_eq!(namespace.is_some(), joined, "{key}");
            assert_eq!(queue_position, joined.then_some(3), "{key}");
        }

        shutdown.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), run).await.unwrap().unwrap();
    }

    #[test]
    fn a_dispatcher_without_the_check_says_it_would_not_deduplicate() {
        let release = Arc::new(Notify::new());
        let held = HeldDispatch { release };
        assert!(!held.supports_dedup_check());
        let out = futures_util::FutureExt::now_or_never(held.dedup_check(&keyed("live")));
        assert!(matches!(out, Some(Ok(None))));
    }
}
