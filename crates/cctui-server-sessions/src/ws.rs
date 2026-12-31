use axum::Json;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use cctui_server_kernel::store::client_purge;
use std::sync::Arc;

use cctui_proto::features::Feature;
use cctui_proto::ws::{AgentEvent, ServerEvent, TracedTuiCommand, TuiCommand};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};
use tracing::Instrument;

use crate::auth::{AuthContext, CredentialCheck, Keepalive, SocketCredential};
use crate::authz::{Shareable, shareable_owner};
use crate::client_scope;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::routes::hidden_owners::{self, HiddenSet, SessionPlacement};

/// Authorize a WS command against a session for the connected principal,
/// mirroring the HTTP ownership gate (`spawn.rs`/`admin.rs`): admins always
/// pass; everyone else must own the session (resolved via
/// `machine_uuid -> machines.user_id`).
///
/// A session whose owner can't be resolved
/// is denied for non-admins rather than leaked.
///
/// Returns `true` when permitted.
#[allow(clippy::too_long_first_doc_paragraph)]
pub async fn ws_owns_session<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
) -> bool {
    if ctx.is_admin() {
        return true;
    }
    // Reuse the exact same ownership query as the HTTP `Resource(Session)` guard
    // (`machine_uuid -> machines.user_id`) so the two transports never drift.
    // A DB error or unknown session resolves to "not owned".
    let owner = crate::authz::session_owner(session_id, state.pool()).await.unwrap_or_else(|e| {
        tracing::error!(%session_id, "db error (ws session authz): {e}");
        None
    });
    owner == Some(ctx.user_id)
}

/// The socket counterpart of a `Resource(Session, Write)` route: answering or
/// messaging a session drives its agent, which `read` alone must not allow.
pub async fn ws_drives_session<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
) -> bool {
    crate::authz::can_write(ctx) && ws_owns_session(state, ctx, session_id).await
}

// --- TUI WebSocket ---

/// A JSON-encoded [`ServerEvent`] queued on one socket's outbound channel.
pub(crate) type Frame = Arc<str>;
pub(crate) type FrameTx = mpsc::Sender<Frame>;

/// Encode and queue a socket-local event. `false` once the socket is gone.
async fn send_event(tx: &FrameTx, event: &ServerEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(json) => tx.send(json.into()).await.is_ok(),
        Err(err) => {
            tracing::warn!(%err, "failed to serialize ServerEvent");
            true
        }
    }
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn tui_ws<S: SessionsContext>(
    ws: WebSocketUpgrade,
    State(state): State<S>,
    headers: axum::http::HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    // CSWSH defense-in-depth: reject a cross-origin browser upgrade before auth.
    if !origin_permitted(state.config(), &headers) {
        return Err(StatusCode::FORBIDDEN);
    }

    // Browser WS upgrades are same-origin GETs that carry the `HttpOnly` auth
    // cookie automatically, so the token stays out of the query string (where it
    // would leak into access logs). `bearer_or_cookie` also accepts an
    // `Authorization` header for non-browser clients.
    let token = crate::auth::bearer_or_cookie(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let principal =
        state.auth_config().validate_principal(&token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let crate::auth::Principal { ctx: auth_ctx, kind, .. } = principal;
    let client = client_scope::key_of(&kind);
    if !crate::auth::human_reader(&auth_ctx, &kind) && !crate::auth::client_reader(&auth_ctx, &kind)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let credential = SocketCredential::new(state.auth_config().clone(), token, &auth_ctx);

    Ok(ws.on_upgrade(move |socket| handle_tui_ws(socket, state, auth_ctx, client, credential)))
}

pub use cctui_server_kernel::config::origin_permitted;

/// Mirrors the daemon socket's cadence (`routes/daemon.rs`) and stays well
/// under the gateway's idle timeout.
const TUI_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(20);

/// A program's key expires while its socket is open, so it is checked more often.
pub(crate) const CLIENT_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(5);

/// Besides forwarding events, the outbound pump sends a periodic `Ping`: a
/// browser that slept leaves a half-open socket that never errors on read, so
/// only a write failure retires this task and releases its relays. The paired
/// [`ServerEvent::Heartbeat`] carries the same tick to the browser, which cannot
/// observe a `Ping`; it is written per-socket here rather than broadcast, so it
/// reaches every client whether or not any daemon is online. Each tick also
/// re-checks the socket's credential, and closes the socket once it lapsed.
fn spawn_send_task<K, C>(
    mut sink: K,
    mut rx: mpsc::Receiver<Frame>,
    mut keepalive: Keepalive<C>,
) -> tokio::task::JoinHandle<()>
where
    K: futures_util::Sink<Message> + Unpin + Send + 'static,
    C: CredentialCheck,
{
    tokio::spawn(async move {
        loop {
            tokio::select! {
                frame = rx.recv() => {
                    let Some(frame) = frame else { break };
                    if sink.send(Message::Text((&*frame).into())).await.is_err() {
                        break;
                    }
                }
                () = keepalive.tick() => {
                    if keepalive.close_if_lapsed(&mut sink).await
                        || sink.send(Message::Ping(Vec::new().into())).await.is_err()
                    {
                        break;
                    }
                    let beat = serde_json::to_string(&ServerEvent::Heartbeat {})
                        .expect("Heartbeat serializes");
                    if sink.send(Message::Text(beat.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

#[must_use]
pub fn spawn_relay_task(
    mut receiver: broadcast::Receiver<AgentEvent>,
    session_id: String,
    event_tx: FrameTx,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let event = match receiver.recv().await {
                Ok(data) => ServerEvent::Stream { session_id: session_id.clone(), data },
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(session_id = %session_id, skipped = n, "TUI receiver lagged");
                    ServerEvent::Resync { session_id: Some(session_id.clone()) }
                }
            };
            if !send_event(&event_tx, &event).await {
                break;
            }
        }
    })
}

/// Dispatch a client-typed reply to the session's daemon and, when the client
/// opted in with a `client_msg_id`, ack the outcome back to this socket so the
/// UI can show a precise delivery state (sending → delivered / failed) instead
/// of optimistically assuming a sent frame was delivered.
async fn handle_message<S: SessionsContext>(
    state: &S,
    event_tx: &FrameTx,
    session_id: String,
    content: String,
    client_msg_id: Option<String>,
    picked: Option<Picked>,
    turn_id: Option<uuid::Uuid>,
) -> bool {
    match crate::followup_op::in_progress(state.pool(), &session_id).await {
        Ok(true) => {
            let reason = crate::followup_op::BUSY.to_owned();
            ack_message(event_tx, session_id, client_msg_id, Some(reason), None).await;
            return false;
        }
        Ok(false) => {}
        Err(e) => tracing::warn!(%e, %session_id, "follow-up check failed"),
    }
    // NoDaemon / NoAdapter are expected for sessions whose daemon is momentarily
    // offline — that is exactly the case the ack lets the client recover from.
    // A reply is not idempotent and a client that never saw its ack retries the
    // same turn. The claim is only a reservation here — it is confirmed below
    // if the dispatch succeeded and released if it did not, because a message
    // the daemon refused has to be dispatchable by the retry.
    let mut claimed = None;
    // Every attempt at a turn is one command: a server that was too slow to answer may have
    // handed the first to the daemon all the same.
    let command_id = turn_id.map_or_else(uuid::Uuid::new_v4, |turn_id| {
        crate::turn_dedupe::repeatable_id(&session_id, &turn_id.to_string())
    });
    if let Some(turn_id) = turn_id {
        let pool = state.pool();
        match crate::turn_dedupe::claim_for(pool, &session_id, turn_id, command_id).await {
            Ok(crate::turn_dedupe::Claim::Granted { token }) => claimed = Some((turn_id, token)),
            Ok(crate::turn_dedupe::Claim::AlreadyDispatched { command_id }) => {
                tracing::debug!(%session_id, %turn_id, "resend of an already dispatched turn");
                ack_message(event_tx, session_id, client_msg_id, None, Some(command_id)).await;
                return true;
            }
            Ok(crate::turn_dedupe::Claim::InFlight) => {
                tracing::debug!(%session_id, %turn_id, "turn is already being dispatched");
                let reason = "that message is still being delivered".to_owned();
                ack_message(event_tx, session_id, client_msg_id, Some(reason), None).await;
                return true;
            }
            // Dedupe is a guard against a second copy; losing it must not cost
            // the user the message itself.
            Err(e) => tracing::warn!(%e, %session_id, "claiming the turn failed"),
        }
    }
    let (content, taken) = if picked.as_ref().is_none_or(|p| p.options.is_none()) {
        crate::cold_hold::fold(state, &session_id, content).await
    } else {
        (content, crate::cold_hold::Taken::default())
    };
    if taken.brings_others() {
        // The command is the person's own: their words stay theirs when it arrives.
        crate::lending::others_speak(state.bus(), &session_id, None);
    }
    let dispatch =
        dispatch_reply_as(state, &session_id, content, picked, turn_id, command_id).await;
    crate::cold_hold::folded(state, taken, dispatch.is_ok()).await;
    let err_reason = dispatch.as_ref().err().map(|err| {
        use crate::bus::BusError;
        match err {
            BusError::NoDaemon(_) | BusError::NoAdapter | BusError::NotFound => {
                tracing::debug!(%session_id, ?err, "daemon dispatch skipped");
            }
            _ => tracing::warn!(%session_id, %err, "daemon dispatch failed"),
        }
        err.to_string()
    });
    if let Some((turn_id, token)) = claimed {
        if err_reason.is_none() {
            let _ =
                crate::turn_dedupe::confirm(state.pool(), &session_id, turn_id, token, command_id)
                    .await;
        } else {
            let _ = crate::turn_dedupe::release(state.pool(), &session_id, turn_id, token).await;
        }
    }
    let sent = err_reason.is_none();
    ack_message(event_tx, session_id, client_msg_id, err_reason, Some(command_id)).await;
    sent
}

/// A dictated reply goes out behind the marker telling the agent so; a spoken
/// prompt keeps its own.
fn reply_content(content: String, dictated: bool) -> String {
    use cctui_proto::injected::{dictated_prompt, is_dictated_prompt, is_spoken_prompt};
    if !dictated || is_spoken_prompt(&content) || is_dictated_prompt(&content) {
        return content;
    }
    dictated_prompt(&content)
}

/// Tracks `command_id`, then queues `command` toward the session's daemon.
///
/// The id is tracked before dispatch: a successful dispatch only means the
/// frame was queued, the adapter's `CommandResult` under it is the delivery
/// proof. A caller that reports a failed send itself forgets the id.
///
/// A command that wakes the session first withdraws a stop still owed to it. It
/// is owed again when the command reached no daemon: the session is as it was.
///
/// A reply that went out is kept until its result: see [`crate::unanswered`]. One that
/// did not is its caller's to send again.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn send_tracked<S: SessionsContext>(
    state: &S,
    session_id: &str,
    command_id: uuid::Uuid,
    command: cctui_proto::adapter::AdapterCommand,
) -> Result<(), crate::bus::BusError> {
    use cctui_proto::adapter::AdapterCommand::{Reply, Resume};
    let owed = matches!(command, Reply { .. } | Resume { .. })
        && crate::owed_stops::withdraw(state.pool(), session_id).await;
    let session = Some(session_id.to_owned());
    crate::commands::track_command(state.pending_commands(), command_id, session, None);
    let reply = matches!(command, Reply { .. }).then(|| crate::commands::SentReply {
        session_id: session_id.to_owned(),
        command: command.clone(),
        sent: std::time::Instant::now(),
    });
    let sent = crate::bus::dispatch(state, session_id, command).await;
    if let Some(reply) = reply.filter(|_| sent.is_ok()) {
        crate::commands::keep_reply(state.pending_commands(), command_id, reply);
    }
    if owed && matches!(sent, Err(crate::bus::BusError::NoDaemon(_))) {
        crate::owed_stops::note(state.pool(), &[session_id.to_owned()]).await;
    }
    sent
}

/// The answer for a command its daemon never got; `what` names it.
#[must_use]
pub fn undelivered(err: &crate::bus::BusError, what: &str) -> AppError {
    use crate::bus::BusError;
    let status = match err {
        BusError::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    let message = match err {
        BusError::Timeout => {
            format!("the daemon is not reading its connection; the {what} was not delivered")
        }
        _ => err.to_string(),
    };
    AppError::new(status, message)
}

/// The answer to a request whose command is on its way; the client awaits the
/// `CommandResult` under `command_id`.
pub fn dispatched(command_id: uuid::Uuid) -> (StatusCode, Json<cctui_proto::api::SpawnResponse>) {
    let sent = cctui_proto::api::SpawnResponse {
        command_id,
        status: "dispatched".into(),
        account: None,
        session_id: None,
    };
    (StatusCode::ACCEPTED, Json(sent))
}

/// The answer a person gave in a prompt's card.
pub struct Picked {
    /// `None`: they typed it.
    pub options: Option<Vec<Vec<usize>>>,
    /// `None` from a client that doesn't say, or of a prompt without one.
    pub prompt_id: Option<String>,
}

/// Queue `content` toward the session's daemon as a typed reply.
///
/// `command_id` is given: the daemon gives a reply it has had
/// under that id to the agent only once.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn dispatch_reply_as<S: SessionsContext>(
    state: &S,
    session_id: &str,
    content: String,
    picked: Option<Picked>,
    turn_id: Option<uuid::Uuid>,
    command_id: uuid::Uuid,
) -> Result<(), crate::bus::BusError> {
    let (ask_picks, prompt_id) = picked.map(|p| (p.options, p.prompt_id)).unwrap_or_default();
    let started = std::time::Instant::now();
    let spoken = cctui_proto::injected::is_spoken_prompt(&content);
    // Re-minted gateway env lets a reply-driven cold-resume of a hibernated
    // worker revive it with a fresh token; ignored when the worker is alive.
    let env = state.resume_env_for_session(session_id).await;
    reply_hop(spoken, session_id, command_id, "gateway env resolved", started);
    let dispatch = send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: false,
            text: content,
            ask_picks,
            prompt_id,
            env,
            command_id: Some(command_id),
            turn_id,
        },
    )
    .await;
    let hop = if dispatch.is_ok() { "handed to the daemon link" } else { "no daemon link took it" };
    reply_hop(spoken, session_id, command_id, hop, started);
    dispatch
}

/// One step of a reply's way to its daemon: info for a spoken prompt, whose
/// delivery latency is heard, debug for any other.
fn reply_hop(
    spoken: bool,
    session_id: &str,
    command_id: uuid::Uuid,
    hop: &str,
    started: std::time::Instant,
) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if spoken {
        tracing::info!(%session_id, %command_id, hop, ms, "voice delivery hop");
    } else {
        tracing::debug!(%session_id, %command_id, hop, ms, "reply delivery hop");
    }
}

/// Reports the outcome of one `Message` frame, when the client asked to be told.
/// `error` carries the refusal: an ack without one is the only thing a client
/// may read as delivered.
async fn ack_message(
    event_tx: &FrameTx,
    session_id: String,
    client_msg_id: Option<String>,
    error: Option<String>,
    command_id: Option<uuid::Uuid>,
) {
    let Some(client_msg_id) = client_msg_id else { return };
    let ack = ServerEvent::MessageAck {
        session_id,
        client_msg_id,
        ok: error.is_none(),
        error,
        command_id,
    };
    send_event(event_tx, &ack).await;
}

async fn handle_subscribe<S: SessionsContext>(
    session_id: String,
    state: &S,
    replays: &ReplayTx,
    event_tx: &FrameTx,
    sub_handles: &mut std::collections::HashMap<String, tokio::task::JoinHandle<()>>,
) {
    let handle = attach_session(state.bus(), replays, &session_id, event_tx).await;
    if let Some(handle) = handle {
        // The client re-subscribes on every focus change: a second relay for
        // the same session would deliver every event twice.
        if let Some(old) = sub_handles.insert(session_id, handle) {
            old.abort();
        }
    } else {
        tracing::debug!(session_id = %session_id, "tui_ws: session not in registry (historical)");
    }
}

/// Attaches the session's live stream, then asks the socket's relay for the
/// replay of its open prompts.
///
/// The replay's closing `PromptsReplayed` therefore goes out after the attach:
/// whatever is persisted once the client sees it reaches the socket live, so a
/// catch-up fetched from then on cannot miss an event. `None` when the session
/// has no live stream.
pub async fn attach_session(
    bus: &crate::bus::Bus,
    replays: &ReplayTx,
    session_id: &str,
    event_tx: &FrameTx,
) -> Option<tokio::task::JoinHandle<()>> {
    let receiver = bus.subscribe_session(session_id);
    if replays.send(session_id.to_owned()).await.is_err() {
        return None;
    }
    receiver.map(|r| spawn_relay_task(r, session_id.to_owned(), event_tx.clone()))
}

/// Subscribe replays a socket's server relay sends in line with live frames.
pub type ReplayTx = mpsc::Sender<String>;

pub struct Replays {
    pub store: crate::routes::permissions::SharedPermissionStore,
    pub requests: mpsc::Receiver<String>,
}

pub(crate) fn raised(p: crate::routes::permissions::PendingPermission) -> ServerEvent {
    ServerEvent::PermissionRequest {
        session_id: p.session_id,
        request_id: p.request_id,
        tool_name: p.tool_name,
        description: p.description,
        input_preview: p.input_preview,
        options: p.options,
    }
}

/// The open prompts of `only`, or of every session, as the frames that raised
/// them. The store is copied out so no send ever holds its guard.
#[tracing::instrument(target = "otel", skip_all)]
async fn pending_prompts(
    store: &crate::routes::permissions::SharedPermissionStore,
    only: Option<&str>,
) -> Vec<ServerEvent> {
    let wanted = |id: &str| only.is_none_or(|s| s == id);
    let (pending, asks, plans) = {
        let store = store.read().await;
        (store.list_pending(), store.list_asks(), store.list_plans())
    };
    let perms = pending.into_iter().filter(|p| wanted(&p.session_id)).map(raised);
    let asks =
        asks.into_iter().filter(|a| wanted(&a.session_id)).map(|a| ServerEvent::AskQuestion {
            session_id: a.session_id,
            question: a.question,
            questions: a.questions,
            preamble: a.preamble,
            prompt_id: a.prompt_id,
        });
    let plans =
        plans.into_iter().filter(|p| wanted(&p.session_id)).map(|p| ServerEvent::PlanRequest {
            session_id: p.session_id,
            plan: p.plan,
            preamble: p.preamble,
            prompt_id: p.prompt_id,
        });
    perms.chain(asks).chain(plans).collect()
}

/// Sends the session's open prompts, closed by `PromptsReplayed` so a client
/// can swap its held prompts for the replayed set in one step. `false` once
/// the socket is gone.
async fn replay_pending(
    store: &crate::routes::permissions::SharedPermissionStore,
    session_id: &str,
    event_tx: &FrameTx,
) -> bool {
    let mut prompts = pending_prompts(store, Some(session_id)).await;
    prompts.push(ServerEvent::PromptsReplayed { session_id: session_id.to_owned() });
    for event in &prompts {
        if !send_event(event_tx, event).await {
            return false;
        }
    }
    true
}

/// Sends every open prompt the socket may see, closed by `PromptsSynced`, then
/// relays live frames.
///
/// `receiver` must predate the snapshot: a prompt resolved after the read then
/// reaches the client as a resolution following its replay, never before it.
pub async fn sync_then_relay(
    receiver: broadcast::Receiver<crate::bus::ServerFrame>,
    mut filter: impl EventFilter,
    replays: Replays,
    event_tx: FrameTx,
) {
    for event in pending_prompts(&replays.store, None).await {
        if filter.allows(&event).await && !send_event(&event_tx, &event).await {
            return;
        }
    }
    if send_event(&event_tx, &ServerEvent::PromptsSynced {}).await {
        relay_server_frames(receiver, filter, replays, event_tx).await;
    }
}

#[allow(clippy::cognitive_complexity, clippy::too_many_arguments, clippy::too_many_lines)]
async fn run_tui_socket<S: SessionsContext>(
    mut stream: impl futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
    state: S,
    ctx: AuthContext,
    client: Option<(uuid::Uuid, SocketCredential)>,
    watches: crate::client_text::Watches,
    event_tx: FrameTx,
    replays: ReplayTx,
    text_watches: TextWatches,
    viewing: Viewing,
) {
    // Relay tasks keyed by session id, so a resubscribe replaces (not stacks)
    // the per-session relay and an unsubscribe can tear it down.
    let mut sub_handles: std::collections::HashMap<String, tokio::task::JoinHandle<()>> =
        std::collections::HashMap::new();
    // Sessions whose live terminal THIS socket is watching. Tracked
    // per-socket so a disconnect decrements the shared watcher refcount and the
    // daemon stops streaming to a browser that vanished without unwatching.
    let mut pty_watches: std::collections::HashSet<String> = std::collections::HashSet::new();
    // A program holds a session open, nobody looks at it. Only `Present` changes
    // this, and a client key may not send it.
    let mut away = client.is_some();

    while let Some(msg) = stream.next().await {
        let text = match msg {
            Ok(Message::Text(t)) => t,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        };

        let frame: TracedTuiCommand = match serde_json::from_str(&text) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(%err, "failed to parse TuiCommand");
                if client.is_some() {
                    let error = client_scope::UNKNOWN_COMMAND.to_owned();
                    send_event(&event_tx, &client_scope::refused(None, error)).await;
                }
                continue;
            }
        };
        let span = frame_span(&frame, cctui_telemetry::enabled());
        let cmd = frame.command;

        if let Some((key, credential)) = &client {
            // A program's key is checked on every command, not only at the next tick.
            if credential.standing().await == crate::auth::Standing::Lapsed {
                break;
            }
            if let Some(error) = client_scope::refusal(&state, *key, &cmd).await {
                tracing::debug!(%key, %error, "tui_ws: command of a client key refused");
                send_event(&event_tx, &client_scope::refused(Some(&cmd), error)).await;
                continue;
            }
        }

        if let Some(feature) = command_feature(&cmd)
            && !state.config().features.contains(feature)
        {
            tracing::debug!(%feature, user_id = %ctx.user_id, "tui_ws: command refused (feature off)");
            continue;
        }

        match cmd {
            TuiCommand::Subscribe { session_id } => {
                // Only stream a session this principal owns (admin bypasses).
                // Pending-ask/permission replay lives inside handle_subscribe,
                // so gating here keeps the whole replay path owner-scoped too.
                if !ws_owns_session(&state, &ctx, &session_id).await {
                    tracing::debug!(session_id = %session_id, user_id = %ctx.user_id, "tui_ws: subscribe denied (not owner)");
                    continue;
                }
                let fresh = held(&viewing).insert(session_id.clone());
                if fresh {
                    let first = state.bus().view_watch_inc(&session_id);
                    if away {
                        state.bus().view_away(&session_id, true);
                    }
                    if first || !away {
                        crate::session_viewers::changed(&state, std::slice::from_ref(&session_id))
                            .await;
                    }
                }
                handle_subscribe(session_id, &state, &replays, &event_tx, &mut sub_handles).await;
            }
            TuiCommand::Unsubscribe { session_id } => {
                let was_viewing = held(&viewing).remove(&session_id);
                if was_viewing {
                    stop_viewing(&state, &session_id, away).await;
                }
                // Tear down this session's relay task so it stops delivering
                // events to this socket.
                if let Some(handle) = sub_handles.remove(&session_id) {
                    handle.abort();
                }
            }
            TuiCommand::WatchTerminal { session_id, watch } => {
                if !ws_owns_session(&state, &ctx, &session_id).await {
                    tracing::debug!(session_id = %session_id, user_id = %ctx.user_id, "tui_ws: watch-terminal denied (not owner)");
                    continue;
                }
                if toggle(&mut pty_watches, &session_id, watch) {
                    count_watch(&state, Streamed::Terminal, &session_id, watch).await;
                }
            }
            TuiCommand::WatchText { session_id, watch } => {
                if !ws_owns_session(&state, &ctx, &session_id).await {
                    tracing::debug!(session_id = %session_id, user_id = %ctx.user_id, "tui_ws: watch-text denied (not owner)");
                    continue;
                }
                watch_text(&state, &text_watches, &watches, &session_id, watch).await;
            }
            message @ TuiCommand::Message { .. } => {
                let by_key = client.is_some();
                on_message(&state, &ctx, &event_tx, message, by_key).instrument(span).await;
            }
            TuiCommand::Present { present } => {
                if away == present {
                    away = !present;
                    let viewed: Vec<String> = held(&viewing).iter().cloned().collect();
                    for session_id in &viewed {
                        state.bus().view_away(session_id, away);
                    }
                    crate::session_viewers::changed(&state, &viewed).await;
                }
            }
            response @ TuiCommand::PermissionResponse { .. } => {
                if let Err(error) =
                    on_permission_response(&state, &ctx, response.clone()).instrument(span).await
                {
                    send_event(&event_tx, &client_scope::refused(Some(&response), error.into()))
                        .await;
                    if error == "permission_requires_terminal"
                        && let TuiCommand::PermissionResponse { session_id, request_id, .. } =
                            response
                    {
                        let pending =
                            state.permission_store().read().await.find(&session_id, &request_id);
                        if let Some(pending) = pending {
                            send_event(&event_tx, &raised(pending)).await;
                        }
                    }
                }
            }
        }
    }

    for (_, handle) in sub_handles {
        handle.abort();
    }
    let viewed = std::mem::take(&mut *held(&viewing));
    for session_id in viewed {
        stop_viewing(&state, &session_id, away).await;
    }
    // Decrement every terminal this socket still watched so a browser that
    // closed the tab (or dropped) releases the daemon PTY stream.
    for session_id in pty_watches {
        count_watch(&state, Streamed::Terminal, &session_id, false).await;
    }
    let open_texts = std::mem::take(&mut *held(&text_watches));
    for session_id in open_texts {
        count_watch(&state, Streamed::Text, &session_id, false).await;
    }
}

async fn on_message<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    event_tx: &FrameTx,
    message: TuiCommand,
    by_key: bool,
) {
    let TuiCommand::Message {
        session_id,
        content,
        client_msg_id,
        ask_picks,
        prompt_id,
        turn_id,
        dictated,
        typed,
        followup,
    } = message
    else {
        return;
    };
    if !ws_drives_session(state, ctx, &session_id).await {
        tracing::debug!(session_id = %session_id, user_id = %ctx.user_id, "tui_ws: message denied (not owner or no write scope)");
        // Ack the failure when the client opted in, so it doesn't
        // hang waiting on a delivery state for a denied send.
        ack_message(event_tx, session_id, client_msg_id, Some("forbidden".into()), None).await;
        return;
    }
    if let Err(e) = crate::routes::sessions::authorize_reply(state, ctx, &session_id).await {
        ack_message(event_tx, session_id, client_msg_id, Some(e.to_string()), None).await;
        return;
    }
    let sent_by_key = match note_sender(
        state,
        &session_id,
        &message_key(turn_id, client_msg_id.as_deref()),
        &content,
        by_key,
    )
    .await
    {
        Ok(turn) => turn,
        Err(e) => {
            ack_message(event_tx, session_id, client_msg_id, Some(e.to_string()), None).await;
            return;
        }
    };
    let content = reply_content(content, dictated);
    let key = turn_id.map(|t| t.to_string()).or_else(|| client_msg_id.clone());
    let msg = crate::auto_followup::cold::Message {
        text: &content,
        ask_picks: ask_picks.as_deref(),
        key: key.as_deref(),
    };
    let routed =
        crate::auto_followup::cold::route_live(state, ctx, &session_id, followup, msg).await;
    match routed {
        Ok(None) => {}
        Ok(Some(followed)) => {
            let command = Some(followed.command_id);
            ack_message(event_tx, session_id, client_msg_id, None, command).await;
            return;
        }
        Err(e) => {
            let error = Some(e.to_string());
            if let Some(turn) = sent_by_key {
                client_purge::unsent(state.pool(), &session_id, turn).await;
            }
            ack_message(event_tx, session_id, client_msg_id, error, None).await;
            return;
        }
    }
    if !by_key {
        let key = key.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        crate::lending::heard(state, ctx, &session_id, &content, typed, true, &key).await;
    }
    let id = session_id.clone();
    let answers = ask_picks.is_some() || prompt_id.is_some();
    let picked = answers.then_some(Picked { options: ask_picks, prompt_id });
    let sent =
        handle_message(state, event_tx, session_id, content, client_msg_id, picked, turn_id).await;
    if let Some(turn) = sent_by_key.filter(|_| !sent) {
        client_purge::unsent(state.pool(), &id, turn).await;
    }
}

/// What a resend of the same message has in common with it.
fn message_key(turn_id: Option<uuid::Uuid>, client_msg_id: Option<&str>) -> String {
    turn_id
        .map(|t| t.to_string())
        .or_else(|| client_msg_id.map(str::to_owned))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
}

/// Notes who says `content`, before it is sent; the record of a client key's.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn note_sender<S: SessionsContext>(
    state: &S,
    session_id: &str,
    key: &str,
    content: &str,
    by_key: bool,
) -> Result<Option<uuid::Uuid>, AppError> {
    let turn = by_key.then(|| crate::turn_dedupe::repeatable_id(session_id, key));
    if let Some(turn) = turn {
        client_purge::record(state.pool(), session_id, turn, content).await?;
    } else {
        client_purge::touched(state.pool(), session_id).await;
    }
    crate::client_purge::refuse_while_deleting(state.pool(), session_id).await?;
    Ok(turn)
}

pub async fn on_permission_response<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    response: TuiCommand,
) -> Result<(), &'static str> {
    let TuiCommand::PermissionResponse {
        session_id,
        request_id,
        behavior,
        option_id,
        require_bound,
    } = response
    else {
        return Err("Expected a permission response");
    };
    if !ws_drives_session(state, ctx, &session_id).await {
        tracing::debug!(session_id = %session_id, user_id = %ctx.user_id, "tui_ws: permission-response denied (not owner or no write scope)");
        return Err("Permission response forbidden");
    }
    tracing::info!(
        session_id = %session_id,
        request_id = %request_id,
        behavior = %behavior,
        "TUI permission response received"
    );
    client_purge::touched(state.pool(), &session_id).await;
    let allow = {
        let b = behavior.to_ascii_lowercase();
        b.starts_with("allow") || b == "accept" || b == "approved"
    };
    let parked = take_permission(state.permission_store(), &session_id, &request_id).await?;
    crate::open_prompts::deliver(
        state,
        session_id,
        request_id,
        allow,
        option_id,
        parked,
        require_bound,
    )
    .await
    .map_err(|error| match error {
        crate::bus::BusError::PermissionUnbound => "permission_unbound",
        _ => "Permission response could not be delivered",
    })
}

/// The consumer span of a session-mutating client frame, continuing the
/// client's trace when the frame carries a `traceparent`.
fn frame_span(frame: &TracedTuiCommand, traced: bool) -> tracing::Span {
    let (name, session_id) = match &frame.command {
        TuiCommand::Message { session_id, .. } => ("ws.message", session_id),
        TuiCommand::PermissionResponse { session_id, .. } => ("ws.permission_response", session_id),
        _ => return tracing::Span::none(),
    };
    if !traced {
        return tracing::Span::none();
    }
    let span = tracing::info_span!(
        "ws.receive",
        otel.name = name,
        otel.kind = "consumer",
        messaging.system = "cctui-ws",
        messaging.operation = "process",
        code.function.name = "run_tui_socket",
        cctui.session_id = %session_id,
    );
    if let Some(traceparent) = frame.traceparent.as_deref() {
        cctui_telemetry::set_parent(&span, traceparent, None);
    }
    span
}

async fn stop_viewing<S: SessionsContext>(state: &S, session_id: &str, away: bool) {
    if away {
        state.bus().view_away(session_id, false);
    }
    if state.bus().view_watch_dec(session_id) {
        crate::session_viewers::closed(state, session_id).await;
    }
}

/// Sessions whose streamed assistant text THIS socket receives, shared with
/// its relay task so only a watching socket is handed the deltas.
pub(crate) type TextWatches = Arc<std::sync::Mutex<std::collections::HashSet<String>>>;

/// Sessions THIS socket has open, shared with its relay task.
pub type Viewing = Arc<std::sync::Mutex<std::collections::HashSet<String>>>;

fn held(
    sessions: &std::sync::Mutex<std::collections::HashSet<String>>,
) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
    sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a socket can ask a session's daemon to stream.
#[derive(Clone, Copy)]
enum Streamed {
    Terminal,
    Text,
}

/// Adds or removes one socket's watch; `false` when it already stood so.
fn toggle(watches: &mut std::collections::HashSet<String>, session_id: &str, watch: bool) -> bool {
    if watch { watches.insert(session_id.to_owned()) } else { watches.remove(session_id) }
}

/// Turns one reader's watch of a session's text on or off, at the daemon and at
/// the gateway (`watches`).
pub(crate) async fn watch_text<S: SessionsContext>(
    state: &S,
    text_watches: &TextWatches,
    watches: &crate::client_text::Watches,
    session_id: &str,
    watch: bool,
) {
    let changed = toggle(&mut held(text_watches), session_id, watch);
    if changed {
        let _ = watches.send((session_id.to_owned(), watch)).await;
        count_watch(state, Streamed::Text, session_id, watch).await;
    }
}

/// Counts one socket's watch in or out. Ref-count per session is on the bus;
/// only the 0↔1 edge tells the daemon to start/stop.
async fn count_watch<S: SessionsContext>(state: &S, what: Streamed, session_id: &str, watch: bool) {
    let bus = state.bus();
    let edge = match (what, watch) {
        (Streamed::Terminal, true) => bus.pty_watch_inc(session_id),
        (Streamed::Terminal, false) => bus.pty_watch_dec(session_id),
        (Streamed::Text, true) => bus.text_watch_inc(session_id),
        (Streamed::Text, false) => bus.text_watch_dec(session_id),
    };
    if !edge {
        return;
    }
    match what {
        Streamed::Terminal => set_daemon_pty_watch(state, session_id, watch).await,
        Streamed::Text => set_daemon_text_watch(state, session_id, watch).await,
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set_daemon_text_watch<S: SessionsContext>(state: &S, session_id: &str, watch: bool) {
    let dispatch = crate::bus::dispatch(
        state,
        session_id,
        cctui_proto::adapter::AdapterCommand::WatchText { local_id: session_id.to_owned(), watch },
    )
    .await;
    if let Err(err) = dispatch {
        tracing::debug!(%session_id, watch, %err, "watch-text daemon dispatch skipped");
    }
}

/// Claim a pending request and retain it for recovery if dispatch fails.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub(crate) async fn take_permission(
    store: &crate::routes::permissions::SharedPermissionStore,
    session_id: &str,
    request_id: &str,
) -> Result<crate::routes::permissions::PendingPermission, &'static str> {
    let mut store = store.write().await;
    let pending = store.find(session_id, request_id).ok_or("permission_not_pending")?;
    if pending.tool_name == cctui_proto::adapter::TERMINAL_PERMISSION_TOOL {
        return Err("permission_requires_terminal");
    }
    store.claim(session_id, request_id);
    drop(store);
    Ok(pending)
}

/// The switchable feature a browser command belongs to; `None` is core.
#[must_use]
pub const fn command_feature(cmd: &TuiCommand) -> Option<Feature> {
    match cmd {
        TuiCommand::WatchTerminal { .. } => Some(Feature::Terminal),
        _ => None,
    }
}

/// Tell the session's daemon to start/stop relaying its PTY. Best-effort: a
/// session whose daemon is momentarily offline just gets no stream (the browser
/// re-sends `watch` on reconnect), so `NoDaemon`/`NotFound` are logged at debug.
async fn set_daemon_pty_watch<S: SessionsContext>(state: &S, session_id: &str, watch: bool) {
    let dispatch = crate::bus::dispatch(
        state,
        session_id,
        cctui_proto::adapter::AdapterCommand::WatchPty { local_id: session_id.to_owned(), watch },
    )
    .await;
    if let Err(err) = dispatch {
        tracing::debug!(%session_id, watch, %err, "watch-terminal daemon dispatch skipped");
    }
}

/// The resource whose owner may receive an event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Owned {
    Session(String),
    User(uuid::Uuid),
    Machine(uuid::Uuid),
    Account(uuid::Uuid),
    Dispatcher(uuid::Uuid),
}

impl Owned {
    const fn share_type(&self) -> Option<&'static str> {
        match self {
            Self::Session(_) | Self::User(_) => None,
            Self::Machine(_) => Some("machine"),
            Self::Account(_) => Some("account"),
            Self::Dispatcher(_) => Some("dispatcher"),
        }
    }

    const fn uuid(&self) -> Option<uuid::Uuid> {
        match self {
            Self::Session(_) | Self::User(_) => None,
            Self::Machine(id) | Self::Account(id) | Self::Dispatcher(id) => Some(*id),
        }
    }
}

/// Who a broadcast event reaches besides admins.
#[derive(Debug, PartialEq, Eq)]
pub enum Audience {
    Everyone,
    OwnerOf(Owned),
    /// The owner plus users holding a live `resource_shares` grant on it.
    SharedWith(Owned),
    AdminsOnly,
}

/// Exhaustive on purpose: a new variant must declare who may see it.
#[must_use]
pub fn audience(event: &ServerEvent) -> Audience {
    use Audience::{AdminsOnly, Everyone, OwnerOf, SharedWith};
    let session = |id: &str| OwnerOf(Owned::Session(id.to_owned()));
    match event {
        ServerEvent::Stream { session_id, .. }
        | ServerEvent::Status { session_id, .. }
        | ServerEvent::SessionDeregistered { session_id }
        | ServerEvent::PermissionRequest { session_id, .. }
        | ServerEvent::PermissionResolved { session_id, .. }
        | ServerEvent::AskQuestion { session_id, .. }
        | ServerEvent::AskResolved { session_id }
        | ServerEvent::PlanRequest { session_id, .. }
        | ServerEvent::PlanResolved { session_id }
        | ServerEvent::PromptsReplayed { session_id }
        | ServerEvent::PtyChunk { session_id, .. }
        | ServerEvent::SignInLink { session_id, .. }
        | ServerEvent::TextDelta { session_id, .. }
        | ServerEvent::ToolCallBlocked { session_id, .. }
        | ServerEvent::GuardStepState { session_id, .. }
        | ServerEvent::SessionEnded { session_id, .. }
        | ServerEvent::MessageAck { session_id, .. }
        | ServerEvent::SoftLimitReached { session_id, .. }
        | ServerEvent::SoftLimitCleared { session_id }
        | ServerEvent::UserActions { session_id, .. }
        | ServerEvent::VoiceCallsChanged { session_id }
        | ServerEvent::SessionOutcome { session_id, .. } => session(session_id),
        ServerEvent::SessionRegistered { session: s } => session(&s.id),
        ServerEvent::SessionSuperseded { from, .. } | ServerEvent::FollowupFailed { from, .. } => {
            session(from)
        }
        ServerEvent::CommandResult { session_id, .. } => {
            session_id.as_deref().map_or(AdminsOnly, session)
        }
        ServerEvent::ArchiveManifest { machine_id, .. }
        | ServerEvent::ArchiveUploaded { machine_id, .. } => OwnerOf(Owned::Machine(*machine_id)),
        ServerEvent::MachineLiveness { machine_id, .. }
        | ServerEvent::MachineResources { machine_id, .. } => {
            SharedWith(Owned::Machine(*machine_id))
        }
        ServerEvent::AccountUsage { account_id, .. }
        | ServerEvent::LimitResetRedeemed { account_id, .. } => {
            SharedWith(Owned::Account(*account_id))
        }
        ServerEvent::DispatcherLiveness { dispatcher_id, .. } => {
            SharedWith(Owned::Dispatcher(*dispatcher_id))
        }
        ServerEvent::RoomMembers { user_id, .. }
        | ServerEvent::CctuiverseChanged { user_id, .. }
        | ServerEvent::HiddenOwnersChanged { user_id }
        | ServerEvent::LendingChanged { user_id, .. }
        | ServerEvent::NotificationsUnread { user_id, .. } => OwnerOf(Owned::User(*user_id)),
        ServerEvent::Notification { notification } => OwnerOf(Owned::User(notification.user_id)),
        ServerEvent::GithubEvent { .. } => AdminsOnly,
        ServerEvent::ScheduledLaunch { user_id, .. } => {
            user_id.map_or(AdminsOnly, |u| OwnerOf(Owned::User(u)))
        }
        ServerEvent::Event { event } => event_audience(event),
        ServerEvent::Heartbeat {} | ServerEvent::Resync { .. } | ServerEvent::PromptsSynced {} => {
            Everyone
        }
    }
}

/// The REST visibility rule, per frame.
///
/// `system.*` is admin-only, otherwise the session owner, else whoever the
/// machine is shared with, else the event's own user.
fn event_audience(event: &cctui_proto::api::events::EventRecord) -> Audience {
    use Audience::{AdminsOnly, OwnerOf, SharedWith};
    if crate::events::is_system_kind(&event.kind) {
        return AdminsOnly;
    }
    if let Some(session_id) = &event.session_id {
        return OwnerOf(Owned::Session(session_id.clone()));
    }
    if let Some(machine_id) = event.machine_id {
        return SharedWith(Owned::Machine(machine_id));
    }
    event.user_id.map_or(AdminsOnly, |u| OwnerOf(Owned::User(u)))
}

/// Resolves the owning user of a resource; `None` when unknown.
pub trait OwnerLookup: Sync {
    fn owner(&self, owned: &Owned) -> impl Future<Output = Option<uuid::Uuid>> + Send;
    fn shared_with(&self, owned: &Owned, user: uuid::Uuid) -> impl Future<Output = bool> + Send;
}

impl OwnerLookup for sqlx::PgPool {
    async fn owner(&self, owned: &Owned) -> Option<uuid::Uuid> {
        let found = match owned {
            Owned::Session(id) => crate::authz::session_owner(id, self).await,
            Owned::User(id) => Ok(Some(*id)),
            Owned::Machine(id) => shareable_owner(Shareable::Machine, *id, self).await,
            Owned::Account(id) => shareable_owner(Shareable::Account, *id, self).await,
            Owned::Dispatcher(id) => shareable_owner(Shareable::Dispatcher, *id, self).await,
        };
        found.unwrap_or_else(|e| {
            tracing::error!(?owned, "db error (ws event authz): {e}");
            None
        })
    }

    async fn shared_with(&self, owned: &Owned, user: uuid::Uuid) -> bool {
        let (Some(kind), Some(id)) = (owned.share_type(), owned.uuid()) else { return false };
        crate::routes::shares::granted(self, kind, id, user).await.unwrap_or_else(|e| {
            tracing::error!(?owned, "db error (ws event share authz): {e}");
            false
        })
    }
}

pub const OWNER_TTL: std::time::Duration = std::time::Duration::from_mins(1);
const UNKNOWN_OWNER_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const OWNER_CACHE_MAX: usize = 4096;

/// Per-socket memo of resource owners, so a busy session costs one lookup per
/// socket per TTL instead of one per event.
#[derive(Default)]
pub struct OwnerCache {
    entries: Memo<Option<uuid::Uuid>>,
    grants: Memo<bool>,
}

/// Each answer with the time it expires.
type Memo<V> = std::collections::HashMap<Owned, (V, tokio::time::Instant)>;

/// The memoized answer, or `look`'s, kept for [`OWNER_TTL`] when `known`.
async fn memoized<V: Copy + Send>(
    map: &mut Memo<V>,
    owned: &Owned,
    known: fn(&V) -> bool,
    look: impl Future<Output = V> + Send,
) -> V {
    let now = tokio::time::Instant::now();
    if let Some(&(cached, expires)) = map.get(owned)
        && expires > now
    {
        return cached;
    }
    let found = look.await;
    if map.len() >= OWNER_CACHE_MAX {
        map.retain(|_, (_, expires)| *expires > now);
        if map.len() >= OWNER_CACHE_MAX {
            map.clear();
        }
    }
    let ttl = if known(&found) { OWNER_TTL } else { UNKNOWN_OWNER_TTL };
    map.insert(owned.clone(), (found, now + ttl));
    found
}

impl OwnerCache {
    async fn owner(&mut self, owned: &Owned, lookup: &impl OwnerLookup) -> Option<uuid::Uuid> {
        memoized(&mut self.entries, owned, Option::is_some, lookup.owner(owned)).await
    }

    /// Whether `user` holds a live share grant on `owned`, memoized per socket.
    async fn shared_with(
        &mut self,
        owned: &Owned,
        user: uuid::Uuid,
        lookup: &impl OwnerLookup,
    ) -> bool {
        memoized(&mut self.grants, owned, |granted| *granted, lookup.shared_with(owned, user)).await
    }

    fn forget(&mut self, owned: &Owned) {
        self.entries.remove(owned);
    }
}

/// Decides whether a server-wide event may reach one socket's principal.
pub trait EventFilter: Send {
    fn allows(&mut self, event: &ServerEvent) -> impl Future<Output = bool> + Send;
}

/// Admins see everything; everyone else only events whose resource they own.
/// An event without a resolvable owner is denied.
pub struct OwnerFilter<L> {
    is_admin: bool,
    user_id: uuid::Uuid,
    lookup: L,
    cache: OwnerCache,
}

/// Notifications are personal: not even an admin sees another user's.
fn recipient(event: &ServerEvent) -> Option<uuid::Uuid> {
    match event {
        ServerEvent::Notification { notification } => Some(notification.user_id),
        ServerEvent::NotificationsUnread { user_id, .. } => Some(*user_id),
        _ => None,
    }
}

impl<L: OwnerLookup + Send> EventFilter for OwnerFilter<L> {
    async fn allows(&mut self, event: &ServerEvent) -> bool {
        if let Some(user_id) = recipient(event) {
            return user_id == self.user_id;
        }
        if self.is_admin {
            return true;
        }
        match audience(event) {
            Audience::Everyone => true,
            Audience::AdminsOnly => false,
            Audience::OwnerOf(owned) => {
                // A (re)registration may have moved the session to another machine.
                if matches!(event, ServerEvent::SessionRegistered { .. }) {
                    self.cache.forget(&owned);
                }
                let resolved = self.cache.owner(&owned, &self.lookup).await;
                if matches!(event, ServerEvent::SessionDeregistered { .. }) {
                    self.cache.forget(&owned);
                }
                resolved == Some(self.user_id)
            }
            Audience::SharedWith(owned) => {
                self.cache.owner(&owned, &self.lookup).await == Some(self.user_id)
                    || self.cache.shared_with(&owned, self.user_id, &self.lookup).await
            }
        }
    }
}

/// Streamed text reaches only a socket that asked for that session's; every
/// other event is the inner filter's call.
struct TextScoped<F> {
    inner: F,
    watches: TextWatches,
}

impl<F: EventFilter> EventFilter for TextScoped<F> {
    async fn allows(&mut self, event: &ServerEvent) -> bool {
        if let ServerEvent::TextDelta { session_id, .. } = event
            && !held(&self.watches).contains(session_id)
        {
            return false;
        }
        self.inner.allows(event).await
    }
}

/// The viewer's hidden set and where a session runs, for [`HiddenScoped`].
pub trait HiddenLookup: Sync {
    fn hidden(&self, viewer: uuid::Uuid) -> impl Future<Output = Arc<HiddenSet>> + Send;
    fn placement(&self, session_id: &str) -> impl Future<Output = Option<SessionPlacement>> + Send;
    fn forget(&self, viewer: uuid::Uuid);
}

impl HiddenLookup for sqlx::PgPool {
    async fn hidden(&self, viewer: uuid::Uuid) -> Arc<HiddenSet> {
        hidden_owners::hidden_set(self, viewer).await.unwrap_or_else(|e| {
            tracing::error!(%viewer, "db error (ws hidden owners): {e}");
            Arc::default()
        })
    }

    async fn placement(&self, session_id: &str) -> Option<SessionPlacement> {
        hidden_owners::placement(self, session_id).await.unwrap_or_else(|e| {
            tracing::error!(%session_id, "db error (ws session placement): {e}");
            None
        })
    }

    fn forget(&self, viewer: uuid::Uuid) {
        hidden_owners::invalidate(viewer);
    }
}

/// An admin's socket skips the events of sessions they hide, except the ones
/// it has open; a hidden-list change reaches only its own user, and refreshes
/// this pod's copy when it was made on another.
pub struct HiddenScoped<F, L> {
    inner: F,
    is_admin: bool,
    viewer: uuid::Uuid,
    lookup: L,
    viewing: Viewing,
    placements: Memo<Option<SessionPlacement>>,
}

impl<F: Send, L: HiddenLookup + Send> HiddenScoped<F, L> {
    async fn hides(&mut self, event: &ServerEvent) -> bool {
        let Audience::OwnerOf(Owned::Session(id)) = audience(event) else { return false };
        if held(&self.viewing).contains(&id) {
            return false;
        }
        let set = self.lookup.hidden(self.viewer).await;
        if set.is_empty() {
            return false;
        }
        let owned = Owned::Session(id.clone());
        if matches!(event, ServerEvent::SessionRegistered { .. }) {
            self.placements.remove(&owned);
        }
        let placement = self.placement(&owned, &id).await;
        if matches!(event, ServerEvent::SessionDeregistered { .. }) {
            self.placements.remove(&owned);
        }
        placement.is_some_and(|p| set.hides(p))
    }

    async fn placement(&mut self, owned: &Owned, id: &str) -> Option<SessionPlacement> {
        let look = self.lookup.placement(id);
        memoized(&mut self.placements, owned, Option::is_some, look).await
    }
}

impl<F: EventFilter, L: HiddenLookup + Send> EventFilter for HiddenScoped<F, L> {
    async fn allows(&mut self, event: &ServerEvent) -> bool {
        if let ServerEvent::HiddenOwnersChanged { user_id } = event {
            if *user_id != self.viewer {
                return false;
            }
            self.lookup.forget(*user_id);
            return true;
        }
        if self.is_admin && self.hides(event).await {
            return false;
        }
        self.inner.allows(event).await
    }
}

/// Forward every permitted frame to the socket as-is. Events lost to lag are
/// unrecoverable, so the client is told to refetch instead.
///
/// Subscribe replays are served here, between live frames: a replay reads the
/// store while every later frame still waits in `receiver`, so a resolution
/// published after the read always follows the replayed request.
pub async fn relay_server_frames(
    mut receiver: broadcast::Receiver<crate::bus::ServerFrame>,
    mut filter: impl EventFilter,
    mut replays: Replays,
    event_tx: FrameTx,
) {
    loop {
        tokio::select! {
            Some(session_id) = replays.requests.recv() => {
                if !replay_pending(&replays.store, &session_id, &event_tx).await {
                    break;
                }
            }
            frame = receiver.recv() => match frame {
                Ok(frame) => {
                    if filter.allows(&frame.event).await
                        && event_tx.send(frame.json).await.is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(skipped = n, "TUI server-event relay lagged");
                    if !send_event(&event_tx, &ServerEvent::Resync { session_id: None }).await {
                        break;
                    }
                }
            },
        }
    }
}

/// The task that hands one reader the server's events, and what steers it.
pub(crate) struct Relay {
    pub watches: crate::client_text::Watches,
    pub text_watches: TextWatches,
    pub viewing: Viewing,
    pub replays: ReplayTx,
    pub task: tokio::task::JoinHandle<()>,
}

/// Starts the relay of the events `ctx` may see into `tx`. Every reader's go
/// through this one chain of filters, whatever carries them to it.
pub(crate) fn relay<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    key: Option<uuid::Uuid>,
    credential: SocketCredential,
    tx: FrameTx,
) -> Relay {
    let (frames, watches) = crate::client_text::merged(state.clone(), credential, key.is_none());
    let text_watches = TextWatches::default();
    let viewing = Viewing::default();
    let filter = HiddenScoped {
        inner: TextScoped {
            inner: OwnerFilter {
                is_admin: ctx.is_admin(),
                user_id: ctx.user_id,
                lookup: state.pool().clone(),
                cache: OwnerCache::default(),
            },
            watches: text_watches.clone(),
        },
        is_admin: ctx.is_admin(),
        viewer: ctx.user_id,
        lookup: state.pool().clone(),
        viewing: viewing.clone(),
        placements: std::collections::HashMap::new(),
    };
    let filter = client_scope::ClientScoped::new(filter, key, state.pool());
    let (replays, requests) = mpsc::channel(32);
    let store = Replays { store: state.permission_store().clone(), requests };
    let task = tokio::spawn(sync_then_relay(frames, filter, store, tx));
    Relay { watches, text_watches, viewing, replays, task }
}

async fn handle_tui_ws<S: SessionsContext>(
    socket: WebSocket,
    state: S,
    ctx: AuthContext,
    client: Option<uuid::Uuid>,
    credential: SocketCredential,
) {
    let (sink, stream) = socket.split();
    let period = if client.is_some() { CLIENT_KEEPALIVE } else { TUI_KEEPALIVE };
    let (keepalive, lapse) = Keepalive::new(period, credential.clone());
    let stream = stream.take_until(Box::pin(lapse.wait()));
    let (tx, rx) = mpsc::channel::<Frame>(256);

    let Relay { watches, text_watches, viewing, replays, .. } =
        relay(&state, &ctx, client, credential.clone(), tx.clone());
    let client = client.map(|key| (key, credential));
    spawn_send_task(sink, rx, keepalive);
    run_tui_socket(stream, state, ctx, client, watches, tx, replays, text_watches, viewing).await;

    tracing::debug!("TUI WebSocket disconnected");
}

#[cfg(test)]
mod tests {
    fn frame(json: &str) -> super::TracedTuiCommand {
        serde_json::from_str(json).expect("frame parses")
    }

    #[test]
    fn a_traceparent_frame_opens_its_server_span_under_the_client_span() {
        const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
        const CLIENT_SPAN: &str = "00f067aa0ba902b7";
        let message = frame(&format!(
            r#"{{"type":"message","session_id":"s1","content":"hi","traceparent":"00-{TRACE_ID}-{CLIENT_SPAN}-01"}}"#
        ));
        let response = frame(&format!(
            r#"{{"type":"permission_response","session_id":"s1","request_id":"r1","behavior":"allow","traceparent":"00-{TRACE_ID}-{CLIENT_SPAN}-01"}}"#
        ));
        let untraced = frame(r#"{"type":"message","session_id":"s1","content":"hi"}"#);
        let ((), spans) = cctui_telemetry::testing::capture(|| {
            drop(super::frame_span(&message, true));
            drop(super::frame_span(&response, true));
            drop(super::frame_span(&untraced, true));
        });
        let names: Vec<&str> = spans.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["ws.message", "ws.permission_response", "ws.message"]);
        for continued in &spans[..2] {
            assert_eq!(continued.trace_id, TRACE_ID);
            assert_eq!(continued.parent_span_id, CLIENT_SPAN);
            assert!(continued.remote_parent);
        }
        assert_ne!(spans[2].trace_id, TRACE_ID);
        assert_eq!(spans[2].parent_span_id, "0000000000000000");
    }

    #[test]
    fn frame_spans_stay_off_with_export_off_and_on_other_frames() {
        let traced = frame(
            r#"{"type":"message","session_id":"s1","content":"hi","traceparent":"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"}"#,
        );
        let subscribe = frame(r#"{"type":"subscribe","session_id":"s1"}"#);
        let ((), spans) = cctui_telemetry::testing::capture(|| {
            assert!(super::frame_span(&traced, false).is_none());
            assert!(super::frame_span(&subscribe, true).is_none());
        });
        assert!(spans.is_empty());
    }

    #[test]
    fn terminal_watch_belongs_to_the_terminal_feature() {
        let watch = super::TuiCommand::WatchTerminal { session_id: "s1".into(), watch: true };
        assert_eq!(super::command_feature(&watch), Some(super::Feature::Terminal));
        let unsubscribe = super::TuiCommand::Unsubscribe { session_id: "s1".into() };
        assert_eq!(super::command_feature(&unsubscribe), None);
    }

    use cctui_proto::models::{Session, SessionStatus};
    use cctui_proto::ws::ServerEvent;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use uuid::Uuid;

    use super::{
        Audience, EventFilter, HiddenLookup, HiddenScoped, OWNER_TTL, Owned, OwnerCache,
        OwnerFilter, OwnerLookup, Replays, Viewing, audience, relay_server_frames, replay_pending,
        spawn_relay_task, take_permission,
    };
    use crate::bus::ServerFrame;

    use crate::routes::hidden_owners::{HiddenSet, SessionPlacement};
    use crate::routes::permissions::{PendingAsk, PendingPermission, PendingPlan, PermissionStore};

    fn session(id: &str) -> Session {
        let now = chrono::Utc::now();
        Session {
            id: id.to_owned(),
            parent_id: None,
            account_id: None,
            machine_id: "m1".to_owned(),
            working_dir: "/tmp".to_owned(),
            status: SessionStatus::Active,
            registered_at: now,
            last_heartbeat: now,
            metadata: serde_json::json!({}),
            adapter_id: None,
        }
    }

    #[test]
    fn session_registered_is_owner_scoped() {
        let event = ServerEvent::SessionRegistered { session: session("sess-1") };
        assert_eq!(audience(&event), Audience::OwnerOf(Owned::Session("sess-1".into())));
    }

    #[test]
    fn unowned_command_result_is_admin_only() {
        let event = ServerEvent::CommandResult {
            command_id: "c".into(),
            ok: true,
            error: None,
            session_id: None,
        };
        assert_eq!(audience(&event), Audience::AdminsOnly);
    }

    const ALICE: Uuid = Uuid::from_u128(1);
    const BOB: Uuid = Uuid::from_u128(2);
    const BOB_MACHINE: Uuid = Uuid::from_u128(20);
    const CAROL: Uuid = Uuid::from_u128(3);
    const DAVE: Uuid = Uuid::from_u128(4);
    const BOB_ACCOUNT: Uuid = Uuid::from_u128(21);
    const BOB_DISPATCHER: Uuid = Uuid::from_u128(22);
    const ALICE_MACHINE: Uuid = Uuid::from_u128(10);

    /// Every resource named `*bob*` / `BOB_*` belongs to Bob, the rest to Alice.
    #[derive(Default, Clone)]
    struct FakeOwners {
        calls: Arc<AtomicUsize>,
    }

    impl OwnerLookup for FakeOwners {
        async fn owner(&self, owned: &Owned) -> Option<Uuid> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            match owned {
                Owned::Session(id) if id.contains("ghost") => None,
                Owned::Session(id) if id.contains("bob") => Some(BOB),
                Owned::User(id) => Some(*id),
                Owned::Machine(id) if *id == BOB_MACHINE => Some(BOB),
                _ => Some(ALICE),
            }
        }

        async fn shared_with(&self, owned: &Owned, user: Uuid) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            user == CAROL
                && [
                    Owned::Machine(BOB_MACHINE),
                    Owned::Account(BOB_ACCOUNT),
                    Owned::Dispatcher(BOB_DISPATCHER),
                ]
                .contains(owned)
        }
    }

    fn filter_for(user_id: Uuid, lookup: FakeOwners) -> OwnerFilter<FakeOwners> {
        OwnerFilter { is_admin: false, user_id, lookup, cache: OwnerCache::default() }
    }

    fn foreign_events() -> Vec<ServerEvent> {
        vec![
            ServerEvent::SoftLimitReached {
                session_id: "sess-bob".into(),
                account_id: Uuid::from_u128(30),
                account_name: "bob-max".into(),
                reason: "cap".into(),
                retry_after_secs: 60,
                own_budget: false,
            },
            ServerEvent::MachineResources {
                machine_id: BOB_MACHINE,
                resources: cctui_proto::resources::MachineResources::default(),
            },
            ServerEvent::ArchiveUploaded {
                machine_id: BOB_MACHINE,
                project_dir: "/home/bob/secret".into(),
                session_id: "sess-bob".into(),
                size_bytes: 1,
                sha256: String::new(),
            },
            ServerEvent::MachineLiveness {
                machine_id: BOB_MACHINE,
                liveness: cctui_proto::models::MachineLiveness::Online,
            },
            ServerEvent::ScheduledLaunch {
                draft_id: "draft-bob".into(),
                user_id: Some(BOB),
                state: cctui_proto::ws::ScheduledLaunchState::Scheduled,
                launch_at: None,
                last_error: None,
            },
        ]
    }

    #[tokio::test]
    async fn a_scheduled_launch_reaches_only_the_owner_it_names() {
        let event = |user_id| ServerEvent::ScheduledLaunch {
            draft_id: "draft-1".into(),
            user_id,
            state: cctui_proto::ws::ScheduledLaunchState::Launched,
            launch_at: None,
            last_error: None,
        };
        assert_eq!(audience(&event(Some(BOB))), Audience::OwnerOf(Owned::User(BOB)));
        assert_eq!(audience(&event(None)), Audience::AdminsOnly);
        assert!(filter_for(BOB, FakeOwners::default()).allows(&event(Some(BOB))).await);
        assert!(!filter_for(ALICE, FakeOwners::default()).allows(&event(None)).await);
    }

    #[tokio::test]
    async fn non_admin_does_not_receive_another_users_events() {
        let mut alice = filter_for(ALICE, FakeOwners::default());
        for event in foreign_events() {
            assert!(!alice.allows(&event).await, "leaked to a non-owner: {event:?}");
        }
        let github = ServerEvent::GithubEvent {
            kind: serde_json::from_value(serde_json::json!("pull")).unwrap(),
            payload: serde_json::from_value(serde_json::json!({
                "connector_id": Uuid::nil(),
                "repo": "o/r",
            }))
            .unwrap(),
        };
        assert!(!alice.allows(&github).await);
        let ghost = ServerEvent::SessionDeregistered { session_id: "sess-ghost".into() };
        assert!(!alice.allows(&ghost).await);
    }

    fn bob_stream() -> ServerEvent {
        ServerEvent::PtyChunk { session_id: "sess-bob".into(), data: String::new() }
    }

    #[tokio::test]
    async fn a_guard_step_is_scoped_to_its_session_owner() {
        let event = ServerEvent::GuardStepState {
            session_id: "sess-bob".into(),
            state: cctui_proto::guard_step::GuardStepState::default(),
        };
        assert_eq!(audience(&event), Audience::OwnerOf(Owned::Session("sess-bob".into())));
        assert!(filter_for(BOB, FakeOwners::default()).allows(&event).await);
        assert!(!filter_for(ALICE, FakeOwners::default()).allows(&event).await);
    }

    #[tokio::test]
    async fn many_events_for_one_foreign_session_cost_one_lookup() {
        let owners = FakeOwners::default();
        let mut alice = filter_for(ALICE, owners.clone());
        for _ in 0..100 {
            assert!(!alice.allows(&bob_stream()).await);
        }
        assert_eq!(owners.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn cached_owner_expires_and_registration_refreshes_it() {
        let owners = FakeOwners::default();
        let mut alice = filter_for(ALICE, owners.clone());
        alice.allows(&bob_stream()).await;
        tokio::time::advance(OWNER_TTL + std::time::Duration::from_secs(1)).await;
        alice.allows(&bob_stream()).await;
        assert_eq!(owners.calls.load(Ordering::SeqCst), 2);

        let mut moved = session("sess-bob");
        moved.machine_id = "m2".into();
        alice.allows(&ServerEvent::SessionRegistered { session: moved }).await;
        assert_eq!(owners.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn owner_and_admin_receive_the_events() {
        let mut bob = filter_for(BOB, FakeOwners::default());
        for event in foreign_events() {
            assert!(bob.allows(&event).await, "withheld from its owner: {event:?}");
        }
        let mine = ServerEvent::MachineResources {
            machine_id: ALICE_MACHINE,
            resources: cctui_proto::resources::MachineResources::default(),
        };
        assert!(filter_for(ALICE, FakeOwners::default()).allows(&mine).await);

        let mut admin = filter_for(ALICE, FakeOwners::default());
        admin.is_admin = true;
        for event in foreign_events() {
            assert!(admin.allows(&event).await);
        }
    }

    fn pending(session_id: &str, request_id: &str) -> PendingPermission {
        PendingPermission {
            session_id: session_id.into(),
            request_id: request_id.into(),
            tool_name: "Bash".into(),
            description: String::new(),
            input_preview: String::new(),
            options: Vec::new(),
            received_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn permission_response_for_foreign_request_is_not_dispatched() {
        let store = PermissionStore::shared();
        store.write().await.insert_request(pending("sess-b", "req-b"));

        let target = take_permission(&store, "sess-a", "req-b").await;
        assert_eq!(target.unwrap_err(), "permission_not_pending");
        let kept = store.read().await.list_pending();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].session_id, "sess-b");
    }

    #[tokio::test]
    async fn permission_response_for_own_request_is_dispatched() {
        let store = PermissionStore::shared();
        store.write().await.insert_request(pending("sess-a", "req-a"));

        let target = take_permission(&store, "sess-a", "req-a").await;
        assert_eq!(target.unwrap().session_id, "sess-a");
        assert!(store.read().await.list_pending().is_empty());

        store.write().await.insert_request(pending("sess-a", "req-b"));
        let stale = take_permission(&store, "sess-a", "req-a").await;
        assert_eq!(stale.unwrap_err(), "permission_not_pending");
        assert!(store.read().await.find("sess-a", "req-b").is_some());
    }

    #[tokio::test]
    async fn a_failed_dispatch_does_not_restore_a_permission_that_closed() {
        let store = PermissionStore::shared();
        store.write().await.insert_request(pending("sess-a", "req-a"));
        let claimed = take_permission(&store, "sess-a", "req-a").await.unwrap();
        store.write().await.record_decision("sess-a", "req-a");
        assert!(!store.write().await.restore(claimed));
        assert!(store.read().await.find("sess-a", "req-a").is_none());
    }

    #[tokio::test]
    async fn a_terminal_only_permission_remains_pending() {
        let store = PermissionStore::shared();
        let mut card = pending("sess-a", "req-a");
        card.tool_name = cctui_proto::adapter::TERMINAL_PERMISSION_TOOL.into();
        store.write().await.insert_request(card);
        let refused = take_permission(&store, "sess-a", "req-a").await;
        assert_eq!(refused.unwrap_err(), "permission_requires_terminal");
        assert!(store.read().await.find("sess-a", "req-a").is_some());
    }

    #[tokio::test]
    async fn replay_to_a_full_socket_does_not_hold_the_permission_store() {
        let store = PermissionStore::shared();
        store.write().await.insert_request(pending("sess-a", "req-a"));
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        tx.send(r#"{"type":"heartbeat"}"#.into()).await.unwrap();

        let replay = {
            let store = store.clone();
            let tx = tx.clone();
            tokio::spawn(async move { replay_pending(&store, "sess-a", &tx).await })
        };
        tokio::task::yield_now().await;

        let write = tokio::time::timeout(std::time::Duration::from_secs(2), store.write()).await;
        assert!(write.is_ok(), "permission_store.write() blocked behind a stalled replay");
        drop(write);
        assert!(!replay.is_finished());
        replay.abort();
    }

    async fn replayed_frames(
        store: &crate::routes::permissions::SharedPermissionStore,
    ) -> Vec<String> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        replay_pending(store, "sess-a", &tx).await;
        drop(tx);
        let mut frames = Vec::new();
        while let Some(frame) = rx.recv().await {
            let value: serde_json::Value = serde_json::from_str(&frame).unwrap();
            assert_ne!(value["session_id"], "sess-b", "replay leaked another session: {frame}");
            frames.push(value["type"].as_str().unwrap().to_owned());
        }
        frames
    }

    #[tokio::test]
    async fn replay_ends_with_prompts_replayed_after_every_pending_prompt() {
        let store = PermissionStore::shared();
        {
            let mut held = store.write().await;
            held.insert_request(pending("sess-a", "req-a"));
            held.insert_request(pending("sess-b", "req-b"));
            held.insert_ask(PendingAsk {
                session_id: "sess-a".into(),
                question: "Q?".into(),
                questions: None,
                preamble: None,
                received_at: chrono::Utc::now(),
                prompt_id: None,
            });
            held.insert_plan(PendingPlan {
                session_id: "sess-a".into(),
                plan: "P".into(),
                preamble: None,
                received_at: chrono::Utc::now(),
                prompt_id: None,
            });
        }

        assert_eq!(
            replayed_frames(&store).await,
            ["permission_request", "ask_question", "plan_request", "prompts_replayed"]
        );
    }

    #[tokio::test]
    async fn replay_with_nothing_pending_still_sends_prompts_replayed() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        replay_pending(&PermissionStore::shared(), "sess-a", &tx).await;

        assert_eq!(
            &*rx.recv().await.unwrap(),
            r#"{"type":"prompts_replayed","session_id":"sess-a"}"#
        );
        assert!(rx.try_recv().is_err());
    }

    fn beat(seq: i64) -> cctui_proto::ws::AgentEvent {
        cctui_proto::ws::AgentEvent::Heartbeat {
            tokens_in: 0,
            tokens_out: 0,
            cost_usd: 0.0,
            ts: 0,
            seq: Some(seq),
        }
    }

    fn frame_type(frame: &str) -> String {
        let value: serde_json::Value = serde_json::from_str(frame).unwrap();
        value["type"].as_str().unwrap().to_owned()
    }

    fn replays(
        store: &crate::routes::permissions::SharedPermissionStore,
    ) -> (super::ReplayTx, Replays) {
        let (tx, requests) = tokio::sync::mpsc::channel(1);
        (tx, Replays { store: store.clone(), requests })
    }

    fn no_replays() -> Replays {
        replays(&PermissionStore::shared()).1
    }

    #[tokio::test]
    async fn a_subscribe_asks_for_its_replay_only_once_the_stream_is_attached() {
        let bus = crate::bus::Bus::new(Box::new(crate::bus::NoopTransport));
        let stream = bus.register_session_stream("sess-a");
        let (replay_tx, mut replays) = replays(&PermissionStore::shared());
        replay_tx.send("earlier".into()).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);

        let attach = {
            let (bus, replay_tx, tx) = (bus.clone(), replay_tx.clone(), tx.clone());
            tokio::spawn(
                async move { super::attach_session(&bus, &replay_tx, "sess-a", &tx).await },
            )
        };
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert_eq!(stream.receiver_count(), 1, "the replay was asked for before the attach");
        bus.publish(crate::bus::BusEvent::Session { session_id: "sess-a".into(), event: beat(7) });

        assert_eq!(replays.requests.recv().await.as_deref(), Some("earlier"));
        assert_eq!(replays.requests.recv().await.as_deref(), Some("sess-a"));
        let relay = attach.await.unwrap().expect("a live session gets a relay");
        let live: serde_json::Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(live["type"], "stream");
        assert_eq!(live["data"]["seq"], 7);
        relay.abort();
    }

    #[tokio::test]
    async fn a_historical_session_still_asks_for_its_replay_and_gets_no_relay() {
        let bus = crate::bus::Bus::new(Box::new(crate::bus::NoopTransport));
        let (replay_tx, mut replays) = replays(&PermissionStore::shared());
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        let relay = super::attach_session(&bus, &replay_tx, "gone", &tx).await;
        assert!(relay.is_none());
        assert_eq!(replays.requests.recv().await.as_deref(), Some("gone"));
    }

    #[tokio::test]
    async fn a_resolution_published_after_the_replay_read_follows_the_replayed_request() {
        let store = PermissionStore::shared();
        store.write().await.insert_request(pending("sess-a", "req-a"));
        let (bus_tx, bus_rx) = tokio::sync::broadcast::channel(8);
        let (replay_tx, replays) = replays(&store);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.send(r#"{"type":"heartbeat"}"#.into()).await.unwrap();
        let relay = tokio::spawn(relay_server_frames(bus_rx, AllowAll, replays, tx));

        replay_tx.send("sess-a".into()).await.unwrap();
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        let resolved = take_permission(&store, "sess-a", "req-a").await;
        assert_eq!(resolved.unwrap().session_id, "sess-a");
        let event = ServerEvent::PermissionResolved {
            session_id: "sess-a".into(),
            request_id: "req-a".into(),
        };
        bus_tx.send(ServerFrame::encode(event).unwrap()).unwrap();
        drop(bus_tx);

        let mut frames = Vec::new();
        while let Some(frame) = rx.recv().await {
            frames.push(frame_type(&frame));
        }
        relay.await.unwrap();
        assert_eq!(
            frames,
            ["heartbeat", "permission_request", "prompts_replayed", "permission_resolved"]
        );
    }

    fn held_prompts(store: &crate::routes::permissions::SharedPermissionStore) {
        let mut held = store.try_write().unwrap();
        held.insert_request(pending("sess-a", "req-a"));
        held.insert_request(pending("sess-bob", "req-bob"));
        held.insert_ask(PendingAsk {
            session_id: "sess-c".into(),
            question: "Q?".into(),
            questions: None,
            preamble: None,
            received_at: chrono::Utc::now(),
            prompt_id: None,
        });
        held.insert_plan(PendingPlan {
            session_id: "sess-bob".into(),
            plan: "P".into(),
            preamble: None,
            received_at: chrono::Utc::now(),
            prompt_id: None,
        });
    }

    #[tokio::test]
    async fn connect_sync_sends_the_sockets_prompts_then_prompts_synced_then_live_frames() {
        let store = PermissionStore::shared();
        held_prompts(&store);
        let (bus_tx, bus_rx) = tokio::sync::broadcast::channel(8);
        let resolved = ServerEvent::PermissionResolved {
            session_id: "sess-a".into(),
            request_id: "req-a".into(),
        };
        bus_tx.send(ServerFrame::encode(resolved).unwrap()).unwrap();
        drop(bus_tx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);

        let replays = replays(&store).1;
        super::sync_then_relay(bus_rx, filter_for(ALICE, FakeOwners::default()), replays, tx).await;

        let mut frames = Vec::new();
        while let Some(frame) = rx.recv().await {
            let value: serde_json::Value = serde_json::from_str(&frame).unwrap();
            assert_ne!(value["session_id"], "sess-bob", "synced another user's prompt: {frame}");
            frames.push(frame_type(&frame));
        }
        assert_eq!(
            frames,
            ["permission_request", "ask_question", "prompts_synced", "permission_resolved"]
        );
    }

    #[tokio::test]
    async fn connect_sync_with_nothing_pending_still_sends_prompts_synced() {
        let (bus_tx, bus_rx) = tokio::sync::broadcast::channel(1);
        drop(bus_tx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        super::sync_then_relay(bus_rx, AllowAll, no_replays(), tx).await;
        assert_eq!(&*rx.recv().await.unwrap(), r#"{"type":"prompts_synced"}"#);
        assert!(rx.recv().await.is_none());
    }

    #[test]
    fn prompts_synced_is_never_owner_scoped() {
        assert_eq!(audience(&ServerEvent::PromptsSynced {}), Audience::Everyone);
    }

    #[test]
    fn prompts_replayed_is_scoped_to_its_session_owner() {
        let event = ServerEvent::PromptsReplayed { session_id: "sess-a".into() };
        assert!(matches!(
            audience(&event),
            Audience::OwnerOf(Owned::Session(id)) if id == "sess-a"
        ));
    }

    struct AllowAll;
    impl EventFilter for AllowAll {
        async fn allows(&mut self, _event: &ServerEvent) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn text_deltas_reach_only_a_socket_watching_that_session() {
        let delta = |session_id: &str| ServerEvent::TextDelta {
            session_id: session_id.to_owned(),
            item_id: "m:0".to_owned(),
            delta: "Hel".to_owned(),
        };
        let watches = super::TextWatches::default();
        let mut filter = super::TextScoped { inner: AllowAll, watches: watches.clone() };
        assert!(!filter.allows(&delta("s1")).await, "unwatched: not even the owner hears deltas");
        watches.lock().unwrap().insert("s1".to_owned());
        assert!(filter.allows(&delta("s1")).await);
        assert!(!filter.allows(&delta("s2")).await, "the watch is per session");
        assert!(
            filter.allows(&ServerEvent::SessionDeregistered { session_id: "s2".into() }).await,
            "other events are the inner filter's call"
        );
    }

    #[tokio::test]
    async fn lagged_server_relay_sends_resync() {
        let (bus_tx, bus_rx) = tokio::sync::broadcast::channel(1);
        for id in ["a", "b", "c"] {
            let event = ServerEvent::SessionDeregistered { session_id: id.into() };
            bus_tx.send(ServerFrame::encode(event).unwrap()).unwrap();
        }
        drop(bus_tx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        relay_server_frames(bus_rx, AllowAll, no_replays(), tx).await;

        assert_eq!(&*rx.recv().await.unwrap(), r#"{"type":"resync"}"#);
        assert_eq!(
            &*rx.recv().await.unwrap(),
            r#"{"type":"session_deregistered","session_id":"c"}"#
        );
    }

    #[tokio::test]
    async fn lagged_session_relay_sends_resync_for_that_session() {
        let (stream_tx, stream_rx) = tokio::sync::broadcast::channel(1);
        for _ in 0..3 {
            let beat = cctui_proto::ws::AgentEvent::Heartbeat {
                tokens_in: 0,
                tokens_out: 0,
                cost_usd: 0.0,
                ts: 0,
                seq: None,
            };
            stream_tx.send(beat).ok();
        }
        drop(stream_tx);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        spawn_relay_task(stream_rx, "sess-1".into(), tx).await.unwrap();

        assert_eq!(&*rx.recv().await.unwrap(), r#"{"type":"resync","session_id":"sess-1"}"#);
    }

    fn lifecycle_event(
        kind: &str,
        session_id: Option<&str>,
        machine_id: Option<uuid::Uuid>,
        user_id: Option<uuid::Uuid>,
    ) -> ServerEvent {
        ServerEvent::Event {
            event: cctui_proto::api::events::EventRecord {
                id: 1,
                occurred_at: chrono::DateTime::from_timestamp(0, 0).expect("epoch"),
                kind: kind.to_owned(),
                severity: "info".to_owned(),
                session_id: session_id.map(str::to_owned),
                machine_id,
                user_id,
                actor: "system".to_owned(),
                summary: String::new(),
                detail: serde_json::json!({}),
            },
        }
    }

    #[test]
    fn lifecycle_events_follow_the_rest_visibility_rule() {
        assert_eq!(
            audience(&lifecycle_event(
                "session.ended",
                Some("sess-2"),
                Some(BOB_MACHINE),
                Some(BOB)
            )),
            Audience::OwnerOf(Owned::Session("sess-2".into()))
        );
        assert_eq!(
            audience(&lifecycle_event("machine.offline", None, Some(BOB_MACHINE), Some(BOB))),
            Audience::SharedWith(Owned::Machine(BOB_MACHINE))
        );
        assert_eq!(
            audience(&lifecycle_event("session.launched", None, None, Some(BOB))),
            Audience::OwnerOf(Owned::User(BOB))
        );
        assert_eq!(
            audience(&lifecycle_event(
                "system.account_limit_reached",
                Some("sess-2"),
                None,
                Some(BOB)
            )),
            Audience::AdminsOnly
        );
        assert_eq!(
            audience(&lifecycle_event("system.server_started", None, None, None)),
            Audience::AdminsOnly
        );
    }

    #[test]
    fn session_deregistered_is_owner_scoped() {
        let event = ServerEvent::SessionDeregistered { session_id: "sess-2".to_owned() };
        assert_eq!(audience(&event), Audience::OwnerOf(Owned::Session("sess-2".into())));
    }

    fn shared_events() -> Vec<ServerEvent> {
        vec![
            ServerEvent::MachineResources {
                machine_id: BOB_MACHINE,
                resources: cctui_proto::resources::MachineResources::default(),
            },
            ServerEvent::MachineLiveness {
                machine_id: BOB_MACHINE,
                liveness: cctui_proto::models::MachineLiveness::Online,
            },
            ServerEvent::AccountUsage { account_id: BOB_ACCOUNT, usage: serde_json::Value::Null },
            ServerEvent::DispatcherLiveness {
                dispatcher_id: BOB_DISPATCHER,
                liveness: cctui_proto::models::MachineLiveness::Online,
            },
        ]
    }

    #[tokio::test]
    async fn grantees_receive_shared_resource_events_and_others_do_not() {
        let owners = FakeOwners::default();
        let mut carol = filter_for(CAROL, owners.clone());
        let mut dave = filter_for(DAVE, FakeOwners::default());
        for event in shared_events() {
            assert!(carol.allows(&event).await, "withheld from a grantee: {event:?}");
            assert!(!dave.allows(&event).await, "leaked to a non-grantee: {event:?}");
        }
        let archive = ServerEvent::ArchiveUploaded {
            machine_id: BOB_MACHINE,
            project_dir: "/home/bob/secret".into(),
            session_id: "sess-bob".into(),
            size_bytes: 1,
            sha256: String::new(),
        };
        assert!(!carol.allows(&archive).await, "archives stay owner-only");

        let calls = owners.calls.load(Ordering::SeqCst);
        for event in shared_events() {
            carol.allows(&event).await;
        }
        assert_eq!(owners.calls.load(Ordering::SeqCst), calls, "grants are cached");
    }

    /// Bob's sessions run on Bob's machine, everyone else's on Alice's.
    #[derive(Default, Clone)]
    struct FakeHidden {
        set: HiddenSet,
        forgotten: Arc<AtomicUsize>,
    }

    impl HiddenLookup for FakeHidden {
        async fn hidden(&self, _viewer: Uuid) -> Arc<HiddenSet> {
            Arc::new(self.set.clone())
        }

        async fn placement(&self, session_id: &str) -> Option<SessionPlacement> {
            let bob = session_id.contains("bob");
            let (owner, machine) = if bob { (BOB, BOB_MACHINE) } else { (ALICE, ALICE_MACHINE) };
            Some(SessionPlacement { owner: Some(owner), machine: Some(machine) })
        }

        fn forget(&self, _viewer: Uuid) {
            self.forgotten.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn hiding(
        viewer: Uuid,
        is_admin: bool,
        lookup: FakeHidden,
    ) -> (HiddenScoped<OwnerFilter<FakeOwners>, FakeHidden>, Viewing) {
        let viewing = Viewing::default();
        let filter = HiddenScoped {
            inner: OwnerFilter {
                is_admin,
                user_id: viewer,
                lookup: FakeOwners::default(),
                cache: OwnerCache::default(),
            },
            is_admin,
            viewer,
            lookup,
            viewing: viewing.clone(),
            placements: std::collections::HashMap::new(),
        };
        (filter, viewing)
    }

    fn hiding_set(users: &[Uuid], machines: &[Uuid]) -> FakeHidden {
        FakeHidden {
            set: HiddenSet {
                users: users.iter().copied().collect(),
                machines: machines.iter().copied().collect(),
            },
            ..FakeHidden::default()
        }
    }

    fn pty_chunk(id: &str) -> ServerEvent {
        ServerEvent::PtyChunk { session_id: id.into(), data: String::new() }
    }

    fn session_events(id: &str) -> Vec<ServerEvent> {
        vec![
            ServerEvent::SessionRegistered { session: session(id) },
            ServerEvent::Status { session_id: id.into(), status: SessionStatus::Active },
            pty_chunk(id),
            ServerEvent::SessionDeregistered { session_id: id.into() },
        ]
    }

    #[tokio::test]
    async fn hidden_user_sessions_skip_the_admins_socket() {
        let (mut dave, _) = hiding(DAVE, true, hiding_set(&[BOB], &[]));
        for event in session_events("sess-bob") {
            assert!(!dave.allows(&event).await, "hidden session reached the admin: {event:?}");
        }
        for event in session_events("sess-alice") {
            assert!(dave.allows(&event).await, "visible session dropped: {event:?}");
        }
        let liveness = ServerEvent::MachineLiveness {
            machine_id: BOB_MACHINE,
            liveness: cctui_proto::models::MachineLiveness::Online,
        };
        assert!(dave.allows(&liveness).await, "only session events are hidden");
    }

    #[tokio::test]
    async fn hidden_machine_sessions_skip_the_admins_socket() {
        let (mut dave, _) = hiding(DAVE, true, hiding_set(&[], &[BOB_MACHINE]));
        for event in session_events("sess-bob") {
            assert!(!dave.allows(&event).await, "hidden machine's session reached: {event:?}");
        }
        assert!(dave.allows(&pty_chunk("sess-alice")).await);
    }

    #[tokio::test]
    async fn hidden_session_open_on_the_socket_keeps_streaming() {
        let (mut dave, viewing) = hiding(DAVE, true, hiding_set(&[BOB], &[]));
        viewing.lock().unwrap().insert("sess-bob".to_owned());
        assert!(dave.allows(&bob_stream()).await, "an opened hidden session goes dark");
        viewing.lock().unwrap().clear();
        assert!(!dave.allows(&bob_stream()).await);
    }

    #[tokio::test]
    async fn hidden_nothing_or_non_admin_passes_through_to_the_owner_rule() {
        let (mut dave, _) = hiding(DAVE, true, FakeHidden::default());
        assert!(dave.allows(&bob_stream()).await);
        let (mut bob, _) = hiding(BOB, false, hiding_set(&[BOB], &[BOB_MACHINE]));
        assert!(bob.allows(&bob_stream()).await, "a non-admin's own sessions are never hidden");
        let (mut alice, _) = hiding(ALICE, false, FakeHidden::default());
        assert!(!alice.allows(&bob_stream()).await, "the owner rule still applies");
    }

    #[tokio::test]
    async fn hidden_owners_changed_reaches_only_its_user_and_refreshes_their_set() {
        let lookup = FakeHidden::default();
        let (mut dave, _) = hiding(DAVE, true, lookup.clone());
        let changed = |user_id| ServerEvent::HiddenOwnersChanged { user_id };
        assert_eq!(audience(&changed(DAVE)), Audience::OwnerOf(Owned::User(DAVE)));
        assert!(dave.allows(&changed(DAVE)).await);
        assert_eq!(lookup.forgotten.load(Ordering::SeqCst), 1);
        assert!(!dave.allows(&changed(ALICE)).await, "another admin's change is not news");
        assert_eq!(lookup.forgotten.load(Ordering::SeqCst), 1);
    }

    fn notice_for(user_id: Uuid) -> ServerEvent {
        ServerEvent::Notification {
            notification: serde_json::from_value(serde_json::json!({
                "id": Uuid::nil(),
                "user_id": user_id,
                "kind": "approval",
                "severity": "info",
                "title": "Release?",
                "actions": [],
                "state": "pending",
                "repeat_count": 1,
                "created_at": "2026-11-16T10:00:00Z",
                "updated_at": "2026-11-16T10:00:00Z",
            }))
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn notification_events_reach_only_their_user_even_an_admin() {
        let unread = |user_id| ServerEvent::NotificationsUnread { user_id, count: 1 };
        assert_eq!(audience(&notice_for(BOB)), Audience::OwnerOf(Owned::User(BOB)));
        assert_eq!(audience(&unread(BOB)), Audience::OwnerOf(Owned::User(BOB)));
        let mut bob = filter_for(BOB, FakeOwners::default());
        assert!(bob.allows(&notice_for(BOB)).await);
        assert!(bob.allows(&unread(BOB)).await);
        assert!(!bob.allows(&notice_for(ALICE)).await);
        assert!(!bob.allows(&unread(ALICE)).await);
        let mut admin = OwnerFilter {
            is_admin: true,
            user_id: DAVE,
            lookup: FakeOwners::default(),
            cache: OwnerCache::default(),
        };
        assert!(admin.allows(&notice_for(DAVE)).await);
        assert!(!admin.allows(&notice_for(BOB)).await, "notifications are personal");
        assert!(!admin.allows(&unread(BOB)).await);
    }

    #[test]
    fn a_dictated_send_goes_out_behind_the_dictated_marker() {
        let sent = super::reply_content("fix the login bug".to_owned(), true);
        assert!(sent.starts_with("<cctui-session-context input=\"dictated\">"), "{sent}");
        assert!(sent.ends_with("\n\nfix the login bug"), "{sent}");
        assert!(cctui_proto::injected::is_dictated_prompt(&sent));
        assert_eq!(super::reply_content(sent.clone(), true), sent, "a retry is not wrapped twice");
    }

    #[test]
    fn a_typed_send_goes_out_untouched() {
        assert_eq!(
            super::reply_content("fix the login bug".to_owned(), false),
            "fix the login bug"
        );
    }

    #[test]
    fn a_spoken_prompt_keeps_its_own_marker() {
        let spoken = "<cctui-session-context voice=\"spoken\">\nThe user spoke aloud.\n\
                      </cctui-session-context>\n\nwhat time is it";
        assert_eq!(super::reply_content(spoken.to_owned(), false), spoken);
        assert_eq!(super::reply_content(spoken.to_owned(), true), spoken);
        assert!(!cctui_proto::injected::is_dictated_prompt(spoken));
    }

    mod credential {
        use super::super::{Frame, spawn_send_task};
        use crate::auth::{
            AuthConfig, AuthContext, CREDENTIAL_LAPSED_CODE, CachePurge, Keepalive, KeyKind,
            Principal, Scope, SocketCredential, sha256_hex,
        };
        use axum::extract::ws::Message;
        use futures_util::StreamExt;
        use std::time::Duration;
        use tokio::sync::mpsc;
        use uuid::Uuid;

        const TICK: Duration = Duration::from_millis(50);
        const TOKEN: &str = "cctui_u_browser";

        struct Socket {
            auth: AuthConfig,
            frames: mpsc::Sender<Frame>,
            sent: mpsc::UnboundedReceiver<Message>,
            writer: tokio::task::JoinHandle<()>,
            reader: tokio::task::JoinHandle<()>,
        }

        fn ctx(scopes: &[Scope]) -> AuthContext {
            AuthContext {
                user_id: Uuid::new_v4(),
                key_id: Uuid::new_v4(),
                machine_id: None,
                scopes: scopes.iter().copied().collect(),
                expires_at: None,
            }
        }

        fn principal(ctx: AuthContext) -> Principal {
            Principal { ctx, bound: None, kind: KeyKind::Human }
        }

        /// An admitted socket: its writer under the keepalive, and a reader
        /// that, like the command loop, runs until the stream ends.
        async fn open(admitted: &AuthContext) -> Socket {
            let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
            pool.close().await;
            let auth = AuthConfig::new(Vec::new(), pool);
            auth.seed_principal(&sha256_hex(TOKEN), principal(admitted.clone()));
            let credential = SocketCredential::new(auth.clone(), TOKEN.into(), admitted);
            let (keepalive, lapse) = Keepalive::new(TICK, credential);
            let (tx, sent) = mpsc::unbounded_channel();
            let sink = Box::pin(futures_util::sink::unfold(tx, |tx, msg| async move {
                tx.send(msg).map_err(|_| ())?;
                Ok::<_, ()>(tx)
            }));
            let (frames, rx) = mpsc::channel(8);
            let writer = spawn_send_task(sink, rx, keepalive);
            let inbound = futures_util::stream::pending::<Result<Message, axum::Error>>();
            let mut inbound = inbound.take_until(Box::pin(lapse.wait()));
            let reader = tokio::spawn(async move { while inbound.next().await.is_some() {} });
            Socket { auth, frames, sent, writer, reader }
        }

        async fn closed_with_lapse(mut socket: Socket) {
            tokio::time::timeout(TICK * 2, &mut socket.writer)
                .await
                .expect("the writer stops within one keepalive")
                .unwrap();
            tokio::time::timeout(TICK, &mut socket.reader)
                .await
                .expect("the command loop ends with the writer")
                .unwrap();
            let mut close = None;
            while let Ok(msg) = socket.sent.try_recv() {
                if let Message::Close(frame) = msg {
                    close = frame;
                }
            }
            assert_eq!(close.expect("a close frame was sent").code, CREDENTIAL_LAPSED_CODE);
        }

        #[tokio::test(start_paused = true)]
        async fn a_revoked_keys_socket_is_closed_within_one_keepalive() {
            let socket = open(&ctx(&[Scope::Read])).await;
            socket.auth.seed_denial(&sha256_hex(TOKEN));
            closed_with_lapse(socket).await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_socket_survives_a_transient_database_error_on_recheck() {
            let mut socket = open(&ctx(&[Scope::Read])).await;
            socket.auth.purge_local(&CachePurge::Key { key_hash: sha256_hex(TOKEN) });
            tokio::time::sleep(TICK * 3 + TICK / 2).await;
            assert!(!socket.writer.is_finished(), "the writer still runs");
            assert!(!socket.reader.is_finished(), "the command loop still runs");
            let mut pings = 0;
            while let Ok(msg) = socket.sent.try_recv() {
                assert!(!matches!(msg, Message::Close(_)), "no close frame");
                pings += usize::from(matches!(msg, Message::Ping(_)));
            }
            assert_eq!(pings, 3, "pings go on through the failing re-checks");

            socket.auth.seed_denial(&sha256_hex(TOKEN));
            closed_with_lapse(socket).await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_demoted_admins_socket_is_closed_on_the_next_keepalive() {
            let admin = ctx(&[Scope::Read, Scope::Admin]);
            let socket = open(&admin).await;
            let mut demoted = admin;
            demoted.scopes.remove(&Scope::Admin);
            socket.auth.seed_principal(&sha256_hex(TOKEN), principal(demoted));
            closed_with_lapse(socket).await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_still_valid_socket_stays_open_across_keepalives() {
            let mut socket = open(&ctx(&[Scope::Read, Scope::Admin])).await;
            tokio::time::sleep(TICK * 3 + TICK / 2).await;
            assert!(!socket.writer.is_finished(), "the writer still runs");
            assert!(!socket.reader.is_finished(), "the command loop still runs");
            let mut pings = 0;
            while let Ok(msg) = socket.sent.try_recv() {
                assert!(!matches!(msg, Message::Close(_)), "no close frame");
                pings += usize::from(matches!(msg, Message::Ping(_)));
            }
            assert_eq!(pings, 3, "one ping per keepalive");
            socket.frames.send("{}".into()).await.unwrap();
            tokio::time::sleep(TICK / 4).await;
            assert!(matches!(socket.sent.try_recv(), Ok(Message::Text(_))), "frames still flow");
        }
    }
}
