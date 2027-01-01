//! `/api/v1/ws/voice?session=<id>`: a hands-free voice conversation with one
//! session, or with `multi=true` starting there and moving between the user's
//! sessions as they name them.
//!
//! Binary frames carry audio both ways (16 kHz mono PCM up, synthesized
//! speech down); text frames carry [`VoiceClientMsg`] / [`VoiceServerMsg`]
//! JSON.

mod attach;
mod audio;
mod command;
pub mod context;
pub mod desk;
mod engine;
mod question;
mod resume;
pub mod routes;
mod similar;
pub mod speech;
pub mod text;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use bytes::Bytes;
use cctui_proto::voice::{VoiceClientMsg, VoiceServerMsg};
use cctui_proto::ws::{AgentEvent, ServerEvent};
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::context::VoiceContext;
use crate::desk::{Desk, Named, SharedDesk, other_voices};
use crate::resume::{Claim, Conversations, Floor};
use crate::speech::{SpeechClient, SpeechError, SttStream};
use cctui_server_kernel::auth::{AuthContext, Keepalive, KeyKind, SocketCredential};
use cctui_server_kernel::bus::{VOICE_WATCH_REFRESH, VoiceEvent};
use cctui_server_kernel::mainline;
pub use command::{Lend, lend, waits};
pub use engine::{
    AudioStream, Block, Delivery, Heir, Inbound, MERGE_GRACE, OnItsWay, Outbound, Parting, Prefs,
    Queued, Signal, VoiceBackend, picked_language, run_voice_loop,
};
use text::{UTTERANCE_SAMPLE_RATE, pcm16_to_wav};

/// Well over the longest utterance an old browser sends whole; new ones
/// stream parts of at most [`audio::MAX_CHUNK_BYTES`].
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_DEVICE_CHARS: usize = 60;
const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(20);
/// Half a second of silence: enough for the speech service to load its model.
const WARM_UP_SILENCE: [u8; 16_000] = [0; 16_000];
/// Longest a message waits for the stream of the session it moves to.
const FOLLOW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
/// Longest the start of a conversation waits for the list of voices.
const VOICES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// A call as an open connection holds it; its end resolves with the device it was
/// ended from.
#[cfg(feature = "test-support")]
pub fn held_call(
    bus: &cctui_server_kernel::bus::Bus,
    user: uuid::Uuid,
    conversation: &str,
    device: &str,
    session: &str,
) -> impl Future<Output = Option<String>> + use<> {
    let device = Some(device.to_owned());
    let calls = Conversations::shared(bus);
    let mut floor = calls.speak(&user.to_string(), conversation, None, device, session);
    async move { floor.moved().await.device }
}

/// Learns of the calls the other pods hold, before the first page asks.
pub fn watch_calls(bus: &cctui_server_kernel::bus::Bus) {
    Conversations::shared(bus);
}

#[derive(Debug, Deserialize)]
pub struct VoiceQuery {
    pub session: String,
    /// Spoken language, as a `mode` frame's `language`.
    #[serde(default)]
    pub language: Option<String>,
    /// The user may name other sessions to speak with.
    #[serde(default)]
    pub multi: bool,
}

/// The principal gate shared with the main socket: a human key with `read`.
/// Session ownership is checked separately, with the write gate the
/// interrupt route uses.
pub fn principal_permitted(ctx: &AuthContext, kind: &KeyKind) -> Result<(), StatusCode> {
    if cctui_server_kernel::auth::human_reader(ctx, kind) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %query.session))]
pub async fn voice_ws<S: VoiceContext>(
    ws: WebSocketUpgrade,
    State(state): State<S>,
    Query(query): Query<VoiceQuery>,
    headers: axum::http::HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    if !cctui_server_kernel::config::origin_permitted(state.config(), &headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    let token =
        cctui_server_kernel::auth::bearer_or_cookie(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let principal =
        state.auth_config().validate_principal(&token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    principal_permitted(&principal.ctx, &principal.kind)?;
    let ctx = principal.ctx;
    let credential = SocketCredential::new(state.auth_config().clone(), token, &ctx);
    let session_id = query.session.trim().to_owned();
    if session_id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    // A browser that lost its connection still knows the one before.
    let heir = state.voice_heir(&session_id).await.map(|heir| heir.to);
    let session_id = heir.as_ref().map_or(session_id, |to| to.id.clone());
    cctui_server_kernel::authz::authorize_session_write(&ctx, &session_id, state.pool()).await?;
    state.authorize_reply(&ctx, &session_id).await.map_err(|_| StatusCode::FORBIDDEN)?;
    let language = query.language.as_deref().and_then(picked_language);
    let multi = query.multi;
    let ws = ws.max_message_size(MAX_WS_MESSAGE_BYTES).max_frame_size(MAX_WS_MESSAGE_BYTES);
    Ok(ws.on_upgrade(move |socket| {
        handle_voice_ws(
            socket,
            state,
            Admitted { ctx, credential, multi, heir },
            session_id,
            language,
        )
    }))
}

/// Speech through the instance speech service, the session through the same
/// reply and interrupt paths as the typed UI.
pub struct ServerBackend<S> {
    state: S,
    session_id: String,
    ctx: AuthContext,
    client: SpeechClient,
    course: Course,
    /// The call this connection belongs to.
    call: Arc<std::sync::Mutex<Option<String>>>,
}

/// Who the conversation is with, and which session the relay streams.
struct Course {
    desk: SharedDesk,
    follow: watch::Sender<String>,
    followed: watch::Receiver<String>,
}

impl<S: VoiceContext> VoiceBackend for ServerBackend<S> {
    async fn transcribe(&self, audio: Bytes, language: Option<&str>) -> Result<String, String> {
        let wav = Bytes::from(pcm16_to_wav(&audio, UTTERANCE_SAMPLE_RATE));
        self.client.transcribe(wav, "audio/wav", language, None).await.map_err(|e| e.to_string())
    }

    async fn peek(&self, audio: Bytes, language: Option<&str>) -> Result<String, String> {
        let wav = Bytes::from(pcm16_to_wav(&audio, UTTERANCE_SAMPLE_RATE));
        let heard = self.client.transcribe_unseen(wav, "audio/wav", language, None).await;
        heard.map_err(|e| e.to_string())
    }

    async fn warm_up(&self, language: Option<&str>) -> Result<(), String> {
        let wav = Bytes::from(pcm16_to_wav(&WARM_UP_SILENCE, UTTERANCE_SAMPLE_RATE));
        self.client
            .transcribe(wav, "audio/wav", language, None)
            .await
            .map(drop)
            .map_err(|e| e.to_string())
    }

    fn keepalive(&self, language: Option<&str>) -> std::time::Duration {
        self.client.stt_keepalive(language)
    }

    fn streams(&self, language: Option<&str>) -> bool {
        self.client.stt_streams(language)
    }

    fn min_part_ms(&self) -> Option<u32> {
        self.client.config().stt_part_ms
    }

    async fn stream(&self, language: Option<&str>) -> Result<SttStream, SpeechError> {
        self.client.stream_transcription(language).await
    }

    async fn synthesize(&self, text: &str, voice: Option<&str>) -> Result<AudioStream, String> {
        let stream =
            self.client.synthesize_stream(text, voice, None).await.map_err(|e| e.to_string())?;
        Ok(stream.map_err(|e| e.to_string()).boxed())
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %self.session_id))]
    async fn send_message(
        &self,
        to: Option<String>,
        text: String,
        own: bool,
    ) -> Result<Delivery, String> {
        let to = to.as_deref().unwrap_or(&self.session_id);
        if to != self.session_id {
            self.authorize(to).await?;
        }
        self.state.voice_reply(&self.ctx, to, text, own).await.map_err(|e| e.to_string())
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %self.session_id))]
    async fn interrupt(&self, to: Option<String>) -> Result<(), String> {
        let to = to.as_deref().unwrap_or(&self.session_id);
        if !self.permits(to).await {
            return Err(StatusCode::FORBIDDEN.to_string());
        }
        self.state
            .dispatch_interrupt(to, self.ctx.user_id)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %self.session_id))]
    async fn said_stop(&self, word: &str) {
        self.state.voice_said_stop(&self.ctx, word).await;
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %self.session_id))]
    async fn lost_on(&self, to: Option<&str>, text: &str) -> Option<String> {
        self.state.voice_lost_on(&self.ctx, to.unwrap_or(&self.session_id), text).await
    }

    async fn said_over(&self, text: &str) -> Option<String> {
        self.state.voice_said_over(&self.ctx, text).await
    }

    fn speaks(
        &self,
        conversation: &str,
        ticket: Option<i64>,
        device: Option<String>,
    ) -> Option<Floor> {
        let scope = self.ctx.user_id.to_string();
        let device: Option<String> =
            device.map(|d| d.chars().take(MAX_DEVICE_CHARS).filter(|c| !c.is_control()).collect());
        let session = self.course.follow.borrow().clone();
        *self.call.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(conversation.to_owned());
        tracing::info!(
            user_id = %self.ctx.user_id,
            session_id = %session,
            device = device.as_deref().unwrap_or_default(),
            again = ticket.is_some(),
            "voice call: a device speaks"
        );
        let conversations = Conversations::shared(self.state.bus());
        Some(conversations.speak(&scope, conversation, ticket, device, &session))
    }

    fn ends(&self, conversation: String) {
        let scope = self.ctx.user_id.to_string();
        Conversations::shared(self.state.bus()).end(&scope, &conversation);
    }

    async fn on_their_way(&self) -> Vec<OnItsWay> {
        self.state.voice_on_their_way(&self.ctx).await
    }

    fn publish(&self, event: Parting) {
        let scope = self.ctx.user_id.to_string();
        self.state.bus().publish_voice(match event {
            Parting::Lines { session: session_id, heard, lines } => {
                VoiceEvent::HandOff { scope, session_id, heard, lines }
            }
            Parting::Queued(Queued { id: note_id, session_id, text, urgent, replaces }) => {
                VoiceEvent::Queued { session_id, note_id, text, urgent, replaces }
            }
        });
    }

    async fn take_over(&self, conversation: &str, utterances: u32, again: bool) -> Claim {
        // Not the session: a conversation may move, or start to, while it runs.
        let scope = self.ctx.user_id.to_string();
        Conversations::shared(self.state.bus())
            .take_over(&scope, conversation, utterances, again)
            .await
    }

    fn desk(&self) -> Option<SharedDesk> {
        Some(self.course.desk.clone())
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn roster(&self) -> Vec<Named> {
        self.state.voice_roster(&self.ctx).await.unwrap_or_else(|err| {
            tracing::warn!(%err, "voice: could not list the sessions");
            Vec::new()
        })
    }

    async fn open_prompt(&self, session: &str) -> Option<bool> {
        self.state.voice_open_prompt(session).await
    }

    async fn in_turn(&self, session: &str) -> bool {
        self.state.voice_in_turn(session).await
    }

    async fn permits(&self, session: &str) -> bool {
        let pool = self.state.pool();
        cctui_server_kernel::authz::authorize_session_write(&self.ctx, session, pool).await.is_ok()
    }

    async fn heir(&self, session: &str) -> Option<Heir> {
        self.state.voice_heir(session).await
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn follow(&self, session: String) {
        if !self.permits(&session).await {
            return;
        }
        self.course.follow.send_replace(session.clone());
        let call = self.call.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(call) = call {
            let scope = self.ctx.user_id.to_string();
            Conversations::shared(self.state.bus()).follow(&scope, &call, &session);
        }
        let mut followed = self.course.followed.clone();
        let _ = tokio::time::timeout(FOLLOW_TIMEOUT, followed.wait_for(|s| *s == session)).await;
    }
}

impl<S: VoiceContext> ServerBackend<S> {
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn authorize(&self, session_id: &str) -> Result<(), String> {
        cctui_server_kernel::authz::authorize_session_write(
            &self.ctx,
            session_id,
            self.state.pool(),
        )
        .await
        .map_err(|status| status.to_string())?;
        self.state.authorize_reply(&self.ctx, session_id).await.map_err(|e| e.to_string())
    }
}

/// Who a voice socket was admitted as, and the credential its keepalive re-checks.
struct Admitted {
    ctx: AuthContext,
    credential: SocketCredential,
    multi: bool,
    /// The session spoken with, when it is not the one asked for.
    heir: Option<Named>,
}

/// A device that vanished takes nothing more, and says nothing: a write that
/// lasts longer ends the call there. As long as a daemon's socket gets.
///
/// The end of the writer is told by `gone`: the reader holds the other half of the
/// socket and would wait on.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn spawn_writer<K, C>(
    mut sink: K,
    mut rx: mpsc::Receiver<Outbound>,
    mut keepalive: Keepalive<C>,
    gone: tokio_util::sync::DropGuard,
) -> tokio::task::JoinHandle<()>
where
    K: futures_util::Sink<Message> + Unpin + Send + 'static,
    C: cctui_server_kernel::auth::CredentialCheck,
{
    tokio::spawn(async move {
        let _gone = gone;
        loop {
            let msg = tokio::select! {
                frame = rx.recv() => match frame {
                    Some(Outbound::Audio(bytes)) => Message::Binary(bytes),
                    Some(Outbound::Control(msg)) => match serde_json::to_string(&msg) {
                        Ok(json) => Message::Text(json.into()),
                        Err(_) => continue,
                    },
                    None => break,
                },
                () = keepalive.tick() => {
                    let checked = keepalive.close_if_lapsed(&mut sink);
                    if tokio::time::timeout(WRITE_TIMEOUT, checked).await != Ok(false) {
                        break;
                    }
                    Message::Ping(Vec::new().into())
                }
            };
            if !matches!(tokio::time::timeout(WRITE_TIMEOUT, sink.send(msg)).await, Ok(Ok(()))) {
                break;
            }
        }
    })
}

async fn read_socket(
    mut stream: impl futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
    inbound: mpsc::Sender<Inbound>,
    out: mpsc::Sender<Outbound>,
    closed: Arc<AtomicBool>,
) {
    let (mut part_next, mut peek_next, mut stop_next) = (false, false, false);
    while let Some(Ok(msg)) = stream.next().await {
        let item = match msg {
            Message::Binary(bytes) if bytes.len() >= 2 => {
                if std::mem::take(&mut peek_next) {
                    Inbound::Peek(bytes)
                } else if std::mem::take(&mut stop_next) {
                    Inbound::StopPeek(bytes)
                } else if std::mem::take(&mut part_next) {
                    Inbound::Part(bytes)
                } else {
                    Inbound::Audio(bytes)
                }
            }
            Message::Text(text) => match serde_json::from_str::<VoiceClientMsg>(&text) {
                Ok(VoiceClientMsg::Peek {}) => {
                    peek_next = true;
                    continue;
                }
                Ok(VoiceClientMsg::StopPeek {}) => {
                    stop_next = true;
                    continue;
                }
                Ok(VoiceClientMsg::Part {}) => {
                    part_next = true;
                    continue;
                }
                Ok(VoiceClientMsg::Ping {}) => {
                    // The loop may be busy for seconds. A full queue is itself
                    // sending the browser frames.
                    let _ = out.try_send(Outbound::Control(VoiceServerMsg::Pong {}));
                    continue;
                }
                Ok(VoiceClientMsg::UtteranceEnd {}) => Inbound::UtteranceEnd,
                Ok(c) => Inbound::Control(c),
                Err(err) => {
                    tracing::debug!(%err, "voice_ws: unreadable control frame");
                    continue;
                }
            },
            Message::Close(_) => {
                closed.store(true, Ordering::Relaxed);
                break;
            }
            _ => continue,
        };
        if inbound.send(item).await.is_err() {
            break;
        }
    }
}

/// What a session event means to the loop: a prompt echo starts a turn,
/// visible assistant prose is read out.
fn signal_of(event: &AgentEvent) -> Option<Signal> {
    if mainline::ends_turn(event) {
        return Some(Signal::TurnEnd);
    }
    if let Some(prompt) = mainline::prompt_of(event) {
        return Some(Signal::TurnStart(prompt.to_owned()));
    }
    match event {
        AgentEvent::Text { content, meta: false, kind: None, seq, .. } => {
            Some(Signal::Text(Block { content: content.clone(), seq: *seq }))
        }
        _ => None,
    }
}

fn voice_signal(event: VoiceEvent, session_id: &str) -> Option<Signal> {
    match event {
        VoiceEvent::Request { session_id: sid, request_id, user_text, .. } if sid == session_id => {
            Some(Signal::Request { id: request_id, user_text })
        }
        VoiceEvent::Delta { session_id: sid, item_id, delta } if sid == session_id => {
            Some(Signal::Delta { item: item_id, text: delta })
        }
        _ => None,
    }
}

/// What the user's call is told whatever session it is with; any other event
/// comes back.
fn call_signal(event: VoiceEvent, user: &str, course: &Following) -> Result<Signal, VoiceEvent> {
    match event {
        VoiceEvent::Queued { session_id, note_id: id, text, urgent, replaces }
            if course.concerns(&session_id) =>
        {
            Ok(Signal::Queued(Queued { id, session_id, text, urgent, replaces }))
        }
        VoiceEvent::HandOff { scope, session_id: session, heard, lines } if scope == user => {
            Ok(Signal::HandedOff { session, heard, lines })
        }
        VoiceEvent::Settled { scope, id, session_id: session, fate } if scope == user => {
            Ok(Signal::Settled { id, session, fate })
        }
        event => Err(event),
    }
}

/// The relay's side of [`Course`].
pub struct Following {
    desk: SharedDesk,
    follow: watch::Receiver<String>,
    followed: watch::Sender<String>,
}

impl Following {
    fn concerns(&self, session_id: &str) -> bool {
        self.desk.lock().unwrap_or_else(std::sync::PoisonError::into_inner).knows(session_id)
    }
}

/// Another session of the conversation: only its turns and what it finished saying.
fn aside_of(course: &Following, session_id: &str, event: &AgentEvent) -> Option<Signal> {
    if !course.desk.lock().unwrap_or_else(std::sync::PoisonError::into_inner).knows(session_id) {
        return None;
    }
    signal_of(event)
}

/// Holds the text watch of one session, so the daemon streams its deltas,
/// and the cluster-wide voice watch, so the gateway does.
struct Watched<'a, S> {
    state: &'a S,
    session_id: String,
    watcher: uuid::Uuid,
}

impl<'a, S: VoiceContext> Watched<'a, S> {
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn start(state: &'a S, session_id: String) -> Self {
        if state.bus().text_watch_inc(&session_id) {
            state.set_daemon_text_watch(&session_id, true).await;
        }
        let watched = Self { state, session_id, watcher: uuid::Uuid::new_v4() };
        watched.beacon(true);
        watched
    }

    fn beacon(&self, on: bool) {
        let session_id = self.session_id.clone();
        let watcher = self.watcher;
        let watch = VoiceEvent::Watch { session_id, watcher, on, lingers: false };
        self.state.bus().publish_voice(watch);
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn end(self) {
        self.beacon(false);
        if self.state.bus().text_watch_dec(&self.session_id) {
            self.state.set_daemon_text_watch(&self.session_id, false).await;
        }
    }
}

/// The session to stream instead.
async fn moved(course: &mut Following) -> String {
    if course.follow.changed().await.is_ok() {
        return course.follow.borrow_and_update().clone();
    }
    std::future::pending().await
}

/// What follows `from`, as the loop is told.
async fn heir_of<S: VoiceContext>(state: &S, from: &str) -> Option<Signal> {
    let heir = state.voice_heir(from).await?;
    Some(Signal::Superseded { from: from.to_owned(), heir })
}

/// Turns the bus traffic of the session followed into [`Signal`]s for the
/// loop until `cancel` fires.
async fn relay_signals<S: VoiceContext>(
    state: S,
    user: String,
    session_id: String,
    mut course: Following,
    signals: mpsc::Sender<Signal>,
    cancel: CancellationToken,
) {
    let mut server_rx = state.bus().subscribe_server();
    let mut voice_rx = state.bus().subscribe_voice();
    let mut watched = Watched::start(&state, session_id).await;
    let mut refresh = tokio::time::interval(VOICE_WATCH_REFRESH);
    loop {
        let from = watched.session_id.as_str();
        let mut superseded = None;
        let signal = tokio::select! {
            () = cancel.cancelled() => break,
            _ = refresh.tick() => {
                watched.beacon(true);
                // The bus may have dropped the news.
                superseded = Some(from.to_owned());
                None
            }
            to = moved(&mut course) => {
                if to != watched.session_id {
                    let next = Watched::start(&state, to.clone()).await;
                    std::mem::replace(&mut watched, next).end().await;
                }
                course.followed.send_replace(to);
                continue;
            }
            frame = voice_rx.recv() => match frame {
                Ok(event) => match call_signal(event, &user, &course) {
                    Ok(signal) => {
                        if signals.send(signal).await.is_err() {
                            break;
                        }
                        None
                    }
                    Err(event) => voice_signal(event, from).map(|s| (from.to_owned(), s)),
                },
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => break,
            },
            frame = server_rx.recv() => match frame {
                Ok(frame) => match &*frame.event {
                    ServerEvent::TextDelta { session_id: sid, item_id, delta } if sid == from => {
                        let signal = Signal::Delta { item: item_id.clone(), text: delta.clone() };
                        Some((sid.clone(), signal))
                    }
                    ServerEvent::Stream { session_id: sid, data } => {
                        let signal = if sid == from {
                            signal_of(data)
                        } else {
                            aside_of(&course, sid, data)
                        };
                        signal.map(|s| (sid.clone(), s))
                    }
                    ServerEvent::SessionSuperseded { from: old, .. } => {
                        superseded = Some(old.clone());
                        None
                    }
                    _ => None,
                },
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => break,
            },
        };
        if let Some(old) = superseded.filter(|old| course.concerns(old))
            && let Some(signal) = heir_of(&state, &old).await
            && signals.send(signal).await.is_err()
        {
            break;
        }
        let Some((session, signal)) = signal else { continue };
        let signal = Signal::Of { session, signal: Box::new(signal) };
        if signals.send(signal).await.is_err() {
            break;
        }
    }
    watched.end().await;
}

fn course(desk: Desk) -> (Course, Following) {
    let session = desk.focus().id.clone();
    let desk: SharedDesk = Arc::new(std::sync::Mutex::new(desk));
    let (follow_tx, follow_rx) = watch::channel(session.clone());
    let (followed_tx, followed_rx) = watch::channel(session);
    (
        Course { desk: desk.clone(), follow: follow_tx, followed: followed_rx },
        Following { desk, follow: follow_rx, followed: followed_tx },
    )
}

/// What a conversation of `ctx` talks through, and what its relay follows.
pub fn backend<S: VoiceContext>(
    state: S,
    session_id: String,
    ctx: AuthContext,
    client: SpeechClient,
    desk: Desk,
) -> (ServerBackend<S>, Following) {
    let (course, following) = course(desk);
    (ServerBackend { state, session_id, ctx, client, course, call: Arc::default() }, following)
}

async fn several<S: VoiceContext>(
    state: &S,
    ctx: &AuthContext,
    client: &SpeechClient,
    session_id: &str,
) -> Desk {
    let roster = state.voice_roster(ctx).await.unwrap_or_default();
    let config = client.config();
    let voices = match tokio::time::timeout(VOICES_TIMEOUT, client.voices(&config.tts_model)).await
    {
        Ok(Ok(all)) => other_voices(all, &config.tts_voice),
        _ => Vec::new(),
    };
    let focus = roster.iter().find(|s| s.id == session_id).cloned();
    let focus = focus.unwrap_or_else(|| Named {
        id: session_id.to_owned(),
        name: String::new(),
        helper: false,
    });
    Desk::new(focus, voices)
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %admitted.ctx.user_id)
)]
async fn handle_voice_ws<S: VoiceContext>(
    socket: WebSocket,
    state: S,
    admitted: Admitted,
    session_id: String,
    language: Option<String>,
) {
    let Admitted { ctx, credential, multi, heir } = admitted;
    let (sink, stream) = socket.split();
    let (keepalive, lapse) = Keepalive::new(KEEPALIVE, credential);
    let gone = CancellationToken::new();
    let writer_gone = gone.clone();
    let stream = stream.take_until(Box::pin(async move {
        tokio::select! {
            () = lapse.wait() => {}
            () = writer_gone.cancelled() => {}
        }
    }));
    let (out_tx, out_rx) = mpsc::channel::<Outbound>(256);
    let writer = spawn_writer(sink, out_rx, keepalive, gone.drop_guard());

    let client = match state.speech_client().await {
        Ok(c) => c,
        Err(err) => {
            let message = err.to_string();
            tracing::debug!(%session_id, %message, "voice_ws: speech unavailable");
            let _ = out_tx.send(Outbound::Control(VoiceServerMsg::Error { message })).await;
            drop(out_tx);
            let _ = writer.await;
            return;
        }
    };

    if let Some(Named { id: session_id, name, .. }) = heir {
        let session = VoiceServerMsg::Session { session_id, name, follows: true };
        let _ = out_tx.send(Outbound::Control(session)).await;
    }
    let desk = if multi {
        several(&state, &ctx, &client, &session_id).await
    } else {
        Desk::alone(Named { id: session_id.clone(), name: String::new(), helper: false })
    };
    let user = ctx.user_id.to_string();
    let (bus, scope) = (state.bus().clone(), user.clone());
    let closed = Arc::new(AtomicBool::new(false));
    let (backend, following) = backend(state.clone(), session_id.clone(), ctx, client, desk);
    let (in_tx, in_rx) = mpsc::channel(16);
    let (sig_tx, sig_rx) = mpsc::channel(256);
    let reader = tokio::spawn(read_socket(stream, in_tx, out_tx.clone(), closed.clone()));
    let cancel = CancellationToken::new();
    let relay = tokio::spawn(relay_signals(
        state,
        user,
        session_id.clone(),
        following,
        sig_tx,
        cancel.clone(),
    ));
    let call = backend.call.clone();
    let backend = Arc::new(backend);

    tracing::info!(%session_id, "voice call: connection opened");
    let prefs = Prefs { barge_in: true, language, merge_grace: MERGE_GRACE, ..Prefs::default() };
    run_voice_loop(backend, prefs, in_rx, sig_rx, out_tx)
        .instrument(tracing::info_span!("voice", session = %session_id))
        .await;

    reader.abort();
    let call = call.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(call) = call.filter(|_| closed.load(Ordering::Relaxed)) {
        Conversations::shared(&bus).closed(&scope, &call);
    }
    cancel.cancel();
    let _ = relay.await;
    writer.abort();
    tracing::info!(%session_id, "voice call: connection closed");
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_server_kernel::auth::Scope;
    use std::collections::BTreeSet;

    fn ctx(scopes: &[Scope], machine: bool) -> AuthContext {
        AuthContext {
            user_id: uuid::Uuid::new_v4(),
            key_id: uuid::Uuid::new_v4(),
            machine_id: machine.then(uuid::Uuid::new_v4),
            scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
            expires_at: None,
        }
    }

    /// A phone that vanished: its socket never finishes a write, and nothing comes from it.
    #[tokio::test(start_paused = true)]
    async fn a_socket_that_takes_nothing_ends_the_call() {
        let stuck = futures_util::sink::unfold((), |(), _: Message| {
            std::future::pending::<Result<(), std::convert::Infallible>>()
        });
        let credential = cctui_server_kernel::auth::AlwaysHolds;
        let (keepalive, _lapse) = Keepalive::new(KEEPALIVE, credential);
        let (out, rx) = mpsc::channel(4);
        let gone = CancellationToken::new();
        let silent = futures_util::stream::pending::<Result<Message, axum::Error>>()
            .take_until(Box::pin(gone.clone().cancelled_owned()));
        let _writer = spawn_writer(stuck, rx, keepalive, gone.drop_guard());
        let (inbound, mut heard) = mpsc::channel(4);
        let closed = Arc::new(AtomicBool::new(false));
        tokio::spawn(read_socket(silent, inbound, out.clone(), closed));
        for _ in 0..3 {
            out.send(Outbound::Audio(Bytes::from_static(b"speech"))).await.unwrap();
        }
        // The loop of a call ends when nothing more can come from the device.
        let end = tokio::time::timeout(WRITE_TIMEOUT * 3, async {
            while heard.recv().await.is_some() {}
        });
        end.await.expect("the reader stops with the writer");
        assert!(out.is_closed());
    }

    #[test]
    fn only_human_keys_with_read_may_open_the_socket() {
        let human = KeyKind::Human;
        assert_eq!(principal_permitted(&ctx(&[Scope::Read], false), &human), Ok(()));
        assert_eq!(principal_permitted(&ctx(&[Scope::Admin, Scope::Read], false), &human), Ok(()));
        assert_eq!(
            principal_permitted(&ctx(&[Scope::Dispatch], false), &human),
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            principal_permitted(&ctx(&[Scope::Read], true), &KeyKind::Machine),
            Err(StatusCode::FORBIDDEN)
        );
        for kind in [KeyKind::Dispatcher, KeyKind::Worker, KeyKind::Plugin("ghreview".into())] {
            assert_eq!(
                principal_permitted(&ctx(&[Scope::Read, Scope::Dispatch], false), &kind),
                Err(StatusCode::FORBIDDEN),
                "{kind:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_ping_is_answered_while_the_loop_is_busy() {
        let (in_tx, _in_rx) = mpsc::channel(1);
        let (out_tx, mut out_rx) = mpsc::channel(4);
        let ping = Message::Text(r#"{"type":"ping"}"#.into());
        read_socket(futures_util::stream::iter([Ok(ping)]), in_tx, out_tx, Arc::default()).await;
        assert_eq!(out_rx.recv().await, Some(Outbound::Control(VoiceServerMsg::Pong {})));
    }

    #[test]
    fn only_visible_assistant_prose_is_spoken_and_a_prompt_starts_a_turn() {
        let event = |content: &str, meta: bool, kind: Option<&str>| AgentEvent::Text {
            content: content.into(),
            meta,
            kind: kind.map(str::to_owned),
            operation: None,
            ts: 0,
            message_id: None,
            usage: None,
            seq: None,
            turn_id: None,
            degraded: false,
        };
        let text = |meta, kind| event("hi", meta, kind);
        assert_eq!(signal_of(&text(false, None)), Some(Signal::Text("hi".into())));
        assert_eq!(signal_of(&text(true, None)), None);
        assert_eq!(signal_of(&text(false, Some("thinking"))), None);
        assert_eq!(signal_of(&AgentEvent::TurnEnd { ts: 0, seq: None }), Some(Signal::TurnEnd));
        let annotation = |content: &str| event(content, true, Some("turn_annotation"));
        assert_eq!(signal_of(&annotation("turn_duration:5406")), Some(Signal::TurnEnd));
        assert_eq!(signal_of(&annotation("file_history:src/a.rs")), None);
        let prompt = "▷ User: <cctui-session-context voice=\"spoken\">\n</cctui-session-context>";
        let spoken = "<cctui-session-context voice=\"spoken\">\n</cctui-session-context>";
        assert_eq!(signal_of(&event(prompt, false, None)), Some(Signal::TurnStart(spoken.into())));
        let harness = event("▷ User: <task-notification>", true, None);
        assert_eq!(signal_of(&harness), Some(Signal::TurnStart("<task-notification>".into())));
        assert_eq!(signal_of(&event("▷ User: queued", true, Some("queue_op"))), None);
    }

    #[test]
    fn a_call_hears_only_its_own_sessions_and_its_own_user() {
        let named = |id: &str| Named { id: id.into(), name: id.into(), helper: false };
        let mut desk = Desk::new(named("w"), Vec::new());
        desk.fix(vec![(named("w"), None), (named("h"), None)]);
        let (_, following) = course(desk);
        let told = |event: VoiceEvent| call_signal(event, "me", &following).ok();
        let queued = |session: &str| VoiceEvent::Queued {
            session_id: session.into(),
            note_id: "n".into(),
            text: "Done.".into(),
            urgent: false,
            replaces: false,
        };
        assert!(matches!(told(queued("h")), Some(Signal::Queued(q)) if q.session_id == "h"));
        assert_eq!(told(queued("elsewhere")), None);
        let left = |scope: &str| VoiceEvent::HandOff {
            scope: scope.into(),
            session_id: "w".into(),
            heard: "One.".into(),
            lines: vec!["Two.".into()],
        };
        assert!(matches!(told(left("me")), Some(Signal::HandedOff { .. })));
        assert_eq!(told(left("somebody else")), None);
        let settled = |scope: &str| VoiceEvent::Settled {
            scope: scope.into(),
            id: uuid::Uuid::nil(),
            session_id: "elsewhere".into(),
            fate: cctui_server_kernel::bus::VoiceFate::Arrived,
        };
        assert!(matches!(told(settled("me")), Some(Signal::Settled { .. })));
        assert_eq!(told(settled("somebody else")), None);
    }

    #[test]
    fn only_this_sessions_gateway_traffic_reaches_the_loop() {
        let delta = |sid: &str| VoiceEvent::Delta {
            session_id: sid.into(),
            item_id: "gw:r:0".into(),
            delta: "Hi".into(),
        };
        assert_eq!(
            voice_signal(delta("s"), "s"),
            Some(Signal::Delta { item: "gw:r:0".into(), text: "Hi".into() })
        );
        assert_eq!(voice_signal(delta("other"), "s"), None);
        let request = VoiceEvent::Request {
            session_id: "s".into(),
            request_id: "r".into(),
            user_text: "go".into(),
            literals: Vec::new(),
        };
        assert_eq!(
            voice_signal(request, "s"),
            Some(Signal::Request { id: "r".into(), user_text: "go".into() })
        );
        let watcher = uuid::Uuid::nil();
        let watch = VoiceEvent::Watch { session_id: "s".into(), watcher, on: true, lingers: false };
        assert_eq!(voice_signal(watch, "s"), None);
    }
}
