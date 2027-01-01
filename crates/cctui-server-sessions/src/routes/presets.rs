use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use uuid::Uuid;

use cctui_proto::api::presets::{LaunchPreset, LaunchPresetRequest, PresetRun, RepeatDraftRequest};

use crate::auth::{AuthContext, KeyKind, Scope};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::presets::store::{self, WriteError};
use crate::presets::{ValidPreset, validate};
use crate::routes::spawn::sharing::{self, SHARING_CONFIRM_HEADER};

type ApiResult<T> = Result<T, AppError>;

fn not_found() -> AppError {
    AppError::not_found("no preset with that id")
}

#[must_use]
pub fn write_error(e: WriteError) -> AppError {
    match e {
        WriteError::Invalid(msg) => AppError::bad_request(msg),
        WriteError::NameTaken => AppError::conflict("you already have a preset with that name"),
        WriteError::Db(e) => e.into(),
    }
}

pub(crate) fn writable(ctx: &AuthContext, req: &LaunchPresetRequest) -> ApiResult<ValidPreset> {
    ctx.requires(Scope::Spawn)
        .map_err(|code| AppError::new(code, "changing a preset needs the spawn scope"))?;
    let preset = validate(req).map_err(AppError::bad_request)?;
    if matches!(preset.target, crate::presets::Target::Container { .. }) {
        dispatches(ctx)?;
    }
    Ok(preset)
}

fn dispatches(ctx: &AuthContext) -> ApiResult<()> {
    ctx.requires(Scope::Dispatch).map_err(|code| {
        AppError::new(code, "a preset that runs on a dispatcher needs the dispatch scope")
    })
}

pub async fn list<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> ApiResult<Json<Vec<LaunchPreset>>> {
    Ok(Json(store::list(state.pool(), ctx.owner_filter()).await?))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<LaunchPresetRequest>,
) -> ApiResult<(StatusCode, Json<LaunchPreset>)> {
    let preset = writable(&ctx, &req)?;
    let created = store::create_written(state.pool(), ctx.user_id, &preset, Some(&ctx))
        .await
        .map_err(write_error)?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn get_one<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<LaunchPreset>> {
    store::get(state.pool(), ctx.owner_filter(), id).await?.map(Json).ok_or_else(not_found)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn update<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<LaunchPresetRequest>,
) -> ApiResult<Json<LaunchPreset>> {
    let preset = writable(&ctx, &req)?;
    store::update_written(state.pool(), ctx.owner_filter(), id, &preset, Some(&ctx), None)
        .await
        .map_err(write_error)?
        .map(Json)
        .ok_or_else(not_found)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn delete<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    ctx.requires(Scope::Spawn)
        .map_err(|code| AppError::new(code, "deleting a preset needs the spawn scope"))?;
    if store::delete(state.pool(), ctx.owner_filter(), id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found())
    }
}

/// `PUT /presets/{id}/attachments` — `multipart/form-data`. Replace the files
/// every run of the preset gets, the way a draft keeps its own.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn put_attachments<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    multipart: Multipart,
) -> ApiResult<Json<LaunchPreset>> {
    ctx.requires(Scope::Spawn)
        .map_err(|code| AppError::new(code, "changing a preset needs the spawn scope"))?;
    let caps = state.cached_upload_caps();
    let parsed = crate::uploads::parse_upload_multipart(
        multipart,
        caps,
        crate::uploads::Namer { pool: state.pool(), user: Some(ctx.user_id) },
    )
    .await?;
    store::set_files::<S>(state.pool(), ctx.owner_filter(), id, &parsed.raw)
        .await
        .map_err(write_error)?
        .map(Json)
        .ok_or_else(not_found)
}

/// `POST /sessions/{id}/schedule-repeat`: the draft becomes a repeating schedule.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn repeat_draft<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(draft_id): Path<String>,
    Json(body): Json<RepeatDraftRequest>,
) -> ApiResult<(StatusCode, Json<LaunchPreset>)> {
    ctx.requires(Scope::Spawn)
        .map_err(|code| AppError::new(code, "scheduling a draft needs the spawn scope"))?;
    let preset = crate::presets::from_draft::repeat(&state, &ctx, &draft_id, &body).await?;
    Ok((StatusCode::CREATED, Json(preset)))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn run<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
) -> ApiResult<(StatusCode, Json<PresetRun>)> {
    ctx.requires(Scope::Spawn)
        .map_err(|code| AppError::new(code, "running a preset needs the spawn scope"))?;
    let preset = store::get(state.pool(), ctx.owner_filter(), id).await?.ok_or_else(not_found)?;
    crate::routes::spawn::refuse_wider(kind.as_deref(), &ctx, preset.permission_mode)?;
    let confirmed_machine = headers.get(SHARING_CONFIRM_HEADER).and_then(|v| v.to_str().ok());
    run_confirmed(&state, &ctx, id, confirmed_machine).await
}

/// Queue a run of preset `id`, refused up front when it would run a personal
/// harness login of another user that `ctx` has not confirmed sharing.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn run_confirmed<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    id: Uuid,
    confirmed_machine: Option<&str>,
) -> ApiResult<(StatusCode, Json<PresetRun>)> {
    run_started(state, ctx, id, confirmed_machine, None).await
}

/// [`run_confirmed`], for a session that starts the run within its own limits.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub(crate) async fn run_started<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    id: Uuid,
    confirmed_machine: Option<&str>,
    start: Option<&crate::inbox::schedule::Start>,
) -> ApiResult<(StatusCode, Json<PresetRun>)> {
    let preset = store::get(state.pool(), ctx.owner_filter(), id).await?.ok_or_else(not_found)?;
    if preset.dispatcher_id.is_some() {
        dispatches(ctx)?;
    }
    if let Some(machine) = preset.machine_id.filter(|_| preset.user_id == ctx.user_id) {
        sharing::require_confirmed(
            state,
            ctx,
            &machine.to_string(),
            preset.adapter_id.as_deref(),
            confirmed_machine,
        )
        .await?;
    }
    let (lane_id, event) =
        crate::inbox::schedule::run_as(state.pool(), ctx.owner_filter(), id, start)
            .await?
            .ok_or_else(not_found)?;
    crate::inbox::deliver::wake_lane(state, lane_id);
    Ok((StatusCode::ACCEPTED, Json(PresetRun { event_id: event.id, lane_id })))
}
