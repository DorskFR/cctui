//! content-addressed blob store for oversized embedded attachments.
//!
//! `PUT /api/v1/daemon/blobs/{hash}` — the daemon uploads raw bytes it extracted
//! from a transcript payload, keyed by their sha256. Machine-key Bearer
//! self-auth (like the sibling `daemon/…` endpoints). Idempotent: a re-PUT of an
//! already-stored hash is a cheap 200. The body's sha256 must equal the path
//! hash (400 otherwise) so the store stays honestly content-addressed.
//!
//! `GET /api/v1/sessions/{id}/blobs/{hash}` — a consumer resolves a
//! `{type:"cctui-blob", blob_id}` reference. Session-read authz (enforced by the
//! `api_router` layer via `{id}`) plus a `session_blob_links` row, or a
//! `session_attachments` row for a file the user uploaded to that session: a
//! hash is only servable through a session that actually referenced it, so
//! knowing a hash is not by itself a capability across tenants.

use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::Response;
use cctui_proto::media::sniff_media_type;
use cctui_server_kernel::logged;
use sha2::{Digest, Sha256};

use crate::blob_store::{self, BlobStore};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::headers::content_disposition;

/// A single blob may be several MB (full-resolution screenshots); cap it well
/// above the per-image limit.
pub const MAX_BLOB_BYTES: usize = 32 * 1024 * 1024;

#[must_use]
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Unlinked blobs a user may hold: bytes uploaded that nothing references yet.
pub const MAX_UNLINKED_BLOB_BYTES_PER_USER: i64 = 1024 * 1024 * 1024;
pub const MAX_UNLINKED_BLOBS_PER_USER: i64 = 1000;

/// The machine key's user, resolved before the body is read.
pub struct MachineUser(pub uuid::Uuid);

impl<S: KernelContext> FromRequestParts<S> for MachineUser {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, StatusCode> {
        require_machine(state, &parts.headers).await.map(Self)
    }
}

async fn require_machine<S: KernelContext>(
    state: &S,
    headers: &header::HeaderMap,
) -> Result<uuid::Uuid, StatusCode> {
    let token = cctui_server_kernel::auth::bearer(headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let ctx = state.auth_config().validate(token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    if ctx.machine_id.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(ctx.user_id)
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "put_blob", hash = %hash),
)]
pub async fn put_blob<S: KernelContext>(
    State(state): State<S>,
    MachineUser(user_id): MachineUser,
    Path(hash): Path<String>,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    if !is_sha256_hex(&hash) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if body.len() > MAX_BLOB_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if hex::encode(Sha256::digest(&body)) != hash {
        return Err(StatusCode::BAD_REQUEST);
    }

    let media_type = sniff_media_type("", &body);

    match store_upload(state.pool(), &body, Some(media_type), user_id).await {
        Ok(Some(StoredBlob { created: true, .. })) => Ok(StatusCode::CREATED),
        Ok(Some(StoredBlob { created: false, .. })) => Ok(StatusCode::OK),
        Ok(None) => Err(StatusCode::TOO_MANY_REQUESTS),
        Err(e) => {
            tracing::error!("blob store: {e}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// A hash already stored costs nothing new. Every unreferenced blob the user
/// uploaded counts until it is collected.
const ADMITS_UPLOAD_SQL: &str = concat!(
    "SELECT $2 \
       OR (count(*) < $3 AND COALESCE(sum(b.byte_len), 0) + $4 <= $5) \
     FROM blob_uploaders u JOIN daemon_blobs b ON b.hash = u.hash \
     WHERE u.user_id = $1 AND ",
    crate::unreferenced_blob!(),
);

/// One user's uploads are admitted one after the other, on every replica.
pub(crate) const USER_LOCK_SQL: &str =
    "SELECT pg_advisory_xact_lock(hashtext('blob_quota'), hashtext($1::uuid::text))";

pub use cctui_server_kernel::blobs_types::StoredBlob;

/// [`store_blob`] that records `user_id` as an uploader, or `None` past the
/// user's unlinked-blob quota.
///
/// The uploader is recorded also when the hash was already stored: the upload
/// proves the user holds the bytes. One user's uploads are serialized across
/// replicas so the quota holds under concurrency.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn store_upload(
    pool: &sqlx::PgPool,
    bytes: &[u8],
    media_type: Option<&str>,
    user_id: uuid::Uuid,
) -> Result<Option<StoredBlob>, sqlx::Error> {
    store_upload_with(pool, blob_store::current()?, bytes, media_type, user_id).await
}

/// Runs in its own task: a dropped request must not stop between writing
/// the bytes and committing the row that owns them.
pub async fn store_upload_with(
    pool: &sqlx::PgPool,
    store: &'static BlobStore,
    bytes: &[u8],
    media_type: Option<&str>,
    user_id: uuid::Uuid,
) -> Result<Option<StoredBlob>, sqlx::Error> {
    use tracing::Instrument;
    let (pool, bytes, media_type) = (pool.clone(), bytes.to_vec(), media_type.map(str::to_owned));
    tokio::spawn(
        async move { admit_and_store(&pool, store, &bytes, media_type.as_deref(), user_id).await }
            .in_current_span(),
    )
    .await
    .map_err(|e| sqlx::Error::Protocol(format!("blob upload task: {e}")))?
}

async fn admit_and_store(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    bytes: &[u8],
    media_type: Option<&str>,
    user_id: uuid::Uuid,
) -> Result<Option<StoredBlob>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(USER_LOCK_SQL).bind(user_id).execute(&mut *tx).await?;
    // Held to commit, so the sweep cannot delete a row admitted as stored.
    let existing: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM daemon_blobs WHERE hash = $1 FOR KEY SHARE")
            .bind(hex::encode(Sha256::digest(bytes)))
            .fetch_optional(&mut *tx)
            .await?;
    let admitted: bool = sqlx::query_scalar(ADMITS_UPLOAD_SQL)
        .bind(user_id)
        .bind(existing.is_some())
        .bind(MAX_UNLINKED_BLOBS_PER_USER)
        .bind(i64::try_from(bytes.len()).unwrap_or(i64::MAX))
        .bind(MAX_UNLINKED_BLOB_BYTES_PER_USER)
        .fetch_one(&mut *tx)
        .await?;
    if !admitted {
        return Ok(None);
    }
    let stored = store_blob_with(&mut tx, store, bytes, media_type).await?;
    sqlx::query(
        "INSERT INTO blob_uploaders (hash, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(&stored.hash)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(stored))
}

/// Idempotent: an existing hash is left as is (`created: false`).
pub async fn store_blob(
    pool: &sqlx::PgPool,
    bytes: &[u8],
    media_type: Option<&str>,
) -> Result<StoredBlob, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    store_blob_in(&mut conn, bytes, media_type).await
}

/// [`store_blob`] on an explicit connection, so a caller can run it inside its
/// own transaction.
pub async fn store_blob_in(
    conn: &mut sqlx::PgConnection,
    bytes: &[u8],
    media_type: Option<&str>,
) -> Result<StoredBlob, sqlx::Error> {
    store_blob_with(conn, blob_store::current()?, bytes, media_type).await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn store_blob_with(
    conn: &mut sqlx::PgConnection,
    store: &BlobStore,
    bytes: &[u8],
    media_type: Option<&str>,
) -> Result<StoredBlob, sqlx::Error> {
    let hash = hex::encode(Sha256::digest(bytes));
    let byte_len = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    let external = store.is_external();
    let mut tx = sqlx::Connection::begin(conn).await?;
    if external {
        sqlx::query(crate::blob_orphans::OBJECT_LOCK_SHARED_SQL)
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
    }
    let created: bool = sqlx::query_scalar(STORE_SQL)
        .bind(&hash)
        .bind(media_type)
        .bind(byte_len)
        .bind(if external { &[][..] } else { bytes })
        .bind(external)
        .fetch_one(&mut *tx)
        .await?;
    if external {
        store.write_external(&hash, bytes).await?;
    }
    tx.commit().await?;
    Ok(StoredBlob { hash, created })
}

/// Inserts the row or, when it exists, locks it and restarts its sweep grace
/// period, so the external bytes are written under the same row lock that
/// [`blob_store::delete_unreferenced_with`] takes before removing them. Yields
/// whether the row is new.
pub(crate) const STORE_SQL: &str = "INSERT INTO daemon_blobs (hash, media_type, byte_len, bytes, file_stored) \
     VALUES ($1, $2, $3, $4, $5) \
     ON CONFLICT (hash) DO UPDATE SET created_at = now() \
     RETURNING xmax = 0";

pub type SessionBlob = (Option<String>, Vec<u8>);

/// Uploads authorize through `session_attachments` rather than a link row:
/// spawn uploads are recorded before the `sessions` row exists, so they cannot
/// satisfy `session_blob_links`' FK.
pub async fn fetch_session_blob(
    pool: &sqlx::PgPool,
    session_id: &str,
    hash: &str,
) -> Result<Option<SessionBlob>, sqlx::Error> {
    fetch_session_blob_with(pool, blob_store::current()?, session_id, hash).await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, hash = %hash))]
pub async fn fetch_session_blob_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    session_id: &str,
    hash: &str,
) -> Result<Option<SessionBlob>, sqlx::Error> {
    let Some((media_type, bytes, external, size)) = session_blob(pool, session_id, hash).await?
    else {
        return Ok(None);
    };
    Ok(Some((media_type, resolve(store, hash, bytes, external, size).await?)))
}

type BlobRow = (Option<String>, Vec<u8>, bool, i64);

#[tracing::instrument(target = "otel", skip_all)]
async fn session_blob(
    pool: &sqlx::PgPool,
    session_id: &str,
    hash: &str,
) -> sqlx::Result<Option<BlobRow>> {
    sqlx::query_as(
        "SELECT b.media_type, b.bytes, b.file_stored, b.byte_len FROM daemon_blobs b \
         WHERE b.hash = $1 AND ( \
           EXISTS (SELECT 1 FROM session_blob_links l \
                   WHERE l.hash = b.hash AND l.session_id = $2) \
           OR EXISTS (SELECT 1 FROM session_attachments a \
                      WHERE a.hash = b.hash AND a.session_id = $2))",
    )
    .bind(hash)
    .bind(session_id)
    .fetch_optional(pool)
    .await
}

async fn resolve(
    store: &BlobStore,
    hash: &str,
    bytes: Vec<u8>,
    external: bool,
    size: i64,
) -> sqlx::Result<Vec<u8>> {
    if external { store.read_external(hash, size).await } else { Ok(bytes) }
}

/// Internal readers use the same backend as the authenticated blob route.
pub async fn read_blob_in(
    conn: &mut sqlx::PgConnection,
    hash: &str,
) -> sqlx::Result<Option<Vec<u8>>> {
    read_blob_with(conn, blob_store::current()?, hash).await
}

#[tracing::instrument(target = "otel", skip_all, fields(hash = %hash))]
pub async fn read_blob_with(
    conn: &mut sqlx::PgConnection,
    store: &BlobStore,
    hash: &str,
) -> sqlx::Result<Option<Vec<u8>>> {
    let row: Option<(Vec<u8>, bool, i64)> =
        sqlx::query_as("SELECT bytes, file_stored, byte_len FROM daemon_blobs WHERE hash = $1")
            .bind(hash)
            .fetch_optional(conn)
            .await?;
    let Some((bytes, external, size)) = row else { return Ok(None) };
    Ok(Some(resolve(store, hash, bytes, external, size).await?))
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, hash = %hash))]
pub async fn get_blob<S: KernelContext>(
    State(state): State<S>,
    Path((session_id, hash)): Path<(String, String)>,
) -> Result<Response, StatusCode> {
    if !is_sha256_hex(&hash) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let failed = StatusCode::INTERNAL_SERVER_ERROR;
    let (_, bytes, external, size) = session_blob(state.pool(), &session_id, &hash)
        .await
        .map_err(logged!("blob get", failed))?
        .ok_or(StatusCode::NOT_FOUND)?;
    let store = blob_store::current().map_err(logged!("blob get", failed))?;
    if external && size > crate::files::READ_WHOLE {
        return crate::files::streamed(store, &hash, size)
            .await
            .map_err(logged!("blob get", failed));
    }
    let bytes =
        resolve(store, &hash, bytes, external, size).await.map_err(logged!("blob get", failed))?;
    Ok(blob_response(&hash, bytes))
}

/// The stored media type is never trusted.
///
/// The type is re-sniffed from the bytes (never active), non-inline types
/// download, and the sandbox CSP keeps anything that slips through from running
/// on this origin.
#[must_use]
pub fn blob_response(hash: &str, bytes: Vec<u8>) -> Response {
    let media_type = sniff_media_type("", &bytes);
    let disposition = content_disposition(media_type, hash);
    let mut resp = Response::new(axum::body::Body::from(bytes));
    blob_headers(resp.headers_mut(), media_type, &disposition);
    resp
}

pub(crate) fn blob_headers(h: &mut header::HeaderMap, media_type: &'static str, disposition: &str) {
    h.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(media_type));
    h.insert(header::CONTENT_DISPOSITION, disposition.parse().expect("ascii disposition"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, header::HeaderValue::from_static("nosniff"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_validation() {
        assert!(is_sha256_hex(&"a".repeat(64)));
        assert!(is_sha256_hex(&hex::encode(Sha256::digest(b"hi"))));
        assert!(!is_sha256_hex(&"A".repeat(64)), "uppercase rejected");
        assert!(!is_sha256_hex(&"a".repeat(63)), "wrong length rejected");
        assert!(!is_sha256_hex(&"g".repeat(64)), "non-hex rejected");
    }

    fn header(resp: &Response, name: header::HeaderName) -> &str {
        resp.headers().get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
    }

    fn assert_hardened(resp: &Response) {
        assert_eq!(header(resp, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert_eq!(header(resp, header::CONTENT_SECURITY_POLICY), "default-src 'none'; sandbox");
    }

    #[test]
    fn html_and_svg_blobs_are_never_active() {
        let hash = "a".repeat(64);
        for body in [
            &b"<html><script>alert(1)</script></html>"[..],
            &b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>"[..],
        ] {
            let resp = blob_response(&hash, body.to_vec());
            let ct = header(&resp, header::CONTENT_TYPE);
            assert!(!ct.contains("html") && !ct.contains("svg") && !ct.contains("xml"), "{ct}");
            assert_hardened(&resp);
        }
        let resp = blob_response(&hash, vec![0, 1, 2]);
        assert_eq!(header(&resp, header::CONTENT_TYPE), "application/octet-stream");
        assert!(header(&resp, header::CONTENT_DISPOSITION).starts_with("attachment;"));
        assert_hardened(&resp);
    }

    #[test]
    fn png_blob_renders_inline() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0].to_vec();
        let resp = blob_response(&"b".repeat(64), png);
        assert_eq!(header(&resp, header::CONTENT_TYPE), "image/png");
        assert!(header(&resp, header::CONTENT_DISPOSITION).starts_with("inline;"));
        assert_hardened(&resp);
    }

    #[tokio::test]
    async fn put_blob_emits_an_otel_span() {
        use cctui_server_kernel::test_support::spans::SpanCapture;
        use cctui_server_kernel::test_support::{TestHost, unreachable_pool};

        let capture = SpanCapture::default();
        let _guard = capture.install();
        let hash = "c".repeat(64);
        let state = TestHost::new(unreachable_pool());
        let user = MachineUser(uuid::Uuid::nil());
        let status = put_blob(State(state), user, Path(hash.clone()), Bytes::new()).await;
        assert_eq!(status, Err(StatusCode::BAD_REQUEST), "the body does not hash to the path");
        let span = capture.find("put_blob").expect("span emitted");
        assert_eq!(span.target, "otel");
        assert_eq!(span.field("code.function.name"), Some("put_blob"));
        assert_eq!(span.field("hash"), Some(hash.as_str()));
    }

    async fn test_pool(test_name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(test_name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    #[tokio::test]
    async fn a_blob_is_only_reachable_through_a_session_that_referenced_it() {
        let Some(pool) = test_pool("blob_is_only_reachable_through_its_session").await else {
            return;
        };
        let bytes = b"cct985-cross-tenant".to_vec();
        let hash = hex::encode(Sha256::digest(&bytes));
        store_blob(&pool, &bytes, Some("image/png")).await.unwrap();

        let fetch = |session: &'static str| {
            let pool = pool.clone();
            let hash = hash.clone();
            async move { fetch_session_blob(&pool, session, &hash).await.unwrap() }
        };
        assert!(fetch("session-a").await.is_none(), "no link yet → not servable");

        let uid = uuid::Uuid::new_v4();
        let machine = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'cct985-blob', 'h985b')")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', 'mk985b')",
        )
        .bind(machine)
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();
        for sid in ["session-a", "session-b"] {
            sqlx::query(
                "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, \
                 status) VALUES ($1, $2, $2, $3, '/w', 'active')",
            )
            .bind(sid)
            .bind(machine)
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO session_blob_links (session_id, hash) VALUES ('session-a', $1)")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();

        assert!(fetch("session-a").await.is_some(), "the referencing session serves it");
        assert!(fetch("session-b").await.is_none(), "another session cannot fetch it by hash");

        sqlx::query("DELETE FROM sessions WHERE id = ANY($1)")
            .bind(vec!["session-a".to_owned(), "session-b".to_owned()])
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM machines WHERE id = $1")
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn put_stores_idempotently_and_get_serves() {
        let Some(pool) = test_pool("put_stores_idempotently_and_get_serves").await else {
            return;
        };
        let bytes = b"cct739-blob-payload".to_vec();
        let hash = hex::encode(Sha256::digest(&bytes));
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();

        let insert = || {
            let pool = pool.clone();
            let hash = hash.clone();
            let bytes = bytes.clone();
            async move {
                sqlx::query(
                    "INSERT INTO daemon_blobs (hash, media_type, byte_len, bytes) \
                     VALUES ($1, $2, $3, $4) ON CONFLICT (hash) DO NOTHING",
                )
                .bind(&hash)
                .bind(Some("image/png"))
                .bind(i64::try_from(bytes.len()).unwrap())
                .bind(bytes.as_slice())
                .execute(&pool)
                .await
                .unwrap()
                .rows_affected()
            }
        };
        assert_eq!(insert().await, 1, "first insert stores");
        assert_eq!(insert().await, 0, "re-insert is idempotent");

        let (mt, got): (Option<String>, Vec<u8>) =
            sqlx::query_as("SELECT media_type, bytes FROM daemon_blobs WHERE hash = $1")
                .bind(&hash)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(mt.as_deref(), Some("image/png"));
        assert_eq!(got, bytes);

        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
    }

    struct Uploader {
        user: uuid::Uuid,
        token: String,
    }

    async fn uploader(pool: &sqlx::PgPool) -> Uploader {
        let (user, machine) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let token = format!(
            "{}blob-quota-{}",
            cctui_server_kernel::auth::TOKEN_PREFIX,
            uuid::Uuid::new_v4()
        );
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(format!("blob-quota-{user}"))
            .bind(format!("blob-quota-{user}-hash"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(user)
            .bind(cctui_server_kernel::auth::sha256_hex(&token))
            .execute(pool)
            .await
            .unwrap();
        Uploader { user, token }
    }

    fn upload_payload() -> Vec<u8> {
        format!("blob-quota-upload-{}", uuid::Uuid::new_v4()).into_bytes()
    }

    async fn upload(
        pool: &sqlx::PgPool,
        who: &Uploader,
    ) -> (Result<StatusCode, StatusCode>, String) {
        upload_bytes(pool.clone(), who.token.clone(), upload_payload()).await
    }

    async fn upload_bytes(
        pool: sqlx::PgPool,
        token: String,
        bytes: Vec<u8>,
    ) -> (Result<StatusCode, StatusCode>, String) {
        use cctui_server_kernel::test_support::TestHost;
        let hash = hex::encode(Sha256::digest(&bytes));
        let state = TestHost::new(pool);
        let (mut parts, ()) = axum::http::Request::builder()
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(())
            .unwrap()
            .into_parts();
        let status = match MachineUser::from_request_parts(&mut parts, &state).await {
            Ok(user) => put_blob(State(state), user, Path(hash.clone()), bytes.into()).await,
            Err(refused) => Err(refused),
        };
        (status, hash)
    }

    /// Metadata-only rows, so a quota far past any cap costs no bytes.
    async fn seed_unlinked(
        pool: &sqlx::PgPool,
        who: &Uploader,
        count: i32,
        each: i64,
    ) -> Vec<String> {
        let hashes: Vec<String> = sqlx::query_scalar(
            "INSERT INTO daemon_blobs (hash, byte_len, bytes, file_stored) \
             SELECT encode(sha256(convert_to($1 || g::text, 'UTF8')), 'hex'), $2, '', true \
             FROM generate_series(1, $3) g RETURNING hash",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(each)
        .bind(count)
        .fetch_all(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO blob_uploaders (hash, user_id) SELECT unnest($1::text[]), $2")
            .bind(&hashes)
            .bind(who.user)
            .execute(pool)
            .await
            .unwrap();
        hashes
    }

    async fn drop_uploader(pool: &sqlx::PgPool, who: &Uploader, mut hashes: Vec<String>) {
        let uploaded: Vec<String> =
            sqlx::query_scalar("SELECT hash FROM blob_uploaders WHERE user_id = $1")
                .bind(who.user)
                .fetch_all(pool)
                .await
                .unwrap();
        hashes.extend(uploaded);
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = ANY($1)")
            .bind(&hashes)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM machines WHERE user_id = $1")
            .bind(who.user)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(who.user).execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn an_upload_past_the_unlinked_byte_quota_is_refused() {
        let Some(pool) = test_pool("blob_upload_past_unlinked_byte_quota").await else { return };
        let who = uploader(&pool).await;
        let (under, _) = upload(&pool, &who).await;
        assert_eq!(under, Ok(StatusCode::CREATED), "an upload under the quota is stored");
        let seeded = seed_unlinked(&pool, &who, 1, 2 * 1024 * 1024 * 1024).await;

        let (over, hash) = upload(&pool, &who).await;
        let stored: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM daemon_blobs WHERE hash = $1)")
                .bind(&hash)
                .fetch_one(&pool)
                .await
                .unwrap();
        drop_uploader(&pool, &who, seeded).await;
        assert_eq!(over, Err(StatusCode::TOO_MANY_REQUESTS), "2 GiB unlinked is past the quota");
        assert!(!stored, "a refused upload stores nothing");
    }

    #[tokio::test]
    async fn an_upload_past_the_unlinked_count_quota_is_refused() {
        let Some(pool) = test_pool("blob_upload_past_unlinked_count_quota").await else { return };
        let who = uploader(&pool).await;
        let seeded = seed_unlinked(&pool, &who, 1000, 1).await;

        let (over, _) = upload(&pool, &who).await;
        drop_uploader(&pool, &who, seeded).await;
        assert_eq!(over, Err(StatusCode::TOO_MANY_REQUESTS), "1000 unlinked blobs is the cap");
    }

    const RACERS: usize = 4;

    /// Fires every payload at once while the user's row is held `FOR UPDATE`.
    /// Storing an upload records its uploader, whose foreign key waits on that
    /// row, so every racer is parked past its admission or behind whatever
    /// serializes admission. The row is released once all racers wait on a
    /// lock, or after a bound, so the outcome is checked either way.
    async fn race_uploads(
        pool: &sqlx::PgPool,
        who: &Uploader,
        payloads: Vec<Vec<u8>>,
    ) -> Vec<Result<StatusCode, StatusCode>> {
        use std::str::FromStr;
        let url = cctui_server_kernel::test_support::db_url("blob_quota_race").unwrap();
        let app = format!("blob-quota-race-{}", uuid::Uuid::new_v4().simple());
        let racers = sqlx::postgres::PgPoolOptions::new()
            .max_connections(u32::try_from(payloads.len()).unwrap() + 1)
            .connect_with(
                sqlx::postgres::PgConnectOptions::from_str(&url).unwrap().application_name(&app),
            )
            .await
            .expect("connect test db");
        let mut hold = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
            .bind(who.user)
            .execute(&mut *hold)
            .await
            .unwrap();
        let racing = payloads.len();
        let tasks: Vec<_> = payloads
            .into_iter()
            .map(|bytes| tokio::spawn(upload_bytes(racers.clone(), who.token.clone(), bytes)))
            .collect();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE application_name = $1 AND wait_event_type = 'Lock'",
            )
            .bind(&app)
            .fetch_one(pool)
            .await
            .unwrap();
            if usize::try_from(waiting).unwrap() >= racing || tokio::time::Instant::now() > deadline
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        hold.commit().await.unwrap();
        let mut statuses = Vec::with_capacity(racing);
        for task in tasks {
            statuses.push(task.await.unwrap().0);
        }
        racers.close().await;
        statuses
    }

    async fn unlinked_held(pool: &sqlx::PgPool, who: &Uploader) -> (i64, i64) {
        sqlx::query_as(
            "SELECT count(*), COALESCE(sum(b.byte_len), 0)::bigint \
             FROM blob_uploaders u JOIN daemon_blobs b ON b.hash = u.hash WHERE u.user_id = $1",
        )
        .bind(who.user)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn created(statuses: &[Result<StatusCode, StatusCode>]) -> usize {
        statuses.iter().filter(|s| **s == Ok(StatusCode::CREATED)).count()
    }

    #[tokio::test]
    async fn concurrent_uploads_at_the_edge_of_the_count_quota_store_only_one() {
        let Some(pool) = test_pool("blob_concurrent_uploads_count_quota").await else { return };
        let who = uploader(&pool).await;
        let cap = usize::try_from(MAX_UNLINKED_BLOBS_PER_USER).unwrap();
        let seeded = seed_unlinked(&pool, &who, i32::try_from(cap - 1).unwrap(), 1).await;

        let statuses =
            race_uploads(&pool, &who, (0..RACERS).map(|_| upload_payload()).collect()).await;
        let (held, _) = unlinked_held(&pool, &who).await;
        drop_uploader(&pool, &who, seeded).await;
        assert_eq!(created(&statuses), 1, "one slot left admits one upload: {statuses:?}");
        assert!(held <= MAX_UNLINKED_BLOBS_PER_USER, "{held} unlinked blobs held past the cap");
    }

    #[tokio::test]
    async fn concurrent_uploads_at_the_edge_of_the_byte_quota_store_only_one() {
        let Some(pool) = test_pool("blob_concurrent_uploads_byte_quota").await else { return };
        let who = uploader(&pool).await;
        let payloads: Vec<Vec<u8>> = (0..RACERS).map(|_| upload_payload()).collect();
        let each = i64::try_from(payloads[0].len()).unwrap();
        assert!(payloads.iter().all(|p| i64::try_from(p.len()).unwrap() == each));
        let seeded = seed_unlinked(&pool, &who, 1, MAX_UNLINKED_BLOB_BYTES_PER_USER - each).await;

        let statuses = race_uploads(&pool, &who, payloads).await;
        let (_, bytes) = unlinked_held(&pool, &who).await;
        drop_uploader(&pool, &who, seeded).await;
        assert_eq!(created(&statuses), 1, "room for one payload admits one: {statuses:?}");
        assert!(bytes <= MAX_UNLINKED_BLOB_BYTES_PER_USER, "{bytes} unlinked bytes past the cap");
    }

    #[tokio::test]
    async fn unlinked_blobs_past_the_grace_still_count_until_collected() {
        let name = "blob_quota_counts_uncollected_stale_blobs";
        crate::test_db::with_isolated_blobs(name, |pool| async move {
            let who = uploader(&pool).await;
            let cap = i32::try_from(MAX_UNLINKED_BLOBS_PER_USER).unwrap();
            let seeded = seed_unlinked(&pool, &who, cap, 1).await;
            sqlx::query(
                "UPDATE daemon_blobs SET created_at = now() - interval '2 days' \
                 WHERE hash = ANY($1)",
            )
            .bind(&seeded)
            .execute(&pool)
            .await
            .unwrap();

            let (over, _) = upload(&pool, &who).await;
            drop_uploader(&pool, &who, seeded).await;
            assert_eq!(
                over,
                Err(StatusCode::TOO_MANY_REQUESTS),
                "stale unlinked blobs the sweep has not collected still hold their quota"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn a_stored_blob_collected_while_its_upload_is_admitted_is_counted() {
        let name = "blob_quota_races_the_sweep";
        crate::test_db::with_isolated_blobs(name, |pool| async move {
            let bytes = format!("blob-quota-swept-{}", uuid::Uuid::new_v4()).into_bytes();
            let hash = store_blob(&pool, &bytes, None).await.unwrap().hash;
            let who = uploader(&pool).await;
            let seeded = seed_unlinked(&pool, &who, 1, MAX_UNLINKED_BLOB_BYTES_PER_USER).await;

            let mut sweep = pool.begin().await.unwrap();
            let sweeper: i32 =
                sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *sweep).await.unwrap();
            sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
                .bind(&hash)
                .execute(&mut *sweep)
                .await
                .unwrap();
            let upload = tokio::spawn({
                let (pool, user) = (pool.clone(), who.user);
                async move { store_upload(&pool, &bytes, None, user).await }
            });
            let blocked = wait_behind(&pool, sweeper).await;
            sweep.commit().await.unwrap();
            let stored = upload.await.unwrap();
            let row = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM daemon_blobs WHERE hash = $1)",
            )
            .bind(&hash)
            .fetch_one(&pool)
            .await
            .unwrap();
            drop_uploader(&pool, &who, seeded).await;

            assert!(blocked, "the upload waits on the collecting transaction");
            let stored = stored.map(|s| s.map(|s| s.created));
            assert!(
                matches!(stored, Ok(None)),
                "the collected hash is new again and past the quota: {stored:?}"
            );
            assert!(!row, "a refused upload stores nothing");
        })
        .await;
    }

    #[tokio::test]
    async fn an_upload_dropped_after_writing_its_bytes_still_commits_them() {
        let name = "blob_upload_dropped_mid_store";
        crate::test_db::with_isolated_blobs(name, |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store: &'static BlobStore =
                Box::leak(Box::new(BlobStore::File(dir.path().to_owned())));
            let bytes = format!("blob-dropped-upload-{}", uuid::Uuid::new_v4()).into_bytes();
            let hash = hex::encode(Sha256::digest(&bytes));
            let who = uploader(&pool).await;

            let gate = i64::from(uuid::Uuid::new_v4().as_fields().0);
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "CREATE FUNCTION hold_uploads() RETURNS trigger LANGUAGE plpgsql AS \
                 $$BEGIN PERFORM pg_advisory_xact_lock({gate}); RETURN NEW; END$$; \
                 CREATE TRIGGER hold_uploads BEFORE INSERT ON blob_uploaders \
                 FOR EACH ROW EXECUTE FUNCTION hold_uploads();"
            )))
            .execute(&pool)
            .await
            .unwrap();
            let mut hold = pool.begin().await.unwrap();
            let holder: i32 =
                sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(gate)
                .execute(&mut *hold)
                .await
                .unwrap();
            let request = tokio::spawn({
                let (pool, user) = (pool.clone(), who.user);
                async move { store_upload_with(&pool, store, &bytes, None, user).await }
            });
            let blocked = wait_behind(&pool, holder).await;
            let written = dir.path().join(&hash).exists();
            request.abort();
            let _ = request.await;
            hold.commit().await.unwrap();

            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut row = false;
            while !row && tokio::time::Instant::now() < deadline {
                row = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM blob_uploaders WHERE hash = $1 AND user_id = $2)",
                )
                .bind(&hash)
                .bind(who.user)
                .fetch_one(&pool)
                .await
                .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let file = dir.path().join(&hash).exists();
            drop_uploader(&pool, &who, vec![hash]).await;

            assert!(blocked && written, "the upload wrote its bytes and waits to commit");
            assert!(row, "a dropped request does not cancel the commit of bytes it wrote");
            assert!(file);
        })
        .await;
    }

    /// Whether a backend ends up waiting on `pid`'s locks within a bound.
    async fn wait_behind(pool: &sqlx::PgPool, pid: i32) -> bool {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(pid)
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    #[tokio::test]
    async fn every_upload_records_its_uploader_even_when_the_blob_exists() {
        let Some(pool) = test_pool("every_upload_records_its_uploader").await else { return };
        let bytes = format!("blob-uploader-{}", uuid::Uuid::new_v4()).into_bytes();
        let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for uid in [first, second] {
            sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
                .bind(uid)
                .bind(format!("uploader-{uid}"))
                .bind(format!("uploader-{uid}-hash"))
                .execute(&pool)
                .await
                .unwrap();
        }
        let created = store_upload(&pool, &bytes, Some("image/png"), first).await.unwrap().unwrap();
        assert!(created.created);
        let again = store_upload(&pool, &bytes, Some("image/png"), second).await.unwrap().unwrap();
        assert!(!again.created, "the second upload finds the blob stored");
        let mut uploaders: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT user_id FROM blob_uploaders WHERE hash = $1")
                .bind(&created.hash)
                .fetch_all(&pool)
                .await
                .unwrap();
        uploaders.sort_unstable();
        let mut expected = vec![first, second];
        expected.sort_unstable();
        assert_eq!(uploaders, expected);

        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(&created.hash)
            .execute(&pool)
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM blob_uploaders WHERE hash = $1")
            .bind(&created.hash)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "uploader rows go with the blob");
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(vec![first, second])
            .execute(&pool)
            .await
            .unwrap();
    }
}
