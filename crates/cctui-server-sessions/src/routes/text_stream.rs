//! A session's reply text for a program that has no WebSocket: the lines of
//! `watch_text` as one HTTP answer that stays open.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use cctui_proto::ws::{AgentEvent, ServerEvent};
use cctui_server_kernel::mainline::prompt_of;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use uuid::Uuid;

use crate::auth::{AuthContext, CredentialCheck, KeyKind, SocketCredential, Standing};
use crate::client_scope;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::kind;
use crate::ws::{CLIENT_KEEPALIVE, Frame, Relay, relay, watch_text};

const MAX_OPEN: usize = 4;
const BLANK_EVERY: Duration = Duration::from_secs(15);
/// A reader that takes no line for so long is gone or stuck.
const STUCK: Duration = Duration::from_secs(10);

const FOR_PROGRAMS: &str =
    "this stream is for a program with a client key; a person's client reads /api/v1/ws";
const KEY_IN_HEADER: &str = "send the key in the Authorization header";
const TOO_MANY: &str = "this key already has 4 text streams open; close one first";

/// The open streams of each key on this pod.
static OPEN: LazyLock<Mutex<HashMap<Uuid, usize>>> = LazyLock::new(Mutex::default);

fn open_streams() -> MutexGuard<'static, HashMap<Uuid, usize>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Slot(Uuid);

impl Slot {
    fn take(key: Uuid) -> Option<Self> {
        let mut open = open_streams();
        let count = open.entry(key).or_default();
        if *count >= MAX_OPEN {
            return None;
        }
        *count += 1;
        drop(open);
        Some(Self(key))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut open = open_streams();
        if let Some(count) = open.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.0);
            }
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
#[allow(clippy::unused_async)]
pub async fn session_text<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let key = kind
        .filter(|Extension(kind)| crate::auth::client_reader(&ctx, kind))
        .and_then(|Extension(kind)| client_scope::key_of(&kind))
        .ok_or_else(|| AppError::forbidden(FOR_PROGRAMS))?;
    let token = crate::auth::bearer(&headers)
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, KEY_IN_HEADER))?;
    let slot =
        Slot::take(key).ok_or_else(|| AppError::new(StatusCode::TOO_MANY_REQUESTS, TOO_MANY))?;
    let credential = SocketCredential::new(state.auth_config().clone(), token.to_owned(), &ctx);
    let (out, lines) = mpsc::channel(16);
    tokio::spawn(run(state, ctx, key, credential, session_id, out, slot));
    let body = futures_util::stream::unfold(lines, |mut lines| async move {
        let line: Bytes = lines.recv().await?;
        Some((Ok::<_, Infallible>(line), lines))
    });
    let headers = [
        (header::CONTENT_TYPE.as_str(), "application/x-ndjson"),
        // A proxy that compresses would collect the lines first.
        (header::CACHE_CONTROL.as_str(), "no-store, no-transform"),
        ("x-accel-buffering", "no"),
    ];
    Ok((headers, Body::from_stream(body)).into_response())
}

async fn run<S: SessionsContext>(
    state: S,
    ctx: AuthContext,
    key: Uuid,
    credential: SocketCredential,
    session_id: String,
    out: mpsc::Sender<Bytes>,
    slot: Slot,
) {
    let (tx, frames) = mpsc::channel(256);
    let Relay { watches, text_watches, task, .. } =
        relay(&state, &ctx, Some(key), credential.clone(), tx);
    watch_text(&state, &text_watches, &watches, &session_id, true).await;
    write_lines(&state, &credential, &session_id, frames, &out).await;
    // The reader sees the end now, not after the daemon was told.
    drop(out);
    drop(slot);
    // It would wait for an event of a session that has no more.
    task.abort();
    watch_text(&state, &text_watches, &watches, &session_id, false).await;
}

async fn write_lines<S: SessionsContext>(
    state: &S,
    credential: &impl CredentialCheck,
    session_id: &str,
    mut frames: mpsc::Receiver<Frame>,
    out: &mpsc::Sender<Bytes>,
) {
    if !write(out, &json!({ "type": "open", "from": "now" }).to_string()).await {
        return;
    }
    let (archived, ended_before) = standing(state, session_id).await.unwrap_or_default();
    if archived {
        write(out, &ended(session_id, "archived")).await;
        return;
    }
    let every = |period| {
        let mut ticks = interval_at(Instant::now() + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks
    };
    let (mut checks, mut blanks) = (every(CLIENT_KEEPALIVE), every(BLANK_EVERY));
    let mut closing = std::pin::pin!(state.bus().streams_close());
    loop {
        let line = tokio::select! {
            biased;
            () = out.closed() => return,
            () = &mut closing => return,
            _ = checks.tick() => {
                if credential.standing().await == Standing::Lapsed {
                    return;
                }
                continue;
            }
            frame = frames.recv() => {
                let Some(frame) = frame else { return };
                match line_of(&frame, session_id) {
                    Line::Other => continue,
                    Line::Shown => frame,
                    Line::Recorded(_) if known(state, session_id, ended_before).await => continue,
                    Line::Ended(reason) | Line::Recorded(reason) => {
                        write(out, &ended(session_id, &reason)).await;
                        return;
                    }
                    Line::Lost => {
                        tracing::debug!(%session_id, "text stream closed: its reader is behind");
                        return;
                    }
                }
            }
            _ = blanks.tick() => Frame::from(""),
        };
        if !write(out, &line).await {
            return;
        }
    }
}

/// `false` when the reader is gone or stuck.
async fn write(out: &mpsc::Sender<Bytes>, line: &str) -> bool {
    let line = Bytes::from(format!("{line}\n"));
    matches!(tokio::time::timeout(STUCK, out.send(line)).await, Ok(Ok(())))
}

fn ended(session_id: &str, reason: &str) -> String {
    json!({ "type": "ended", "session_id": session_id, "reason": reason }).to_string()
}

/// Whether the session is archived, and when it last ended if it has not woken since. An ended
/// session wakes with the next message, an archived one does not.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn standing<S: SessionsContext>(
    state: &S,
    session_id: &str,
) -> Option<(bool, Option<DateTime<Utc>>)> {
    let row = sqlx::query_as::<_, (bool, Option<DateTime<Utc>>)>(
        "SELECT status = 'archived', ended_at FROM sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(state.pool())
    .await;
    row.unwrap_or_else(|e| {
        tracing::error!(%session_id, "db error (text stream): {e}");
        None
    })
}

/// An end is recorded behind the caller's back, so its record can reach a stream that was opened
/// after that end. Only a later end is news to it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn known<S: SessionsContext>(
    state: &S,
    session_id: &str,
    ended_before: Option<DateTime<Utc>>,
) -> bool {
    let Some(before) = ended_before else { return false };
    let now = standing(state, session_id).await;
    now.is_some_and(|(_, ended_at)| ended_at.is_none_or(|at| at == before))
}

#[derive(Debug, PartialEq, Eq)]
enum Line {
    Shown,
    Ended(String),
    /// The record of an end, maybe of one before this stream.
    Recorded(String),
    /// Frames are missing, maybe the end of the session among them.
    Lost,
    Other,
}

fn line_of(frame: &str, session_id: &str) -> Line {
    let Ok(event) = serde_json::from_str::<ServerEvent>(frame) else { return Line::Other };
    if matches!(event, ServerEvent::Resync { .. }) {
        return Line::Lost;
    }
    if client_scope::session_of(&event) != Some(session_id) {
        return Line::Other;
    }
    match event {
        ServerEvent::TextDelta { .. } => Line::Shown,
        ServerEvent::Stream { data, .. } if shows(&data) => Line::Shown,
        ServerEvent::SessionEnded { reason, .. } => Line::Ended(reason.as_str().to_owned()),
        // The end of a session whose daemon or machine is lost comes only so.
        ServerEvent::Event { event } => match event.kind.as_str() {
            kind::SESSION_ENDED => {
                let reason = event.detail.get("end_reason").and_then(Value::as_str);
                Line::Recorded(reason.unwrap_or("other").to_owned())
            }
            kind::SESSION_ARCHIVED => Line::Ended("archived".to_owned()),
            _ => Line::Other,
        },
        _ => Line::Other,
    }
}

/// The words of the reply and the end of the turn.
fn shows(data: &AgentEvent) -> bool {
    match data {
        AgentEvent::Text { meta: false, kind: None, .. } => prompt_of(data).is_none(),
        AgentEvent::Reply { .. } | AgentEvent::TurnEnd { .. } => true,
        _ => false,
    }
}
