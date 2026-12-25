//! Working-directory autocomplete + git facts for the spawn dialog.
//!
//! `GET /machines/{machine_id}/fs/dirs?path=…` asks the machine's daemon for
//! the sub-directories of `path` and returns their names.
//! `GET /machines/{machine_id}/fs/gitinfo?path=…` returns the branch / detached
//! HEAD of `path` (the daemon refuses paths outside its allowed roots).
//! `GET /machines/{machine_id}/fs/file?path=…&session_id=…` serves one file
//! an agent linked in a message: small files stream back inline (sniffed
//! content type, `ETag` by content hash), large ones redirect to the session's
//! content-addressed blob the daemon uploaded.
//! The daemon answers over its existing WS with the same `request_id` + oneshot pattern as
//! mid-chat file staging. Ownership rule matches spawn: the machine
//! must belong to the requesting user (admin tokens may browse any machine) —
//! no path restriction beyond that, since machine owners can already spawn
//! arbitrary commands.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Extension, Json};
use base64::Engine;
use cctui_proto::git::GitInfo;
use cctui_proto::media::sniff_media_type;
use cctui_proto::models::{Liveness, SessionStatus};
use cctui_proto::ws::{READ_FILE_MAX_BYTES, ReadFileErrorKind, ReadFileOk, ReadFileRefusal};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::bus;
use crate::context::SessionsContext;
use crate::error::AppError;

type SessionLivenessRow = (Option<Uuid>, Option<String>, String, DateTime<Utc>, DateTime<Utc>);

#[derive(Debug, Deserialize)]
pub struct ListDirsParams {
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct ListDirsResponse {
    pub dirs: Vec<String>,
}

// Machine ownership is enforced by the `Resource(Machine, Read, IdFrom::Path
// ("machine_id"))` guard in `authz.rs`: the `enforce_route` middleware
// resolves `machines.user_id` and applies `admin || owner == caller` before this
// handler runs (404 unknown machine / 403 not-your-machine / admin bypass). The
// handler only needs the machine id to talk to the daemon.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn list_dirs<S: SessionsContext>(
    State(state): State<S>,
    Path(machine_id): Path<String>,
    Query(params): Query<ListDirsParams>,
) -> Result<Json<ListDirsResponse>, AppError> {
    let machine_uuid = Uuid::parse_str(&machine_id)
        .map_err(|_| AppError::bad_request("machine_id must be a uuid"))?;

    match bus::list_dirs(&state, machine_uuid, params.path).await {
        Ok(dirs) => Ok(Json(ListDirsResponse { dirs })),
        Err(bus::BusError::NoDaemon(_)) => {
            Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "daemon offline"))
        }
        Err(bus::BusError::Timeout) => {
            Err(AppError::new(StatusCode::GATEWAY_TIMEOUT, "timed out waiting for the daemon"))
        }
        Err(bus::BusError::ListDirs(msg)) if is_missing_dir(&msg) => Err(AppError::not_found(msg)),
        Err(bus::BusError::ListDirs(msg)) => Err(AppError::bad_request(msg)),
        Err(e) => Err(AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

/// Whether the daemon on `machine_uuid` reports `path` as absent. A daemon it
/// cannot reach, a timeout, or a refusal unrelated to existence is not a miss.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn dir_missing<S: SessionsContext>(state: &S, machine_uuid: Uuid, path: &str) -> bool {
    matches!(
        bus::list_dirs(state, machine_uuid, path.to_owned()).await,
        Err(bus::BusError::ListDirs(msg)) if is_missing_dir(&msg)
    )
}

/// The daemon's listing error ends with the OS error: ENOENT (2) or ENOTDIR (20).
fn is_missing_dir(msg: &str) -> bool {
    msg.ends_with("(os error 2)") || msg.ends_with("(os error 20)")
}

#[derive(Debug, Deserialize)]
pub struct GitInfoParams {
    pub path: String,
    /// Opt into the `git status` dirty check (subprocess on the daemon).
    #[serde(default)]
    pub dirty: bool,
}

/// Same ownership guard as [`list_dirs`].
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn git_info<S: SessionsContext>(
    State(state): State<S>,
    Path(machine_id): Path<String>,
    Query(params): Query<GitInfoParams>,
) -> Result<Json<GitInfo>, AppError> {
    let machine_uuid = Uuid::parse_str(&machine_id)
        .map_err(|_| AppError::bad_request("machine_id must be a uuid"))?;

    match bus::git_info(&state, machine_uuid, params.path, params.dirty).await {
        Ok(info) => Ok(Json(info)),
        Err(bus::BusError::NoDaemon(_)) => {
            Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "daemon offline"))
        }
        Err(bus::BusError::Timeout) => {
            Err(AppError::new(StatusCode::GATEWAY_TIMEOUT, "timed out waiting for the daemon"))
        }
        Err(bus::BusError::GitInfo(msg)) => Err(AppError::bad_request(msg)),
        Err(e) => Err(AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

#[derive(Debug, Deserialize)]
pub struct ReadFileParams {
    pub path: String,
    /// Session the link came from. Required: it is what the path grant, the
    /// liveness gate and the session-read authz are all resolved against.
    pub session_id: String,
}

/// Machine ownership is the outer guard; this handler adds the three checks
/// that make the route conversation-scoped rather than a `$HOME` read:
/// session-read authz for the caller, a live (non-archived, non-dead) session,
/// and a path the agent actually linked in that session.
#[allow(clippy::too_long_first_doc_paragraph)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, machine_id = %machine_id))]
pub async fn read_file<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(machine_id): Path<String>,
    Query(params): Query<ReadFileParams>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let machine_uuid = Uuid::parse_str(&machine_id)
        .map_err(|_| AppError::bad_request("machine_id must be a uuid"))?;
    let path = params.path.trim().to_owned();
    if path.is_empty() {
        return Err(AppError::bad_request("path is required"));
    }
    let sid = params.session_id.trim().to_owned();
    if sid.is_empty() {
        return Err(AppError::bad_request("session_id is required"));
    }

    let cwd = authorize_read(state.pool(), &ctx, machine_uuid, &sid, &path).await?;
    serve_read(&state, machine_uuid, &sid, &path, cwd, &headers).await
}

/// `GET /sessions/{id}/linked-file?path=…`.
///
/// Reads a path linked in this session
/// or, failing that, in the live session that linked it, from whichever machine
/// that session runs on. The daemon may be connected to any replica; the bus
/// forwards. The caller passes the same gates as `fs/file` against the owner.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn read_linked_file<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Query(params): Query<LinkedFileOwnerParams>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let path = params.path.trim().to_owned();
    if path.is_empty() {
        return Err(AppError::bad_request("path is required"));
    }
    let (owner, cwd) = authorize_linked_read(state.pool(), &ctx, &session_id, &path).await?;
    serve_read(&state, owner.machine_id, &owner.session_id, &path, cwd, &headers).await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn authorize_linked_read(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    sid: &str,
    path: &str,
) -> Result<(LinkedFileOwner, Option<String>), AppError> {
    crate::authz::authorize_session_read(ctx, sid, pool)
        .await
        .map_err(|status| AppError::new(status, "not allowed to read this session"))?;
    let owner = if path_is_linked(pool, sid, path).await? {
        let machine: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
                .bind(sid)
                .fetch_optional(pool)
                .await?;
        machine
            .flatten()
            .map(|machine_id| LinkedFileOwner { session_id: sid.to_owned(), machine_id })
    } else {
        find_link_owner(pool, ctx, path, sid).await?
    };
    let owner = owner
        .ok_or_else(|| AppError::not_found("path is not linked in any session you can read"))?;
    crate::authz::authorize_machine_read(ctx, owner.machine_id, pool)
        .await
        .map_err(|status| AppError::new(status, "not allowed to read this machine"))?;
    let cwd = authorize_read(pool, ctx, owner.machine_id, &owner.session_id, path).await?;
    Ok((owner, cwd))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn serve_read<S: SessionsContext>(
    state: &S,
    machine_uuid: Uuid,
    sid: &str,
    path: &str,
    cwd: Option<String>,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let file = match bus::read_file(state, machine_uuid, path.to_owned(), READ_FILE_MAX_BYTES, cwd)
        .await
    {
        Ok(file) => file,
        Err(bus::BusError::NoDaemon(_)) => {
            return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "daemon offline"));
        }
        Err(bus::BusError::Timeout) => {
            return Err(AppError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timed out waiting for the daemon",
            ));
        }
        Err(bus::BusError::ReadFile(refusal)) => {
            tracing::warn!(
                %machine_uuid, %path, kind = ?refusal.kind, msg = %refusal.message,
                "read-file refused"
            );
            return Ok(refusal_response(&refusal));
        }
        Err(e) => return Err(AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };

    if let Some(hash) = file.blob_hash.as_deref()
        && !record_blob_link(state.pool(), sid, hash).await?
    {
        return Err(AppError::new(
            StatusCode::BAD_GATEWAY,
            "daemon named a blob it did not upload",
        ));
    }
    file_response(&file, Some(sid), headers)
}

/// The three gates that make `fs/file` conversation-scoped, in the order that
/// leaks least: caller may read the session, the session is live, the path was
/// linked in it. Returns the session's working dir for the daemon's own root
/// check.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn authorize_read(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    machine_uuid: Uuid,
    sid: &str,
    path: &str,
) -> Result<Option<String>, AppError> {
    crate::authz::authorize_session_read(ctx, sid, pool)
        .await
        .map_err(|status| AppError::new(status, "not allowed to read this session"))?;

    let row: Option<SessionLivenessRow> = sqlx::query_as(
        "SELECT machine_uuid, working_dir, status, registered_at, last_heartbeat \
             FROM sessions WHERE id = $1",
    )
    .bind(sid)
    .fetch_optional(pool)
    .await?;
    let Some((machine, cwd, status, registered_at, last_heartbeat)) = row else {
        return Err(AppError::not_found("unknown session_id"));
    };
    if machine != Some(machine_uuid) {
        return Err(AppError::bad_request("session_id does not belong to this machine"));
    }

    let (session_status, liveness) =
        crate::routes::sessions::resolve_status_liveness(&status, registered_at, last_heartbeat);
    if session_status == SessionStatus::Archived || liveness == Liveness::Dead {
        tracing::warn!(%sid, %path, ?session_status, ?liveness, "read-file refused: session not live");
        return Err(AppError::forbidden("session is no longer live"));
    }

    if !path_is_linked(pool, sid, path).await? {
        tracing::warn!(%sid, %path, "read-file refused: path not linked in this session");
        return Err(AppError::forbidden("path was not linked in this session"));
    }
    Ok(cwd)
}

/// Where a linked path actually lives, so a viewer refused on its own machine
/// can re-ask the machine that owns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkedFileOwner {
    /// Session the agent linked the path in.
    pub session_id: String,
    pub machine_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct LinkedFileOwnerParams {
    pub path: String,
}

/// How many link rows are considered before giving up. A path linked in more
/// sessions than this is served by whichever of the first few the caller can
/// read; the viewer only needs one that works.
const OWNER_CANDIDATES: i64 = 16;

/// `GET /sessions/{id}/linked-file-owner?path=…`. The session and machine that
/// linked `path`, for a viewer whose own session did not.
///
/// A path linked by a child session running on another machine is refused by
/// the wrong daemon; this names the right one so the viewer re-issues its read
/// against `/machines/{machine_id}/fs/file` with the owning `session_id`. Every
/// gate on that route still applies — this route only discloses sessions the
/// caller may already read.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn linked_file_owner<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Query(params): Query<LinkedFileOwnerParams>,
) -> Result<Json<LinkedFileOwner>, AppError> {
    let path = params.path.trim();
    if path.is_empty() {
        return Err(AppError::bad_request("path is required"));
    }
    find_link_owner(state.pool(), &ctx, path, &session_id).await?.map_or_else(
        || Err(AppError::not_found("path is not linked in any session you can read")),
        |owner| Ok(Json(owner)),
    )
}

/// `(session_id, machine_uuid, status, registered_at, last_heartbeat)` of one
/// candidate owner of a linked path.
type LinkOwnerRow = (String, Option<Uuid>, String, DateTime<Utc>, DateTime<Utc>);

/// The first session other than `asked` that linked `path`, is live, and the
/// caller may read. Newest link first, so a re-run of the same work wins.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn find_link_owner(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    path: &str,
    asked: &str,
) -> Result<Option<LinkedFileOwner>, AppError> {
    let rows: Vec<LinkOwnerRow> = sqlx::query_as(
        "SELECT l.session_id, s.machine_uuid, s.status, s.registered_at, s.last_heartbeat \
         FROM session_file_links l JOIN sessions s ON s.id = l.session_id \
         WHERE l.path = $1 AND l.session_id <> $2 AND s.machine_uuid IS NOT NULL \
         ORDER BY l.first_seen_at DESC LIMIT $3",
    )
    .bind(path)
    .bind(asked)
    .bind(OWNER_CANDIDATES)
    .fetch_all(pool)
    .await?;
    for (sid, machine, status, registered_at, last_heartbeat) in rows {
        let Some(machine_id) = machine else { continue };
        let (session_status, liveness) = crate::routes::sessions::resolve_status_liveness(
            &status,
            registered_at,
            last_heartbeat,
        );
        if session_status == SessionStatus::Archived || liveness == Liveness::Dead {
            continue;
        }
        if crate::authz::authorize_session_read(ctx, &sid, pool).await.is_ok() {
            return Ok(Some(LinkedFileOwner { session_id: sid, machine_id }));
        }
    }
    Ok(None)
}

const MAX_LINKS_PER_EVENT: usize = 64;

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn path_is_linked(
    pool: &sqlx::PgPool,
    session_id: &str,
    path: &str,
) -> Result<bool, sqlx::Error> {
    let hit: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM session_file_links WHERE session_id = $1 AND path = $2")
            .bind(session_id)
            .bind(path)
            .fetch_optional(pool)
            .await?;
    Ok(hit.is_some())
}

/// Links only the hashes the session's owner uploaded or attached to this
/// session: a daemon naming a hash proves nothing about holding its bytes.
const LINK_BLOBS_SQL: &str = "INSERT INTO session_blob_links (session_id, hash) \
     SELECT $1, h FROM UNNEST($2::text[]) AS h \
     WHERE EXISTS (SELECT 1 FROM blob_uploaders u JOIN sessions s ON s.user_id = u.user_id \
                   WHERE s.id = $1 AND u.hash = h) \
        OR EXISTS (SELECT 1 FROM session_attachments a WHERE a.session_id = $1 AND a.hash = h) \
     ON CONFLICT DO NOTHING";

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn record_blob_link(
    pool: &sqlx::PgPool,
    session_id: &str,
    hash: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query(LINK_BLOBS_SQL).bind(session_id).bind(vec![hash]).execute(pool).await?;
    let linked: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM session_blob_links WHERE session_id = $1 AND hash = $2")
            .bind(session_id)
            .bind(hash)
            .fetch_optional(pool)
            .await?;
    Ok(linked.is_some())
}

/// Grant every local path and blob reference an event mentions, so the paths
/// the renderer will linkify are exactly the ones the read route will serve.
pub async fn record_links(
    pool: &sqlx::PgPool,
    session_id: &str,
    (paths, blobs): &(Vec<String>, Vec<String>),
) -> Result<(), sqlx::Error> {
    if !paths.is_empty() {
        sqlx::query(
            "INSERT INTO session_file_links (session_id, path) \
             SELECT $1, * FROM UNNEST($2::text[]) ON CONFLICT DO NOTHING",
        )
        .bind(session_id)
        .bind(paths)
        .execute(pool)
        .await?;
    }
    if !blobs.is_empty() {
        sqlx::query(LINK_BLOBS_SQL).bind(session_id).bind(blobs).execute(pool).await?;
    }
    Ok(())
}

/// Rust twin of `markdown.ts`'s `LOCAL_PATH`: absolute or `~/`-relative paths
/// with a file extension, plus the `blob_id` of every embedded blob reference.
#[must_use]
pub fn extract_links(payload: &serde_json::Value) -> (Vec<String>, Vec<String>) {
    let mut paths = std::collections::BTreeSet::new();
    let mut blobs = std::collections::BTreeSet::new();
    walk(payload, &mut paths, &mut blobs);
    (
        paths.into_iter().take(MAX_LINKS_PER_EVENT).collect(),
        blobs.into_iter().take(MAX_LINKS_PER_EVENT).collect(),
    )
}

fn walk(
    v: &serde_json::Value,
    paths: &mut std::collections::BTreeSet<String>,
    blobs: &mut std::collections::BTreeSet<String>,
) {
    match v {
        serde_json::Value::String(s) => scan_paths(s, paths),
        serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, paths, blobs)),
        serde_json::Value::Object(o) => {
            for (k, val) in o {
                if k == "blob_id"
                    && let Some(h) = val.as_str()
                    && h.len() == 64
                    && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    blobs.insert(h.to_owned());
                    continue;
                }
                walk(val, paths, blobs);
            }
        }
        _ => {}
    }
}

/// The shared scanner in `cctui_proto::paths` is the one implementation the
/// server, the TUI and the webui regex are held to.
fn scan_paths(s: &str, out: &mut std::collections::BTreeSet<String>) {
    cctui_proto::paths::scan_into(s, out);
}

/// Body of a refused read. A superset of `ApiError`, so a client that only
/// knows `error` is unaffected, while the viewer reads the folder list instead
/// of finding it inside the prose.
#[derive(Debug, Serialize)]
pub struct ReadFileRefusalBody {
    pub error: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allowed_folders: Vec<String>,
}

#[must_use]
pub fn refusal_body(refusal: &ReadFileRefusal) -> (StatusCode, ReadFileRefusalBody) {
    (
        read_error_status(refusal.kind),
        ReadFileRefusalBody {
            error: refusal.message.clone(),
            allowed_folders: refusal.allowed_folders.clone(),
        },
    )
}

fn refusal_response(refusal: &ReadFileRefusal) -> Response {
    let (status, body) = refusal_body(refusal);
    (status, Json(body)).into_response()
}

const fn read_error_status(kind: ReadFileErrorKind) -> StatusCode {
    match kind {
        ReadFileErrorKind::Denied => StatusCode::FORBIDDEN,
        ReadFileErrorKind::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        ReadFileErrorKind::NotFound => StatusCode::NOT_FOUND,
        ReadFileErrorKind::Io => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub use cctui_server_kernel::headers::content_disposition;
use cctui_server_kernel::headers::percent_encode;

fn file_response(
    file: &ReadFileOk,
    session_id: Option<&str>,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let etag = format!("\"{}\"", file.sha256);
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        resp.headers_mut().insert(header::ETAG, etag.parse().expect("hex etag"));
        return Ok(resp);
    }

    if let Some(hash) = file.blob_hash.as_deref() {
        let Some(sid) = session_id else {
            return Err(AppError::conflict("session_id is required to fetch a file this large"));
        };
        let target =
            format!("/api/v1/sessions/{}/blobs/{}", percent_encode(sid), percent_encode(hash));
        return Ok(Redirect::temporary(&target).into_response());
    }

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(file.data.as_deref().unwrap_or_default())
        .map_err(|_| {
            AppError::new(StatusCode::BAD_GATEWAY, "daemon returned an undecodable payload")
        })?;
    let media_type = sniff_media_type(&file.name, &bytes);
    let disposition = content_disposition(media_type, &file.name);

    let mut resp = Response::new(axum::body::Body::from(bytes));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(media_type));
    h.insert(header::CONTENT_DISPOSITION, disposition.parse().expect("ascii disposition"));
    h.insert(header::ETAG, etag.parse().expect("hex etag"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, no-cache"));
    Ok(resp)
}

/// Connects a fake daemon for `machine` that answers one `ListDirs` with
/// `outcome`, and fails if anything else reaches it first.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn answer_list_dirs<S: SessionsContext>(
    state: &S,
    machine: Uuid,
    outcome: Result<Vec<String>, String>,
) -> tokio::task::JoinHandle<tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.bus().register_daemon(machine, Uuid::new_v4(), tx);
    let bus = state.bus().clone();
    tokio::spawn(async move {
        let Some(cctui_proto::ws::DaemonFrameDown::ListDirs { request_id, .. }) = rx.recv().await
        else {
            panic!("expected a ListDirs request");
        };
        assert!(bus.resolve_list_dirs(request_id, outcome));
        rx
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(name: &str, bytes: &[u8]) -> ReadFileOk {
        ReadFileOk {
            name: name.into(),
            size: bytes.len() as u64,
            sha256: "deadbeef".into(),
            media_type: None,
            data: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
            blob_hash: None,
        }
    }

    fn header(resp: &Response, name: header::HeaderName) -> &str {
        resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    #[test]
    fn inline_text_is_sniffed_and_served_inline_with_etag() {
        let resp = file_response(&ok("report.md", b"# hi\n"), None, &HeaderMap::new()).unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(header(&resp, header::CONTENT_TYPE), "text/markdown; charset=utf-8");
        assert_eq!(header(&resp, header::CONTENT_DISPOSITION), "inline; filename=\"report.md\"");
        assert_eq!(header(&resp, header::ETAG), "\"deadbeef\"");
        assert_eq!(header(&resp, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    }

    #[test]
    fn html_is_never_active_and_binaries_download() {
        let resp =
            file_response(&ok("x.html", b"<script>1</script>"), None, &HeaderMap::new()).unwrap();
        assert_eq!(header(&resp, header::CONTENT_TYPE), "text/plain; charset=utf-8");
        let resp = file_response(&ok("x.bin", &[0, 1, 2]), None, &HeaderMap::new()).unwrap();
        assert_eq!(header(&resp, header::CONTENT_TYPE), "application/octet-stream");
        assert_eq!(header(&resp, header::CONTENT_DISPOSITION), "attachment; filename=\"x.bin\"");
    }

    #[test]
    fn filename_is_escaped_and_non_ascii_gets_rfc5987_form() {
        assert_eq!(
            content_disposition("text/plain", "a\"b\\c.txt"),
            "inline; filename=\"a_b_c.txt\""
        );
        assert_eq!(
            content_disposition("application/octet-stream", "é.bin"),
            "attachment; filename=\"_.bin\"; filename*=UTF-8''%C3%A9.bin"
        );
    }

    #[test]
    fn matching_if_none_match_short_circuits_to_304() {
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, "\"deadbeef\"".parse().unwrap());
        let resp = file_response(&ok("a.txt", b"x"), None, &headers).unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn large_files_redirect_to_the_session_blob_and_need_a_session() {
        let mut file = ok("big.zip", b"");
        file.data = None;
        file.blob_hash = Some("ab".repeat(32));
        let resp = file_response(&file, Some("sess 1"), &HeaderMap::new()).unwrap();
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            header(&resp, header::LOCATION),
            format!("/api/v1/sessions/sess%201/blobs/{}", "ab".repeat(32))
        );
        let err = file_response(&file, None, &HeaderMap::new()).unwrap_err();
        assert!(matches!(err, AppError::Status(StatusCode::CONFLICT, _)));
    }

    #[test]
    fn only_linked_local_paths_are_extracted() {
        let payload = serde_json::json!({
            "content": "wrote /home/u/out/report.md and ~/shots/x.png, see https://ex.com/a/b.png",
            "nested": [{ "text": "also `/tmp/c.log`." }],
            "source": { "type": "cctui-blob", "blob_id": "ab".repeat(32) },
        });
        let (paths, blobs) = extract_links(&payload);
        assert_eq!(paths, vec!["/home/u/out/report.md", "/tmp/c.log", "~/shots/x.png"]);
        assert_eq!(blobs, vec!["ab".repeat(32)]);
    }

    #[test]
    fn names_with_spaces_are_extracted_without_swallowing_prose() {
        let payload = serde_json::json!({
            "a": "Attached file(s): /Users/u/Desktop/Screenshot 2026-09-29 at 10.11.12.png",
            "b": "see ~/Documents/My Report v2.pdf please",
            "c": "wrote /tmp/a.png and /tmp/b.png",
            "d": "cd /home/u/proj and /usr/bin",
            "e": "/tmp/notes at version 1.2",
        });
        assert_eq!(
            extract_links(&payload).0,
            vec![
                "/Users/u/Desktop/Screenshot 2026-09-29 at 10.11.12.png",
                "/tmp/a.png",
                "/tmp/b.png",
                "~/Documents/My Report v2.pdf",
            ]
        );
    }

    #[test]
    fn bare_urls_directories_and_extensionless_paths_are_not_grants() {
        let payload = serde_json::json!({
            "a": "https://ok.example/dir/file.md",
            "b": "cd /home/u/proj and /usr/bin",
            "c": "a/b.txt and 1/2.5",
            "d": "http://h/etc/passwd.conf",
        });
        assert_eq!(extract_links(&payload).0, Vec::<String>::new());
    }

    struct Fixture {
        pool: sqlx::PgPool,
        machine: Uuid,
        owner: AuthContext,
        stranger: AuthContext,
        session: String,
    }

    fn ctx(user_id: Uuid) -> AuthContext {
        AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: std::collections::BTreeSet::new(),
            expires_at: None,
        }
    }

    async fn fixture(tag: &str) -> Option<Fixture> {
        let url = cctui_server_kernel::test_support::db_url(tag)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let (owner, stranger, machine) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let session = format!("cct985-{tag}");
        for (uid, name) in [(owner, "owner"), (stranger, "stranger")] {
            sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
                .bind(uid)
                .bind(format!("{tag}-{name}"))
                .bind(format!("{tag}-{name}-hash"))
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(machine)
            .bind(owner)
            .bind(tag)
            .bind(format!("{tag}-mkey"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/home/u/proj', 'active')",
        )
        .bind(&session)
        .bind(machine)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
        Some(Fixture { pool, machine, owner: ctx(owner), stranger: ctx(stranger), session })
    }

    async fn cleanup(f: &Fixture) {
        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&f.session)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM machines WHERE id = $1")
            .bind(f.machine)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(vec![f.owner.user_id, f.stranger.user_id])
            .execute(&f.pool)
            .await
            .unwrap();
    }

    async fn seed_blob(pool: &sqlx::PgPool, tag: &str) -> String {
        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(format!(
            "{tag}-{}",
            Uuid::new_v4()
        )));
        sqlx::query(
            "INSERT INTO daemon_blobs (hash, media_type, byte_len, bytes) \
             VALUES ($1, 'image/png', 1, 'x')",
        )
        .bind(&hash)
        .execute(pool)
        .await
        .unwrap();
        hash
    }

    async fn linked_blobs(pool: &sqlx::PgPool, session: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT hash FROM session_blob_links WHERE session_id = $1 ORDER BY hash",
        )
        .bind(session)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_daemon_links_only_blobs_its_user_uploaded_or_attached_to_the_session() {
        let Some(f) = fixture("blob_link_provenance").await else { return };
        let own = seed_blob(&f.pool, "own").await;
        let foreign = seed_blob(&f.pool, "foreign").await;
        let attached = seed_blob(&f.pool, "attached").await;
        let unknown = seed_blob(&f.pool, "unknown").await;
        for (hash, uid) in [(&own, f.owner.user_id), (&foreign, f.stranger.user_id)] {
            sqlx::query("INSERT INTO blob_uploaders (hash, user_id) VALUES ($1, $2)")
                .bind(hash)
                .bind(uid)
                .execute(&f.pool)
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO session_attachments (session_id, name, hash, size) VALUES ($1, 'a.png', $2, 1)",
        )
        .bind(&f.session)
        .bind(&attached)
        .execute(&f.pool)
        .await
        .unwrap();

        let payload = serde_json::json!([
            {"blob_id": own}, {"blob_id": foreign}, {"blob_id": attached}, {"blob_id": unknown},
        ]);
        record_links(&f.pool, &f.session, &extract_links(&payload)).await.unwrap();
        let mut expected = vec![own.clone(), attached.clone()];
        expected.sort();
        assert_eq!(linked_blobs(&f.pool, &f.session).await, expected);

        assert!(!record_blob_link(&f.pool, &f.session, &foreign).await.unwrap());
        assert!(!record_blob_link(&f.pool, &f.session, &unknown).await.unwrap());
        assert!(record_blob_link(&f.pool, &f.session, &own).await.unwrap());

        sqlx::query("DELETE FROM session_attachments WHERE session_id = $1")
            .bind(&f.session)
            .execute(&f.pool)
            .await
            .unwrap();
        cleanup(&f).await;
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = ANY($1)")
            .bind(vec![own, foreign, attached, unknown])
            .execute(&f.pool)
            .await
            .unwrap();
    }

    fn status_of(e: &AppError) -> StatusCode {
        match e {
            AppError::Status(s, _) => *s,
            other => panic!("expected a status error, got {other:?}"),
        }
    }

    #[test]
    fn a_denial_body_lists_the_folders_instead_of_only_wording_them() {
        let refusal = ReadFileRefusal {
            kind: ReadFileErrorKind::Denied,
            message: "/x is outside the allowed roots: /tmp, /srv/app".into(),
            allowed_folders: vec!["/tmp".into(), "/srv/app".into()],
        };
        let (status, body) = refusal_body(&refusal);
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body.allowed_folders, ["/tmp", "/srv/app"]);
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["error"], refusal.message, "the prose stays, for older clients");
        assert_eq!(json["allowed_folders"], serde_json::json!(["/tmp", "/srv/app"]));

        let too_large = ReadFileRefusal {
            kind: ReadFileErrorKind::TooLarge,
            message: "too big".into(),
            allowed_folders: Vec::new(),
        };
        let (status, body) = refusal_body(&too_large);
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let json = serde_json::to_value(&body).unwrap();
        assert!(json.get("allowed_folders").is_none(), "no list where there is nothing to list");
    }

    #[tokio::test]
    async fn a_path_linked_by_a_session_elsewhere_names_that_session_and_machine() {
        let Some(f) = fixture("linked_file_owner").await else { return };
        let path = "/home/u/proj/out/report.md";
        let viewer = format!("{}-viewer", f.session);
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/home/u/other', 'active')",
        )
        .bind(&viewer)
        .bind(f.machine)
        .bind(f.owner.user_id)
        .execute(&f.pool)
        .await
        .unwrap();

        assert_eq!(
            find_link_owner(&f.pool, &f.owner, path, &viewer).await.unwrap(),
            None,
            "nothing is linked yet"
        );
        record_links(&f.pool, &f.session, &extract_links(&serde_json::json!(path))).await.unwrap();
        assert_eq!(
            find_link_owner(&f.pool, &f.owner, path, &viewer).await.unwrap(),
            Some(LinkedFileOwner { session_id: f.session.clone(), machine_id: f.machine }),
            "the owning session and its machine, for the viewer to re-ask"
        );
        assert_eq!(
            find_link_owner(&f.pool, &f.owner, path, &f.session).await.unwrap(),
            None,
            "the session that asked is never its own answer"
        );
        assert_eq!(
            find_link_owner(&f.pool, &f.stranger, path, &viewer).await.unwrap(),
            None,
            "a session the caller cannot read is not disclosed"
        );

        sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
            .bind(&f.session)
            .execute(&f.pool)
            .await
            .unwrap();
        assert_eq!(
            find_link_owner(&f.pool, &f.owner, path, &viewer).await.unwrap(),
            None,
            "an archived owner is as unreadable here as on its own route"
        );

        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&viewer)
            .execute(&f.pool)
            .await
            .unwrap();
        cleanup(&f).await;
    }

    #[tokio::test]
    async fn the_linked_file_proxy_refuses_what_the_caller_cannot_read() {
        let Some(f) = fixture("linked_file_proxy_gates").await else { return };
        let path = "/home/u/proj/out/report.md";
        record_links(&f.pool, &f.session, &extract_links(&serde_json::json!(path))).await.unwrap();
        let theirs = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(theirs)
            .bind(f.stranger.user_id)
            .bind("linked_file_proxy_gates-theirs")
            .bind("linked_file_proxy_gates-theirs-mkey")
            .execute(&f.pool)
            .await
            .unwrap();
        let viewer = format!("{}-viewer", f.session);
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/home/u/other', 'active')",
        )
        .bind(&viewer)
        .bind(theirs)
        .bind(f.stranger.user_id)
        .execute(&f.pool)
        .await
        .unwrap();

        let (owner, cwd) =
            authorize_linked_read(&f.pool, &f.owner, &f.session, path).await.unwrap();
        assert_eq!(owner, LinkedFileOwner { session_id: f.session.clone(), machine_id: f.machine });
        assert_eq!(cwd.as_deref(), Some("/home/u/proj"));

        let err = authorize_linked_read(&f.pool, &f.stranger, &f.session, path).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "another user's session: {err:?}");
        let err = authorize_linked_read(&f.pool, &f.stranger, &viewer, path).await.unwrap_err();
        assert_eq!(
            status_of(&err),
            StatusCode::NOT_FOUND,
            "a readable viewer does not reach an owner the caller cannot read: {err:?}"
        );
        record_links(&f.pool, &viewer, &extract_links(&serde_json::json!(path))).await.unwrap();
        let (owner, _) = authorize_linked_read(&f.pool, &f.stranger, &viewer, path).await.unwrap();
        assert_eq!(
            owner,
            LinkedFileOwner { session_id: viewer.clone(), machine_id: theirs },
            "linking the same path serves it from the caller's own machine, never the owner's"
        );

        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&viewer)
            .execute(&f.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM machines WHERE id = $1")
            .bind(theirs)
            .execute(&f.pool)
            .await
            .unwrap();
        cleanup(&f).await;
    }

    #[tokio::test]
    async fn an_ungranted_path_is_refused_and_a_granted_one_passes_every_gate() {
        let Some(f) = fixture("ungranted_path_is_refused").await else { return };
        let secret = "/home/u/.ssh/id_ed25519";
        let linked = "/home/u/proj/out/report.md";

        let err =
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, secret).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "ungranted path");
        let err =
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "under cwd but never linked");

        let payload = serde_json::json!({ "content": format!("wrote {linked} for you") });
        record_links(&f.pool, &f.session, &extract_links(&payload)).await.unwrap();

        assert_eq!(
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.unwrap(),
            Some("/home/u/proj".to_owned())
        );
        let err =
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, secret).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "grants do not widen to siblings");
        cleanup(&f).await;
    }

    #[tokio::test]
    async fn another_users_session_is_refused_even_with_a_grant() {
        let Some(f) = fixture("another_users_session_is_refused").await else { return };
        let linked = "/home/u/proj/out/report.md";
        let payload = serde_json::json!({ "content": linked });
        record_links(&f.pool, &f.session, &extract_links(&payload)).await.unwrap();

        assert!(authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.is_ok());
        let err =
            authorize_read(&f.pool, &f.stranger, f.machine, &f.session, linked).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN);

        let err = authorize_read(&f.pool, &f.owner, f.machine, "no-such-session", linked)
            .await
            .unwrap_err();
        assert_eq!(status_of(&err), StatusCode::NOT_FOUND, "unknown sessions never leak as 403");
        cleanup(&f).await;
    }

    #[tokio::test]
    async fn archived_ended_and_dead_sessions_are_refused() {
        let Some(f) = fixture("dead_sessions_are_refused").await else { return };
        let linked = "/home/u/proj/out/report.md";
        record_links(&f.pool, &f.session, &extract_links(&serde_json::json!(linked)))
            .await
            .unwrap();

        let set = |status: &'static str, heartbeat_age_secs: i64| {
            let pool = f.pool.clone();
            let sid = f.session.clone();
            async move {
                sqlx::query(
                    "UPDATE sessions SET status = $2, \
                     last_heartbeat = now() - make_interval(secs => $3) WHERE id = $1",
                )
                .bind(&sid)
                .bind(status)
                .bind(heartbeat_age_secs as f64)
                .execute(&pool)
                .await
                .unwrap();
            }
        };

        set("active", 60).await;
        assert!(
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.is_ok(),
            "a live session serves"
        );
        set("active", 15 * 60).await;
        assert!(
            authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.is_ok(),
            "stale (under an hour) still serves"
        );

        for (status, age) in [("active", 2 * 3600), ("archived", 60), ("ended", 60), ("failed", 60)]
        {
            set(status, age).await;
            let err =
                authorize_read(&f.pool, &f.owner, f.machine, &f.session, linked).await.unwrap_err();
            assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "{status} @ {age}s must refuse");
        }
        cleanup(&f).await;
    }

    #[tokio::test]
    async fn a_grant_does_not_cross_sessions_or_machines() {
        let Some(f) = fixture("grant_does_not_cross_sessions").await else { return };
        let linked = "/home/u/proj/out/report.md";
        record_links(&f.pool, &f.session, &extract_links(&serde_json::json!(linked)))
            .await
            .unwrap();

        let other_machine = Uuid::new_v4();
        let err =
            authorize_read(&f.pool, &f.owner, other_machine, &f.session, linked).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::BAD_REQUEST, "session must live on the machine");

        let other = format!("{}-b", f.session);
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/home/u/proj', 'active')",
        )
        .bind(&other)
        .bind(f.machine)
        .bind(f.owner.user_id)
        .execute(&f.pool)
        .await
        .unwrap();
        let err = authorize_read(&f.pool, &f.owner, f.machine, &other, linked).await.unwrap_err();
        assert_eq!(status_of(&err), StatusCode::FORBIDDEN, "grants are per-session");
        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&other)
            .execute(&f.pool)
            .await
            .unwrap();
        cleanup(&f).await;
    }

    #[test]
    fn refusal_kinds_map_to_statuses() {
        assert_eq!(read_error_status(ReadFileErrorKind::Denied), StatusCode::FORBIDDEN);
        assert_eq!(read_error_status(ReadFileErrorKind::TooLarge), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(read_error_status(ReadFileErrorKind::NotFound), StatusCode::NOT_FOUND);
        assert_eq!(read_error_status(ReadFileErrorKind::Io), StatusCode::INTERNAL_SERVER_ERROR);
    }

    const ENOENT: &str = "cannot resolve /nope: No such file or directory (os error 2)";

    #[test]
    fn only_a_missing_path_or_a_file_counts_as_missing() {
        assert!(is_missing_dir(ENOENT));
        assert!(is_missing_dir("cannot read /etc/hosts: Not a directory (os error 20)"));
        assert!(!is_missing_dir("/etc is outside the allowed roots"));
        assert!(!is_missing_dir("cannot read /root: Permission denied (os error 13)"));
        assert!(!is_missing_dir("cannot read /x: some error (os error 21)"));
    }
}
