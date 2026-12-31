//! `/api/v1/uploads`: a file on its way in, part by part.
//!
//! `POST` begins one, `PUT …/parts/{n}` takes each part as a raw body that goes
//! to the blob store while it arrives, `POST …/finish` makes a file of them and
//! names it for the request that uses it. `GET` tells a sender that comes back
//! what is missing, `DELETE` removes everything at once. Each reaches uploads of
//! the caller only.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Extension, Json};
use cctui_proto::api::uploads::{PART_HASH_HEADER, UploadRequest, UploadState, UploadedFile};
use cctui_server_blobs::files::{self, Announced, PART_BYTES, Sent, UploadError};
use cctui_server_blobs::routes::MAX_UNLINKED_BLOB_BYTES_PER_USER;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::error::AppError;
use uuid::Uuid;

use crate::state::AppState;

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn begin(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(asked): Json<UploadRequest>,
) -> Result<(StatusCode, Json<UploadState>), AppError> {
    let name = cctui_server_sessions::uploads::sanitize_upload_name(&asked.name)?;
    let caps = super::server_settings::cached_upload_caps(&state);
    let size = asked.size;
    if size == 0 {
        return Err(AppError::bad_request("an empty file is not uploaded in parts"));
    }
    if size > caps.max_file_bytes {
        return Err(AppError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("file {name:?} is {size} bytes; per-file cap is {}", caps.max_file_bytes),
        ));
    }
    // Room for one full request and the next one being prepared.
    let twice = i64::try_from(caps.max_total_bytes.saturating_mul(2)).unwrap_or(i64::MAX);
    let file = Announced {
        user_id: ctx.user_id,
        name: name.clone(),
        size,
        content_type: asked.content_type,
        unused_cap: twice.max(MAX_UNLINKED_BLOB_BYTES_PER_USER),
    };
    let id = files::begin(&state.pool, &file).await.map_err(refusal)?;
    let begun =
        UploadState { id, name, size, part_bytes: PART_BYTES, received: Vec::new(), hash: None };
    Ok((StatusCode::CREATED, Json(begun)))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn progress(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<UploadState>, AppError> {
    let files::Progress { name, size, received, hash } =
        files::progress(&state.pool, ctx.user_id, id).await.map_err(refusal)?;
    Ok(Json(UploadState { id, name, size, part_bytes: PART_BYTES, received, hash }))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn take_part(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path((upload, part)): Path<(Uuid, u32)>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, AppError> {
    let size = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .ok_or_else(|| AppError::new(StatusCode::LENGTH_REQUIRED, "a part has to say its size"))?;
    let sha256 =
        headers.get(PART_HASH_HEADER).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase);
    let sent = Sent { user_id: ctx.user_id, upload, part, size, sha256 };
    files::take_part(&state.pool, &sent, body.into_data_stream()).await.map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn finish(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<UploadedFile>, AppError> {
    let hash = files::finish(&state.pool, ctx.user_id, id).await.map_err(refusal)?;
    let name = files::progress(&state.pool, ctx.user_id, id).await.map_err(refusal)?.name;
    Ok(Json(UploadedFile { name, hash }))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn cancel(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    files::cancel(&state.pool, ctx.user_id, id).await.map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}

fn refusal(e: UploadError) -> AppError {
    match e {
        UploadError::Broken(why) => {
            AppError::new(StatusCode::BAD_REQUEST, format!("a part did not arrive whole: {why}"))
        }
        UploadError::Gone => AppError::new(
            StatusCode::NOT_FOUND,
            "this upload is gone: it was cancelled, or nobody continued it for a day",
        ),
        UploadError::Incomplete => {
            AppError::new(StatusCode::CONFLICT, "parts of this file are still missing")
        }
        UploadError::Quota => AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many uploaded files are waiting to be used; unused ones go after a day",
        ),
        UploadError::NeedsStore => AppError::new(
            StatusCode::NOT_IMPLEMENTED,
            "this server keeps its files in the database; large files need a blob store \
             (CCTUI_BLOB_PATH or CCTUI_BLOB_S3_BUCKET)",
        ),
        UploadError::Store(why) => {
            tracing::error!("storing an upload: {why}");
            AppError::new(StatusCode::INTERNAL_SERVER_ERROR, "could not store the file")
        }
    }
}
