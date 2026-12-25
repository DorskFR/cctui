//! Dev-server previews:
//!
//! a session's daemon registers a loopback port, the
//! server serves it on a dedicated host (`CCTUI_PREVIEW_HOST`, e.g.
//! `cctui-pv-{id}.example`) and tunnels every request down the daemon WS.
//! Owner-only: the browser gets a host-only cookie by redeeming a
//! short-lived ticket minted through the session API.

pub mod csrf;
pub mod forward;
pub mod handler;
pub use cctui_server_kernel::preview_host::{PreviewHost, is_preview_id};
pub use handler::app_cookies;
pub mod routes;
pub mod store;
pub mod ticket;

use std::sync::Arc;

use bytes::Bytes;
use cctui_proto::ws::{DaemonFrameDown, DaemonFrameUp, PreviewChunk, PreviewHeader};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::context::ExtrasContext;

pub const MAX_PER_SESSION: usize = 8;
pub const MIN_PORT: u16 = 1024;
/// Response body chunks buffered per stream before the daemon link is
/// paused (each chunk ≤ `PREVIEW_CHUNK_BYTES`).
const BODY_BACKLOG: usize = 32;
/// How long a full stream may pause the daemon link, which carries every
/// session of the machine. A browser on a slow link is safe as long as it takes
/// one chunk in that time, about 6.5 kB/s; the daemon's one minute per request
/// ends a large download slower than that anyway.
const BODY_STALL: std::time::Duration = std::time::Duration::from_secs(10);

/// The `:port` of `external_url`, or `""` when it is the scheme's default.
///
/// A preview is served by this same server on this same port, so a self-hosted
/// instance on `http://localhost:8700` must hand out
/// `http://cctui-pv-<id>.localhost:8700` — port 80 reaches nothing.
#[must_use]
pub fn external_port(external_url: &str) -> String {
    let Some((scheme, rest)) = external_url.trim().split_once("://") else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let Some((_, port)) = authority.rsplit_once(':') else {
        return String::new();
    };
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    let default = if scheme.eq_ignore_ascii_case("http") { "80" } else { "443" };
    if port == default { String::new() } else { format!(":{port}") }
}

/// 24 chars of `[a-z2-7]` from 120 bits of OS randomness.
#[must_use]
pub fn new_preview_id() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(Uuid::new_v4().as_bytes());
    let mut out = String::with_capacity(24);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 && out.len() < 24 {
            bits -= 5;
            out.push(char::from(ALPHABET[((acc >> bits) & 31) as usize]));
        }
        if out.len() == 24 {
            break;
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub id: String,
    pub session_id: String,
    pub user_id: Uuid,
    pub machine_id: Uuid,
    pub port: u16,
    pub opened_at: DateTime<Utc>,
}

/// Response head relayed from the daemon.
#[derive(Debug, Clone)]
pub struct Head {
    pub status: u16,
    pub headers: Vec<PreviewHeader>,
}

/// One relayed body piece (HTTP body bytes, or one WebSocket message).
#[derive(Debug, Clone)]
pub struct Inbound {
    pub data: Bytes,
    pub text: bool,
    pub end: bool,
}

pub type OpenedStream =
    (String, oneshot::Receiver<Result<Head, String>>, mpsc::Receiver<Result<Inbound, String>>);

struct Stream {
    preview_id: String,
    /// The daemon connection it runs over.
    conn: Option<Uuid>,
    reading: std::sync::Mutex<Reading>,
    head: std::sync::Mutex<Option<oneshot::Sender<Result<Head, String>>>>,
    body: mpsc::Sender<Result<Inbound, String>>,
}

/// What the browser is known to have read of a stream.
struct Reading {
    /// Free places in the queue after the last piece went in.
    free: usize,
    /// When it last took a piece.
    at: tokio::time::Instant,
}

impl Stream {
    fn reading(&self) -> std::sync::MutexGuard<'_, Reading> {
        self.reading.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How much longer a full queue may pause the daemon link. The time the
    /// browser read nothing counts from its last piece, also while the link
    /// waited for another stream: of several that stopped together only the
    /// first is waited for.
    fn patience(&self) -> std::time::Duration {
        let free = self.body.capacity();
        let mut reading = self.reading();
        if free > reading.free {
            reading.at = tokio::time::Instant::now();
        }
        reading.free = free.saturating_sub(1);
        BODY_STALL.saturating_sub(reading.at.elapsed())
    }
}

#[derive(Debug)]
pub enum OpenError {
    Disabled,
    Limit,
    Port,
    Taken,
    Db,
}

impl OpenError {
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Disabled => cctui_proto::ws::PREVIEWS_DISABLED.to_owned(),
            Self::Limit => format!("session already has {MAX_PER_SESSION} open previews"),
            Self::Port => format!("previews only tunnel ports >= {MIN_PORT}"),
            Self::Taken => "that session and port belong to another user".to_owned(),
            Self::Db => "could not register the preview".to_owned(),
        }
    }
}

pub struct Registry {
    host: Option<PreviewHost>,
    external_url: String,
    main_host: Option<String>,
    previews: DashMap<String, Preview>,
    streams: DashMap<String, Arc<Stream>>,
    tickets: ticket::Signer,
}

impl Registry {
    #[must_use]
    pub fn new(host: Option<PreviewHost>, external_url: &str, key: &[u8]) -> Self {
        let main_host = external_url
            .parse::<axum::http::Uri>()
            .ok()
            .and_then(|uri| uri.host().map(str::to_ascii_lowercase));
        Self {
            host,
            external_url: external_url.to_owned(),
            main_host,
            previews: DashMap::new(),
            streams: DashMap::new(),
            tickets: ticket::Signer::new(key),
        }
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.host.is_some()
    }

    #[must_use]
    pub const fn host(&self) -> Option<&PreviewHost> {
        self.host.as_ref()
    }

    /// The host of `external_url`. A broad pattern may match it, and it must
    /// still reach the regular router.
    #[must_use]
    pub fn is_main_host(&self, host: &str) -> bool {
        let host = host.trim().to_ascii_lowercase();
        let bare = host.rsplit_once(':').map_or(host.as_str(), |(h, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) { h } else { host.as_str() }
        });
        self.main_host.as_deref() == Some(bare)
    }

    #[must_use]
    pub const fn tickets(&self) -> &ticket::Signer {
        &self.tickets
    }

    #[must_use]
    pub fn url_for(&self, id: &str) -> String {
        let scheme = if self.external_url.starts_with("http://") { "http" } else { "https" };
        let host = self.host.as_ref().map_or_else(|| id.to_owned(), |h| h.host_for(id));
        format!("{scheme}://{host}{}", external_port(&self.external_url))
    }

    /// Register (or return the already open) preview for `session_id:port`.
    /// Register a preview and bind its daemon link to this pod. `requested_id`
    /// is a daemon re-announcing after a reconnect: the existing row is adopted
    /// only when machine, session, user and port all still match.
    #[tracing::instrument(
        target = "otel",
        skip_all,
        fields(session_id = %session_id, user_id = %user_id, machine_id = %machine_id, port = port)
    )]
    pub async fn open(
        &self,
        pool: &sqlx::PgPool,
        session_id: &str,
        user_id: Uuid,
        machine_id: Uuid,
        port: u16,
        requested_id: Option<&str>,
    ) -> Result<Preview, OpenError> {
        if !self.enabled() {
            return Err(OpenError::Disabled);
        }
        if port < MIN_PORT {
            return Err(OpenError::Port);
        }
        if let Some(requested) = requested_id.filter(|id| is_preview_id(id)) {
            if let Some(preview) =
                store::rebind(pool, requested, session_id, user_id, machine_id, port).await
            {
                tracing::info!(preview_id = %preview.id, %session_id, port, "preview re-bound to this pod");
                // The daemon announces on a new connection only, and it ended
                // every stream of the one before.
                self.streams.retain(|_, s| s.preview_id != preview.id);
                self.bind_local(&preview);
                return Ok(preview);
            }
            tracing::warn!(
                preview_id = %requested,
                %session_id,
                %user_id,
                %machine_id,
                port,
                "preview re-announce matched no row (swept, or another owner/machine/port); \
                 falling back to a fresh registration",
            );
        }
        if let Some(existing) = store::by_port(pool, session_id, port).await {
            if existing.user_id != user_id {
                return Err(OpenError::Taken);
            }
            let preview = store::insert(pool, &Preview { machine_id, ..existing })
                .await
                .map_err(|_| OpenError::Db)?;
            self.bind_local(&preview);
            return Ok(preview);
        }
        if store::check_limit(pool, session_id).await.is_err() {
            return Err(OpenError::Limit);
        }
        let preview = store::insert(
            pool,
            &Preview {
                id: new_preview_id(),
                session_id: session_id.to_owned(),
                user_id,
                machine_id,
                port,
                opened_at: Utc::now(),
            },
        )
        .await
        .map_err(|_| OpenError::Db)?;
        self.bind_local(&preview);
        Ok(preview)
    }

    fn bind_local(&self, preview: &Preview) {
        self.previews.insert(preview.id.clone(), preview.clone());
    }

    /// The preview whose daemon WS this pod terminates. `None` means the
    /// request has to be forwarded to (or is simply unknown by) another pod.
    #[must_use]
    pub fn local(&self, id: &str) -> Option<Preview> {
        self.previews.get(id).map(|p| p.clone())
    }

    /// Any pod's view of a preview, from the shared table.
    pub async fn get(&self, pool: &sqlx::PgPool, id: &str) -> Option<Preview> {
        if !self.enabled() {
            return None;
        }
        store::lookup(pool, id).await
    }

    pub async fn list(&self, pool: &sqlx::PgPool, session_id: &str) -> Vec<Preview> {
        store::list_session(pool, session_id).await
    }

    /// Forget a preview everywhere: the shared row and this pod's streams.
    #[tracing::instrument(target = "otel", skip_all, fields(preview_id = %id))]
    pub async fn close(&self, pool: &sqlx::PgPool, id: &str) -> Option<Preview> {
        let preview = store::lookup(pool, id).await;
        store::delete(pool, id).await;
        self.forget_local(id);
        preview
    }

    fn forget_local(&self, id: &str) {
        self.previews.remove(id);
        self.streams.retain(|_, s| s.preview_id != id);
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, port = port))]
    pub async fn close_port(
        &self,
        pool: &sqlx::PgPool,
        session_id: &str,
        port: u16,
    ) -> Option<Preview> {
        let preview = store::by_port(pool, session_id, port).await?;
        self.close(pool, &preview.id).await
    }

    /// The session is over: its previews go for good.
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    pub async fn close_session(&self, pool: &sqlx::PgPool, session_id: &str) -> Vec<Preview> {
        let previews = store::list_session(pool, session_id).await;
        store::delete_session(pool, session_id).await;
        for preview in &previews {
            self.forget_local(&preview.id);
        }
        previews
    }

    /// A daemon dropped its WS. The rows survive the grace period so a rolling
    /// restart can re-announce them, but this pod no longer serves them.
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    pub async fn detach_session(&self, pool: &sqlx::PgPool, pod: &str, session_id: &str) {
        store::detach_session(pool, pod, session_id).await;
        let ids: Vec<String> = self
            .previews
            .iter()
            .filter(|p| p.session_id == session_id)
            .map(|p| p.id.clone())
            .collect();
        for id in &ids {
            self.forget_local(id);
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
    pub async fn detach_machine(&self, pool: &sqlx::PgPool, pod: &str, machine_id: Uuid) {
        store::detach_machine(pool, pod, machine_id).await;
        let ids: Vec<String> = self
            .previews
            .iter()
            .filter(|p| p.machine_id == machine_id)
            .map(|p| p.id.clone())
            .collect();
        for id in &ids {
            self.forget_local(id);
        }
    }

    /// Park a new tunnelled stream; the daemon's head and body arrive on the
    /// returned receivers. Bounded: a slow browser pauses the daemon link
    /// once `BODY_BACKLOG` chunks are queued instead of buffering in memory,
    /// and loses the stream after `BODY_STALL`.
    #[must_use]
    pub fn open_stream(&self, preview_id: &str, conn: Option<Uuid>) -> OpenedStream {
        let stream_id = Uuid::new_v4().simple().to_string();
        let (head_tx, head_rx) = oneshot::channel();
        let (body_tx, body_rx) = mpsc::channel(BODY_BACKLOG);
        self.streams.insert(
            stream_id.clone(),
            Arc::new(Stream {
                preview_id: preview_id.to_owned(),
                conn,
                reading: std::sync::Mutex::new(Reading {
                    free: 0,
                    at: tokio::time::Instant::now(),
                }),
                head: std::sync::Mutex::new(Some(head_tx)),
                body: body_tx,
            }),
        );
        (stream_id, head_rx, body_rx)
    }

    /// End what still ran over a daemon connection that is gone.
    pub fn drop_streams_of(&self, conn: Uuid) {
        self.streams.retain(|_, s| s.conn != Some(conn));
    }

    pub fn drop_stream(&self, stream_id: &str) {
        self.streams.remove(stream_id);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    fn stream(&self, stream_id: &str) -> Option<Arc<Stream>> {
        self.streams.get(stream_id).map(|s| s.clone())
    }
}

async fn send_down(
    state: &impl ExtrasContext,
    machine_id: Uuid,
    session_id: &str,
    frame: DaemonFrameDown,
) -> bool {
    state.bus().command_daemon_local_for_session(machine_id, session_id, frame).await.is_ok()
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, machine_id = %machine_id)
)]
async fn session_owner_on_machine(
    state: &impl ExtrasContext,
    session_id: &str,
    machine_id: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    let row: Option<(Option<Uuid>,)> =
        sqlx::query_as("SELECT user_id FROM sessions WHERE id = $1 AND machine_id = $2")
            .bind(session_id)
            .bind(machine_id.to_string())
            .fetch_optional(state.pool())
            .await?;
    Ok(row.map(|(owner,)| owner.unwrap_or(Uuid::nil())))
}

/// Daemon-originated preview frames: registrations and relayed responses.
pub async fn on_frame(
    state: &impl ExtrasContext,
    machine_id: Uuid,
    daemon_user: Uuid,
    frame: DaemonFrameUp,
) {
    if !state.config().features.contains(cctui_proto::features::Feature::Previews) {
        tracing::debug!(%machine_id, "previews are off: preview frame dropped");
        return;
    }
    let registry = state.preview();
    match frame {
        DaemonFrameUp::PreviewOpen { request_id, session_id, port, preview_id } => {
            let owner = match session_owner_on_machine(state, &session_id, machine_id).await {
                Ok(Some(owner)) => Some(if owner.is_nil() { daemon_user } else { owner }),
                Ok(None) => None,
                Err(e) => {
                    tracing::error!("db error (preview open): {e}");
                    None
                }
            };
            let outcome = match owner {
                Some(owner) => registry
                    .open(state.pool(), &session_id, owner, machine_id, port, preview_id.as_deref())
                    .await
                    .map_err(|e| e.message()),
                None => Err("session is not running on this machine".to_owned()),
            };
            let reply = match outcome {
                Ok(preview) => DaemonFrameDown::PreviewOpened {
                    request_id,
                    ok: true,
                    url: Some(registry.url_for(&preview.id)),
                    preview_id: Some(preview.id),
                    error: None,
                },
                Err(error) => DaemonFrameDown::PreviewOpened {
                    request_id,
                    ok: false,
                    preview_id: None,
                    url: None,
                    error: Some(error),
                },
            };
            send_down(state, machine_id, &session_id, reply).await;
        }
        DaemonFrameUp::PreviewClose { session_id, port } => {
            match session_owner_on_machine(state, &session_id, machine_id).await {
                Ok(Some(_)) => {
                    registry.close_port(state.pool(), &session_id, port).await;
                }
                Ok(None) => {
                    tracing::warn!(%machine_id, %session_id, "preview close for a session not on this machine");
                }
                Err(e) => tracing::error!("db error (preview close): {e}"),
            }
        }
        DaemonFrameUp::PreviewResponse { stream_id, status, headers } => {
            let Some(stream) = registry.stream(&stream_id) else { return };
            let waiter =
                stream.head.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            if let Some(waiter) = waiter {
                let _ = waiter.send(Ok(Head { status, headers }));
            }
        }
        DaemonFrameUp::PreviewChunk(PreviewChunk { stream_id, data, text, end }) => {
            let Some(stream) = registry.stream(&stream_id) else { return };
            let decoded = {
                use base64::Engine;
                base64::engine::general_purpose::STANDARD.decode(data)
            };
            let item = decoded
                .map(|data| Inbound { data: Bytes::from(data), text, end })
                .map_err(|e| format!("malformed preview chunk: {e}"));
            let closes = end || item.is_err();
            if !relay_body(&stream, &stream_id, item).await {
                registry.drop_stream(&stream_id);
                abort_stream(state, registry, &stream.preview_id, &stream_id).await;
            } else if closes {
                registry.drop_stream(&stream_id);
            }
        }
        DaemonFrameUp::PreviewError { stream_id, error } => {
            let Some(stream) = registry.stream(&stream_id) else { return };
            registry.drop_stream(&stream_id);
            let waiter =
                stream.head.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            match waiter {
                Some(waiter) => {
                    let _ = waiter.send(Err(error));
                }
                None => {
                    relay_body(&stream, &stream_id, Err(error)).await;
                }
            }
        }
        _ => {}
    }
}

/// Queue one body piece for the browser. `false`: it went away, or read nothing
/// for [`BODY_STALL`].
async fn relay_body(stream: &Stream, stream_id: &str, item: Result<Inbound, String>) -> bool {
    let full = stream.body.capacity() == 0;
    let sent = tokio::time::timeout(stream.patience(), stream.body.send(item)).await;
    if full {
        stream.reading().at = tokio::time::Instant::now();
    }
    if sent.is_err() {
        tracing::warn!(
            preview_id = %stream.preview_id,
            %stream_id,
            "preview stream cut: the browser stopped reading it",
        );
    }
    matches!(sent, Ok(Ok(())))
}

/// Tell the daemon the browser side of a stream went away.
pub async fn abort_stream(
    state: &impl ExtrasContext,
    registry: &Registry,
    preview_id: &str,
    stream_id: &str,
) {
    registry.drop_stream(stream_id);
    let Some(preview) = registry.local(preview_id) else { return };
    send_down(
        state,
        preview.machine_id,
        &preview.session_id,
        DaemonFrameDown::PreviewAbort { stream_id: stream_id.to_owned() },
    )
    .await;
}

/// Close every preview of `session_id` and let its daemon forget them.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn close_session(state: &impl ExtrasContext, session_id: &str) {
    for preview in state.preview().close_session(state.pool(), session_id).await {
        send_down(
            state,
            preview.machine_id,
            session_id,
            DaemonFrameDown::PreviewClosed {
                session_id: session_id.to_owned(),
                port: preview.port,
            },
        )
        .await;
    }
}

pub use cctui_server_kernel::extras_types::is_preview_frame;

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        Registry::new(
            Some(PreviewHost::parse("cctui-pv-{id}.example.test").unwrap()),
            "https://cctui.example.test",
            b"test-key",
        )
    }

    #[test]
    fn host_pattern_parses_and_extracts_ids() {
        let host = PreviewHost::parse("cctui-pv-{id}.example.com").unwrap();
        assert_eq!(host.host_for("abcdefghijklmnop"), "cctui-pv-abcdefghijklmnop.example.com");
        assert_eq!(
            host.id_from_host("CCTUI-PV-abcdefghijklmnop.example.com:443").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert_eq!(host.id_from_host("cctui.example.com"), None);
        assert_eq!(host.id_from_host("cctui-pv-.example.com"), None);
        assert_eq!(host.id_from_host("cctui-pv-short.example.com"), None);
        assert_eq!(host.id_from_host("cctui-pv-abcdefghijklmnop.example.com.evil"), None);
        assert_eq!(host.id_from_host("cctui-pv-ABC_DEFGHIJKLMNOP.example.com"), None);
        for bad in ["nothing", "{id}", "a{id}b{id}c", "https://{id}.x", "{id}.x:80"] {
            assert!(PreviewHost::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_main_host_is_recognised_with_or_without_a_port() {
        let pattern = PreviewHost::parse("{id}.example.test").unwrap();
        let registry = Registry::new(Some(pattern), "https://CCTUI.example.test", b"k");
        assert!(registry.is_main_host("cctui.example.test"));
        assert!(registry.is_main_host("cctui.example.test:443"));
        assert!(!registry.is_main_host("zz.example.test"));
        assert!(!Registry::new(None, "", b"k").is_main_host(""));
    }

    #[test]
    fn preview_ids_are_long_lowercase_and_unique() {
        let a = new_preview_id();
        let b = new_preview_id();
        assert_eq!(a.len(), 24);
        assert!(is_preview_id(&a));
        assert_ne!(a, b);
    }

    #[allow(clippy::unnecessary_wraps)]
    fn piece() -> Result<Inbound, String> {
        Ok(Inbound { data: Bytes::from_static(b"x"), text: false, end: false })
    }

    #[tokio::test(start_paused = true)]
    async fn a_browser_that_stops_reading_holds_the_daemon_link_only_briefly() {
        let reg = registry();
        let (id, _head, mut body) = reg.open_stream("p", None);
        let stream = reg.stream(&id).unwrap();
        for _ in 0..BODY_BACKLOG {
            assert!(relay_body(&stream, &id, piece()).await);
        }
        let started = tokio::time::Instant::now();
        assert!(!relay_body(&stream, &id, piece()).await, "nothing was read");
        assert_eq!(started.elapsed(), BODY_STALL);

        let slow = tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(BODY_STALL / 2).await;
                assert!(body.recv().await.is_some());
            }
            body
        });
        for _ in 0..3 {
            assert!(relay_body(&stream, &id, piece()).await, "a slow browser keeps its stream");
        }
        drop(slow.await.unwrap());
        assert!(!relay_body(&stream, &id, piece()).await, "and one that left has none");
    }

    #[tokio::test(start_paused = true)]
    async fn streams_that_stop_together_hold_the_daemon_link_once() {
        let reg = registry();
        let mut opened = Vec::new();
        for _ in 0..6 {
            opened.push(reg.open_stream("p", None));
        }
        for (id, ..) in &opened {
            let stream = reg.stream(id).unwrap();
            for _ in 0..BODY_BACKLOG / 2 {
                assert!(relay_body(&stream, id, piece()).await);
            }
        }
        let started = tokio::time::Instant::now();
        for (id, ..) in &opened {
            let stream = reg.stream(id).unwrap();
            for _ in 0..BODY_BACKLOG / 2 {
                assert!(relay_body(&stream, id, piece()).await, "there is still room");
            }
            assert!(!relay_body(&stream, id, piece()).await, "nothing was read");
        }
        assert_eq!(started.elapsed(), BODY_STALL, "all six together");
    }

    #[tokio::test]
    async fn a_connection_that_is_gone_takes_only_its_own_streams() {
        let reg = registry();
        let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
        let (_, _head, mut dead) = reg.open_stream("p", Some(old));
        let (kept, ..) = reg.open_stream("p", Some(new));
        reg.drop_streams_of(old);
        assert!(dead.recv().await.is_none(), "the browser is not left waiting");
        assert!(reg.stream(&kept).is_some());
    }

    async fn test_user(pool: &sqlx::PgPool) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(format!("preview-{id}"))
            .bind(format!("hash-{id}"))
            .execute(pool)
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    async fn registry_lifecycle_open_close_session_machine() {
        let Some(url) = cctui_server_kernel::test_support::db_url("preview_registry_lifecycle")
        else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let reg = registry();
        let user = test_user(&pool).await;
        let machine = Uuid::new_v4();
        let (s1, s2) = (format!("s1-{}", Uuid::new_v4()), format!("s2-{}", Uuid::new_v4()));

        let p = reg.open(&pool, &s1, user, machine, 5173, None).await.unwrap();
        assert_eq!(reg.url_for(&p.id), format!("https://cctui-pv-{}.example.test", p.id));
        assert_eq!(
            reg.open(&pool, &s1, user, machine, 5173, None).await.unwrap().id,
            p.id,
            "same port re-open keeps the id"
        );
        assert!(matches!(
            reg.open(&pool, &s1, user, machine, 80, None).await,
            Err(OpenError::Port)
        ));
        for port in 0..7u16 {
            reg.open(&pool, &s1, user, machine, 6000 + port, None).await.unwrap();
        }
        assert!(matches!(
            reg.open(&pool, &s1, user, machine, 7000, None).await,
            Err(OpenError::Limit)
        ));
        assert_eq!(reg.list(&pool, &s1).await.len(), 8);

        // A reconnect re-announcing its id adopts the row; a mismatched
        // session/user/machine never does.
        reg.detach_machine(&pool, "pod-a", machine).await;
        assert!(reg.local(&p.id).is_none(), "a detached preview is not served by this pod");
        let rebound = reg.open(&pool, &s1, user, machine, 5173, Some(&p.id)).await.unwrap();
        assert_eq!(rebound.id, p.id, "the existing id is rebound");
        assert!(reg.local(&p.id).is_some(), "and bound back to this pod");
        let other_user = test_user(&pool).await;
        let stolen = reg.open(&pool, &s1, other_user, machine, 5173, Some(&p.id)).await;
        assert!(matches!(stolen, Err(OpenError::Taken)), "another user cannot claim the id");

        let (sid, _, _) = reg.open_stream(&p.id, None);
        assert_eq!(reg.stream_count(), 1);
        assert_eq!(reg.close_port(&pool, &s1, 5173).await.map(|c| c.id), Some(p.id.clone()));
        assert_eq!(reg.stream_count(), 0, "closing a preview drops its streams");
        assert!(reg.get(&pool, &p.id).await.is_none());
        reg.drop_stream(&sid);

        let other = reg.open(&pool, &s2, user, Uuid::new_v4(), 5173, None).await.unwrap();
        assert_eq!(reg.close_session(&pool, &s1).await.len(), 7);
        assert!(reg.list(&pool, &s1).await.is_empty());
        assert_eq!(reg.get(&pool, &other.id).await.map(|p| p.id), Some(other.id.clone()));

        // A daemon disconnect only detaches: the row survives for the reconnect
        // and the sweeper is what finally drops it.
        reg.detach_machine(&pool, "pod-a", other.machine_id).await;
        assert!(reg.get(&pool, &other.id).await.is_some(), "still resolvable during the grace");
        assert!(reg.local(&other.id).is_none());
        store::delete_session(&pool, &s2).await;

        let off = Registry::new(None, "http://localhost:8700", b"k");
        assert!(matches!(
            off.open(&pool, "s", user, machine, 5173, None).await,
            Err(OpenError::Disabled)
        ));
    }

    #[tokio::test]
    async fn the_sweeper_drops_previews_whose_daemon_never_came_back() {
        let Some(url) = cctui_server_kernel::test_support::db_url("preview_sweeper") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let reg = registry();
        let user = test_user(&pool).await;
        let session = format!("sweep-{}", Uuid::new_v4());
        let p = reg.open(&pool, &session, user, Uuid::new_v4(), 5173, None).await.unwrap();

        reg.detach_machine(&pool, "pod-a", p.machine_id).await;
        store::sweep(&pool, true).await;
        assert!(reg.get(&pool, &p.id).await.is_some(), "inside the grace period it stays");

        sqlx::query(
            "UPDATE previews SET detached_at = now() - interval '10 minutes' WHERE id = $1",
        )
        .bind(&p.id)
        .execute(&pool)
        .await
        .unwrap();
        store::sweep(&pool, true).await;
        assert!(reg.get(&pool, &p.id).await.is_none(), "past the grace period it is swept");

        // A pod killed without closing its WS leaves detached_at NULL; only the
        // presence-aware sweep can tell that daemon is gone for good.
        let orphan = reg.open(&pool, &session, user, Uuid::new_v4(), 5174, None).await.unwrap();
        sqlx::query("UPDATE previews SET created_at = now() - interval '10 minutes' WHERE id = $1")
            .bind(&orphan.id)
            .execute(&pool)
            .await
            .unwrap();
        store::sweep(&pool, false).await;
        assert!(
            reg.get(&pool, &orphan.id).await.is_some(),
            "without presence tracking an absent row proves nothing"
        );
        store::sweep(&pool, true).await;
        assert!(
            reg.get(&pool, &orphan.id).await.is_none(),
            "with presence tracking the orphan is reaped"
        );
    }

    async fn is_detached(pool: &sqlx::PgPool, id: &str) -> bool {
        sqlx::query_scalar("SELECT detached_at IS NOT NULL FROM previews WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// The daemon reconnected to pod B before pod A noticed that its own
    /// connection was dead.
    #[tokio::test]
    async fn a_late_disconnect_leaves_a_preview_another_pod_serves() {
        let Some(url) = cctui_server_kernel::test_support::db_url("preview_late_detach") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let (pod_a, pod_b) = (registry(), registry());
        let user = test_user(&pool).await;
        let (session, machine) = (Uuid::new_v4(), Uuid::new_v4());
        let sid = session.to_string();
        let p = pod_a.open(&pool, &sid, user, machine, 5173, None).await.unwrap();
        pod_b.open(&pool, &sid, user, machine, 5173, Some(&p.id)).await.unwrap();
        sqlx::query(
            "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip) \
             VALUES ('session', $1, 'pod-b', '127.0.0.1')",
        )
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();

        pod_a.detach_session(&pool, "pod-a", &sid).await;
        pod_a.detach_machine(&pool, "pod-a", machine).await;
        assert!(pod_a.local(&p.id).is_none(), "pod A no longer serves it");
        assert!(!is_detached(&pool, &p.id).await, "pod B does, so the sweep must not take it");

        pod_b.detach_session(&pool, "pod-b", &sid).await;
        assert!(is_detached(&pool, &p.id).await, "the pod that serves it does detach it");

        // An opencode id is no UUID; only the machine's connection is recorded.
        let other = format!("ses_{}", Uuid::new_v4().simple());
        let p = pod_a.open(&pool, &other, user, machine, 5174, None).await.unwrap();
        sqlx::query(
            "INSERT INTO ws_presence (kind, entity_id, pod, pod_ip) \
             VALUES ('daemon', $1, 'pod-b', '127.0.0.1')",
        )
        .bind(machine)
        .execute(&pool)
        .await
        .unwrap();
        pod_a.detach_session(&pool, "pod-a", &other).await;
        assert!(!is_detached(&pool, &p.id).await, "the machine is connected to pod B");

        sqlx::query("DELETE FROM ws_presence WHERE entity_id = ANY($1)")
            .bind([session, machine])
            .execute(&pool)
            .await
            .unwrap();
        store::delete_session(&pool, &sid).await;
        store::delete_session(&pool, &other).await;
    }

    #[tokio::test]
    async fn a_re_announced_preview_ends_the_streams_of_the_dead_connection() {
        let Some(url) = cctui_server_kernel::test_support::db_url("preview_dead_streams") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let reg = registry();
        let (user, machine) = (test_user(&pool).await, Uuid::new_v4());
        let session = format!("streams-{}", Uuid::new_v4());
        let p = reg.open(&pool, &session, user, machine, 5173, None).await.unwrap();
        let (_, _head, mut body) = reg.open_stream(&p.id, None);

        reg.open(&pool, &session, user, machine, 5173, Some(&p.id)).await.unwrap();
        assert!(body.recv().await.is_none(), "the browser is not left waiting");
        assert_eq!(reg.stream_count(), 0);
        store::delete_session(&pool, &session).await;
    }

    #[tokio::test]
    async fn a_ticket_nonce_cannot_be_redeemed_on_a_second_pod() {
        let Some(url) = cctui_server_kernel::test_support::db_url("preview_ticket_replay") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        // Two pods, same signing key and same DB — as in a real deployment.
        let (pod_a, pod_b) = (registry(), registry());
        let user = test_user(&pool).await;
        let session = format!("replay-{}", Uuid::new_v4());
        let p = pod_a.open(&pool, &session, user, Uuid::new_v4(), 5173, None).await.unwrap();

        let ticket = pod_a.tickets().mint_ticket(&p.id, user);
        assert!(
            pod_b.tickets().redeem_ticket(&pool, &ticket, &p.id).await.is_ok(),
            "either pod can redeem a ticket the other minted"
        );
        assert_eq!(
            pod_a.tickets().redeem_ticket(&pool, &ticket, &p.id).await,
            Err(ticket::Reject::Reused),
            "and the nonce is burnt for every pod"
        );
        store::delete_session(&pool, &session).await;
    }

    #[test]
    fn url_scheme_and_port_follow_external_url() {
        let reg = Registry::new(
            Some(PreviewHost::parse("pv-{id}.local").unwrap()),
            "http://localhost:8700",
            b"k",
        );
        assert_eq!(reg.url_for("abcdefghijklmnop"), "http://pv-abcdefghijklmnop.local:8700");

        let ingress = Registry::new(
            Some(PreviewHost::parse("pv-{id}.example.test").unwrap()),
            "https://cctui.example.test",
            b"k",
        );
        assert_eq!(ingress.url_for("abcdefghijklmnop"), "https://pv-abcdefghijklmnop.example.test");
    }

    /// `*.localhost` resolves to loopback in every browser, so a local server
    /// needs no DNS or certificate — only its own port.
    #[test]
    fn the_localhost_pattern_hands_out_a_reachable_url() {
        let reg = Registry::new(
            Some(PreviewHost::parse("cctui-pv-{id}.localhost").unwrap()),
            "http://localhost:8700",
            b"k",
        );
        let preview = "abcdefghijklmnopqrstuvwx";
        assert_eq!(reg.url_for(preview), format!("http://cctui-pv-{preview}.localhost:8700"));
        assert_eq!(
            reg.host()
                .unwrap()
                .id_from_host(&format!("cctui-pv-{preview}.localhost:8700"))
                .as_deref(),
            Some(preview),
            "the Host header carries that port back"
        );
    }

    #[test]
    fn the_external_port_is_dropped_only_when_it_is_the_scheme_default() {
        assert_eq!(external_port("http://localhost:8700"), ":8700");
        assert_eq!(external_port("https://cctui.example.test:8443/"), ":8443");
        assert_eq!(external_port("http://cctui.example.test:80"), "");
        assert_eq!(external_port("https://cctui.example.test:443"), "");
        assert_eq!(external_port("https://cctui.example.test"), "");
        assert_eq!(external_port("https://user:pw@cctui.example.test:9000/p"), ":9000");
        assert_eq!(external_port("not a url"), "");
        assert_eq!(external_port(""), "");
    }

    #[test]
    fn a_host_pattern_takes_no_port_of_its_own() {
        let err = PreviewHost::parse("cctui-pv-{id}.localhost:8700").unwrap_err().to_string();
        assert!(err.contains("CCTUI_EXTERNAL_URL"), "got: {err}");
        assert!(PreviewHost::parse("cctui-pv-{id}.localhost").is_ok());
    }

    /// A disabled instance must say so; a caller that only sees an empty
    /// preview list polls for something that can never appear.
    #[test]
    fn a_disabled_registry_refuses_with_the_shared_message() {
        let off = Registry::new(None, "http://localhost:8700", b"k");
        assert!(!off.enabled());
        assert_eq!(
            OpenError::Disabled.message(),
            cctui_proto::ws::PREVIEWS_DISABLED,
            "`yubi dev` and the pane match this message verbatim"
        );
    }
}
