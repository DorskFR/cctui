use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::auth::{AuthContext, KeyKind, Scope};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::inbox::guards::{self, Lane};
use crate::inbox::store::{self, Cancel, Event, NewEvent, Retry};
use crate::inbox::{Source, Status};
use crate::scheduled_messages::MAX_HORIZON_DAYS;

type ApiResult<T> = Result<T, AppError>;
type Window = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_PAYLOAD_BYTES: usize = 8 * 1024;
const MAX_SOURCE_ID_CHARS: usize = 256;
const MAX_TOPIC_CHARS: usize = 120;
pub const DEFAULT_TOPIC: &str = "default";
const SECRET_KEYS: &[&str] = &[
    "env",
    "secret",
    "secrets",
    "token",
    "password",
    "api_key",
    "apikey",
    "authorization",
    "cookie",
    "reply_url",
    "notify_secret",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEvent {
    pub session_id: Option<String>,
    pub preset: Option<String>,
    pub topic: Option<String>,
    pub source: String,
    pub source_id: Option<String>,
    pub body: String,
    pub payload: Option<Value>,
    pub not_before: Option<String>,
    pub expires_at: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Session(String),
    /// `preset` is the preset's id or name.
    Preset {
        preset: String,
        topic: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValidEvent {
    pub target: Target,
    pub source: Source,
    pub source_id: Option<String>,
    pub body: String,
    pub payload: Option<Value>,
    pub not_before: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CreateEventResponse {
    pub id: Uuid,
    pub status: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub lane: Option<String>,
    pub status: Option<String>,
}

fn bad_request(msg: impl Into<String>) -> AppError {
    AppError::bad_request(msg)
}

fn not_found() -> AppError {
    AppError::not_found("no inbox event with that id")
}

fn non_blank(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn target(req: &CreateEvent) -> Result<Target, String> {
    match (non_blank(req.session_id.as_deref()), non_blank(req.preset.as_deref())) {
        (Some(_), Some(_)) => Err("pass session_id or preset, not both".into()),
        (Some(_), None) if req.topic.is_some() => {
            Err("topic applies to preset targets only".into())
        }
        (Some(id), None) => Ok(Target::Session(id.to_owned())),
        (None, Some(preset)) => {
            let topic = non_blank(req.topic.as_deref()).unwrap_or(DEFAULT_TOPIC);
            if topic.chars().count() > MAX_TOPIC_CHARS {
                return Err(format!("topic must be at most {MAX_TOPIC_CHARS} characters"));
            }
            Ok(Target::Preset { preset: preset.to_owned(), topic: topic.to_owned() })
        }
        (None, None) => Err("session_id or preset is required".into()),
    }
}

fn source_id(source: Source, raw: Option<&str>) -> Result<Option<String>, String> {
    let id = raw.map(str::trim).filter(|id| !id.is_empty());
    match id {
        None if source.requires_source_id() => Err(format!(
            "source_id is required for source '{}': pass the upstream delivery id",
            source.as_str()
        )),
        Some(id) if id.chars().count() > MAX_SOURCE_ID_CHARS => {
            Err(format!("source_id must be at most {MAX_SOURCE_ID_CHARS} characters"))
        }
        id => Ok(id.map(ToOwned::to_owned)),
    }
}

fn secret_key(value: &Value) -> Option<&str> {
    match value {
        Value::Object(map) => map.iter().find_map(|(key, inner)| {
            let lower = key.to_ascii_lowercase();
            let secret = SECRET_KEYS.contains(&lower.as_str())
                || ["_secret", "_token", "_password"].iter().any(|&s| lower.ends_with(s));
            if secret { Some(key.as_str()) } else { secret_key(inner) }
        }),
        Value::Array(items) => items.iter().find_map(secret_key),
        _ => None,
    }
}

fn payload(raw: Option<Value>) -> Result<Option<Value>, String> {
    let Some(value) = raw.filter(|v| !v.is_null()) else { return Ok(None) };
    if !value.is_object() {
        return Err("payload must be a JSON object".into());
    }
    if value.to_string().len() > MAX_PAYLOAD_BYTES {
        return Err(format!("payload must be at most {MAX_PAYLOAD_BYTES} bytes"));
    }
    if value.get("kind").and_then(Value::as_str) == Some(crate::scheduled_messages::KIND) {
        return Err(format!(
            "payload.kind '{}' marks a message a person scheduled: send one with \
             POST /sessions/{{id}}/message and deliver_at",
            crate::scheduled_messages::KIND
        ));
    }
    if let Some(key) = secret_key(&value) {
        return Err(format!("payload must not carry secrets: drop '{key}'"));
    }
    Ok(Some(value))
}

fn timestamp(field: &str, raw: Option<&str>) -> Result<Option<DateTime<Utc>>, String> {
    raw.map(|raw| {
        DateTime::parse_from_rfc3339(raw.trim())
            .map(|at| at.with_timezone(&Utc))
            .map_err(|_| format!("{field} must be an RFC3339 timestamp"))
    })
    .transpose()
}

fn schedule(req: &CreateEvent, now: DateTime<Utc>) -> Result<Window, String> {
    let not_before = timestamp("not_before", req.not_before.as_deref())?;
    let expires_at = timestamp("expires_at", req.expires_at.as_deref())?;
    if not_before.is_some_and(|at| at > now + Duration::days(MAX_HORIZON_DAYS)) {
        return Err(format!("not_before must be at most {MAX_HORIZON_DAYS} days ahead"));
    }
    let earliest = not_before.map_or(now, |at| at.max(now));
    if expires_at.is_some_and(|at| at <= earliest) {
        return Err("expires_at must be after now and after not_before".into());
    }
    Ok((not_before, expires_at))
}

pub fn validate(req: CreateEvent, now: DateTime<Utc>) -> Result<ValidEvent, String> {
    let target = target(&req)?;
    let source = Source::parse(req.source.trim()).ok_or_else(|| {
        format!(
            "unknown source '{}': one of n8n, webhook, schedule, timer, outcome, approval, human",
            req.source
        )
    })?;
    let source_id = source_id(source, req.source_id.as_deref())?;
    if req.body.trim().is_empty() {
        return Err("body must not be empty".into());
    }
    if req.body.len() > MAX_BODY_BYTES {
        return Err(format!("body must be at most {MAX_BODY_BYTES} bytes"));
    }
    let (not_before, expires_at) = schedule(&req, now)?;
    Ok(ValidEvent {
        target,
        source,
        source_id,
        body: req.body,
        payload: payload(req.payload)?,
        not_before,
        expires_at,
    })
}

/// The agent reads the source as who speaks to it, so a person's word takes a
/// person's key.
fn refuse_a_persons_word(
    kind: Option<&KeyKind>,
    ctx: &AuthContext,
    source: Source,
) -> ApiResult<()> {
    let inferred = KeyKind::inferred(ctx);
    if !matches!(source, Source::Human | Source::Approval) || kind.unwrap_or(&inferred).is_human() {
        return Ok(());
    }
    Err(AppError::forbidden(format!(
        "source '{}' stands for a person and needs a person's key; name what sends the event",
        source.as_str()
    )))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Json(req): Json<CreateEvent>,
) -> ApiResult<(StatusCode, Json<CreateEventResponse>)> {
    let event = validate(req, Utc::now()).map_err(bad_request)?;
    refuse_a_persons_word(kind.as_deref(), &ctx, event.source)?;
    let lane_id = match &event.target {
        Target::Session(session_id) => session_target(&state, &ctx, session_id).await?,
        Target::Preset { preset, topic } => {
            preset_target(&state, &ctx, kind.as_deref(), preset, topic, event.source).await?
        }
    };
    let inserted = store::insert_event(
        state.pool(),
        &NewEvent {
            lane_id,
            user_id: ctx.user_id,
            source: event.source,
            source_id: event.source_id.as_deref(),
            body: &event.body,
            payload: event.payload.as_ref(),
            not_before: event.not_before,
            expires_at: event.expires_at,
        },
    )
    .await?;
    if !inserted.deduplicated {
        crate::inbox::deliver::wake_lane(&state, lane_id);
    }
    let status = if inserted.deduplicated { "deduplicated" } else { "accepted" };
    Ok((StatusCode::ACCEPTED, Json(CreateEventResponse { id: inserted.id, status: status.into() })))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
async fn session_target<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
) -> ApiResult<Uuid> {
    crate::authz::authorize_session_write(ctx, session_id, state.pool())
        .await
        .map_err(|code| AppError::new(code, "no session you can write to with that id"))?;
    let owner = store::session_lane_owner(state.pool(), session_id)
        .await?
        .ok_or_else(|| AppError::not_found("no session with that id"))?
        .unwrap_or(ctx.user_id);
    Ok(store::session_lane(state.pool(), owner, session_id).await?)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn preset_target<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    kind: Option<&KeyKind>,
    preset: &str,
    topic: &str,
    source: Source,
) -> ApiResult<Uuid> {
    let missing = || AppError::not_found("no preset of yours by that id or name");
    let found = crate::inbox::preset::find(state.pool(), ctx.owner_filter(), preset)
        .await?
        .ok_or_else(missing)?;
    if source.requires_source_id() && !found.external_sources {
        return Err(AppError::forbidden(
            "this preset does not accept external sources: set external_sources on it",
        ));
    }
    let runs = crate::presets::store::get(state.pool(), Some(found.user_id), found.id)
        .await?
        .ok_or_else(missing)?;
    crate::routes::spawn::refuse_wider(kind, ctx, runs.permission_mode)?;
    Ok(crate::inbox::preset::lane(state.pool(), found.user_id, found.id, topic).await?)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<Event>>> {
    let status = query
        .status
        .as_deref()
        .map(|raw| Status::parse(raw).ok_or_else(|| bad_request(format!("unknown status '{raw}'"))))
        .transpose()?;
    let lane = query.lane.as_deref().filter(|lane| !lane.is_empty());
    Ok(Json(store::list(state.pool(), ctx.owner_filter(), lane, status).await?))
}

pub async fn get_one<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Event>> {
    store::get(state.pool(), ctx.owner_filter(), id).await?.map(Json).ok_or_else(not_found)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn set_lane_paused<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    lane_id: Uuid,
    paused: bool,
) -> ApiResult<Json<Lane>> {
    ctx.requires(Scope::Dispatch)
        .map_err(|code| AppError::new(code, "pausing an inbox lane needs the dispatch scope"))?;
    let lane = guards::set_paused(state.pool(), ctx.owner_filter(), lane_id, paused)
        .await?
        .ok_or_else(|| AppError::not_found("no inbox lane with that id"))?;
    if !paused {
        crate::inbox::deliver::wake_lane(state, lane_id);
    }
    Ok(Json(lane))
}

pub async fn pause_lane<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Lane>> {
    set_lane_paused(&state, &ctx, id, true).await
}

pub async fn resume_lane<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Lane>> {
    set_lane_paused(&state, &ctx, id, false).await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn cancel<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.requires(Scope::Dispatch).map_err(|code| {
        AppError::new(code, "cancelling an inbox event needs the dispatch scope")
    })?;
    match store::cancel(state.pool(), ctx.owner_filter(), id).await? {
        Cancel::Cancelled => Ok(StatusCode::NO_CONTENT),
        Cancel::NotFound => Err(not_found()),
        Cancel::NotCancellable(status) => Err(AppError::conflict(format!(
            "the event is {status}: only a pending or dead event can be cancelled"
        ))),
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn retry<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    match store::retry(state.pool(), ctx.owner_filter(), id).await? {
        Retry::Retried { lane_id } => {
            crate::inbox::deliver::wake_lane(&state, lane_id);
            Ok(StatusCode::NO_CONTENT)
        }
        Retry::NotFound => Err(not_found()),
        Retry::NotDead(status) => Err(AppError::conflict(format!(
            "the event is {status}: only a dead event can be retried"
        ))),
    }
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
