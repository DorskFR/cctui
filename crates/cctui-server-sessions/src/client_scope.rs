//! What a program with a client key sees and may ask for.
//!
//! The route gate narrows its HTTP requests before a handler runs. On the
//! browser socket every frame and every event passes here instead, and here
//! belong the rules both transports share.

use std::collections::HashMap;

use cctui_proto::ws::{ServerEvent, TuiCommand};
use cctui_server_kernel::store::client_keys;
use sqlx::PgPool;
use tokio::time::{Duration, Instant};
use uuid::Uuid;

use crate::auth::KeyKind;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::ws::{EventFilter, OWNER_TTL};

pub const WAITS_FOR_A_PERSON: &str = "this session waits for a person to answer its question, plan or permission request; \
     a client key cannot answer it, and a message would";
pub const PLAIN_TEXT_ONLY: &str =
    "a client key sends plain text: a message that opens on / or ! is a command of the harness";
const NOT_ITS_SESSION: &str = "a client key reaches only the sessions it started";
const NOT_FOR_CLIENTS: &str = "a client key may not send this command";
const NO_PICKS: &str =
    "a client key may not send \"ask_picks\": questions are answered by a person";

/// Refuses text the harness would run as one of its own commands, which could
/// change the model, the account or the permissions of the session.
pub fn plain_text(text: &str) -> Result<(), AppError> {
    if text.trim_start().starts_with(['/', '!']) {
        return Err(AppError::bad_request(PLAIN_TEXT_ONLY));
    }
    Ok(())
}

/// Refuses a message to a session with an open prompt: the daemon closes the
/// form and hands the agent the text as the answer.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn may_message<S: SessionsContext>(
    state: &S,
    session_id: &str,
    text: &str,
) -> Result<(), AppError> {
    plain_text(text)?;
    let store = state.permission_store().read().await;
    let waits = store.pending_ask(session_id).is_some()
        || store.pending_plan(session_id).is_some()
        || store.list_pending().iter().any(|p| p.session_id == session_id);
    drop(store);
    if waits { Err(AppError::conflict(WAITS_FOR_A_PERSON)) } else { Ok(()) }
}

/// The key behind a socket, `None` for a person's.
#[must_use]
pub fn key_of(kind: &KeyKind) -> Option<Uuid> {
    kind.client().map(|grant| grant.key_id)
}

/// Why `key` may not send `command`; `None` when it may. A command added later
/// is refused until it is named here.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn refusal<S: SessionsContext>(
    state: &S,
    key: Uuid,
    command: &TuiCommand,
) -> Option<String> {
    let (session_id, message) = match command {
        TuiCommand::Subscribe { session_id }
        | TuiCommand::Unsubscribe { session_id }
        | TuiCommand::WatchText { session_id, .. } => (session_id, None),
        TuiCommand::Message { ask_picks: Some(_), .. } => return Some(NO_PICKS.to_owned()),
        TuiCommand::Message { session_id, content, .. } => (session_id, Some(content)),
        _ => return Some(NOT_FOR_CLIENTS.to_owned()),
    };
    match client_keys::owns(state.pool(), key, session_id).await {
        Ok(true) => {}
        Ok(false) => return Some(NOT_ITS_SESSION.to_owned()),
        Err(e) => {
            tracing::error!(%session_id, "db error (client session): {e}");
            return Some("the session could not be looked up".to_owned());
        }
    }
    let text = message?;
    may_message(state, session_id, text).await.err().map(|e| e.to_string())
}

/// The frame that tells a client why its command was not taken.
#[must_use]
pub fn refused(command: Option<&TuiCommand>, error: String) -> ServerEvent {
    if let Some(TuiCommand::Message { session_id, client_msg_id: Some(id), .. }) = command {
        return ServerEvent::MessageAck {
            session_id: session_id.clone(),
            client_msg_id: id.clone(),
            ok: false,
            error: Some(error),
            command_id: None,
        };
    }
    let (session_id, request) = match command {
        Some(TuiCommand::PermissionResponse { session_id, request_id, .. }) => {
            (Some(session_id), Some(request_id.clone()))
        }
        Some(
            TuiCommand::Subscribe { session_id }
            | TuiCommand::Unsubscribe { session_id }
            | TuiCommand::WatchTerminal { session_id, .. }
            | TuiCommand::WatchText { session_id, .. }
            | TuiCommand::Message { session_id, .. },
        ) => (Some(session_id), None),
        Some(TuiCommand::Present { .. }) | None => (None, None),
    };
    ServerEvent::CommandResult {
        command_id: request.unwrap_or_else(|| "refused".to_owned()),
        ok: false,
        error: Some(error),
        session_id: session_id.cloned(),
    }
}

pub const UNKNOWN_COMMAND: &str = "not a command this server knows";

/// The session an event is about, for the events a client key may get at all.
///
/// Any other is withheld, one added later included. Left out on purpose: a
/// terminal's screen and a sign-in link, which are for the person.
#[must_use]
pub fn session_of(event: &ServerEvent) -> Option<&str> {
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
        | ServerEvent::TextDelta { session_id, .. }
        | ServerEvent::ToolCallBlocked { session_id, .. }
        | ServerEvent::SessionEnded { session_id, .. }
        | ServerEvent::MessageAck { session_id, .. }
        | ServerEvent::SoftLimitReached { session_id, .. }
        | ServerEvent::SoftLimitCleared { session_id }
        | ServerEvent::SessionOutcome { session_id, .. } => Some(session_id),
        ServerEvent::SessionRegistered { session } => Some(&session.id),
        ServerEvent::SessionSuperseded { from, .. } | ServerEvent::FollowupFailed { from, .. } => {
            Some(from)
        }
        ServerEvent::CommandResult { session_id, .. } => session_id.as_deref(),
        ServerEvent::Event { event } => event.session_id.as_deref(),
        _ => None,
    }
}

/// How long a session that is not the key's is taken for one. Its launch writes
/// the row before any event of it can exist; this only bounds a follow-up whose
/// harness picks its own id.
const FOREIGN_TTL: Duration = Duration::from_secs(5);
const CACHE_MAX: usize = 4096;

/// Lets a client key's socket hear only of the sessions the key started, and
/// passes a person's on to the inner filter untouched.
pub struct ClientScoped<F> {
    inner: F,
    client: Option<(Uuid, PgPool)>,
    known: HashMap<String, (bool, Instant)>,
}

impl<F> ClientScoped<F> {
    #[must_use]
    pub fn new(inner: F, key: Option<Uuid>, pool: &PgPool) -> Self {
        let client = key.map(|key| (key, pool.clone()));
        Self { inner, client, known: HashMap::new() }
    }
}

async fn started(
    known: &mut HashMap<String, (bool, Instant)>,
    key: Uuid,
    pool: &PgPool,
    session_id: &str,
) -> bool {
    let now = Instant::now();
    if let Some(&(own, expires)) = known.get(session_id)
        && expires > now
    {
        return own;
    }
    let own = client_keys::owns(pool, key, session_id).await.unwrap_or_else(|e| {
        tracing::error!(%session_id, "db error (client event filter): {e}");
        false
    });
    if known.len() >= CACHE_MAX {
        known.retain(|_, (_, expires)| *expires > now);
        if known.len() >= CACHE_MAX {
            known.clear();
        }
    }
    known.insert(session_id.to_owned(), (own, now + if own { OWNER_TTL } else { FOREIGN_TTL }));
    own
}

impl<F: EventFilter> EventFilter for ClientScoped<F> {
    async fn allows(&mut self, event: &ServerEvent) -> bool {
        if let Some((key, pool)) = &self.client {
            let own = match (event, session_of(event)) {
                (
                    ServerEvent::Heartbeat {}
                    | ServerEvent::Resync { .. }
                    | ServerEvent::PromptsSynced {},
                    _,
                ) => true,
                (_, Some(session_id)) => {
                    if matches!(event, ServerEvent::SessionRegistered { .. }) {
                        self.known.remove(session_id);
                    }
                    started(&mut self.known, *key, pool, session_id).await
                }
                (_, None) => false,
            };
            if !own {
                return false;
            }
        }
        self.inner.allows(event).await
    }
}
