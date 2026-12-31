//! Files of any size: into the store and out of it without ever being held.
//!
//! A file comes in parts, in any order, each repeated on its own when it fails.
//! They are parked in the store under the id of the upload, and `file_uploads`
//! says who sends it. Its hash is known only when all of it is there: then the
//! parts become a blob like any other. An upload that rests for
//! [`blob_store::UPLOAD_LIFE`] is removed with its parts.
//!
//! `GET /api/v1/daemon/sessions/{id}/blobs/{hash}`: a machine fetches a file it
//! was told to put on its disk. Both have to fit: the session has that file,
//! and the session runs on that machine or is being launched there. A hash
//! alone opens nothing.

use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use cctui_proto::media::sniff_media_type;
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::headers::content_disposition;
use cctui_server_kernel::logged;
use futures_util::{Stream, StreamExt as _};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::blob_store::{self, BlobStore, Opened, Parked, Part};
use crate::routes::is_sha256_hex;

/// Blobs up to this size are read whole and checked against their hash.
pub const READ_WHOLE: i64 = 1024 * 1024;
/// Enough for [`sniff_media_type`] to know a file by its first bytes.
const HEAD: usize = 4096;

/// Size of every part but the last: the least S3 takes, so that what is lost
/// with a connection is little and progress is fine-grained.
pub const PART_BYTES: u64 = 5 * 1024 * 1024;

/// A file about to be sent.
#[derive(Debug, Clone)]
pub struct Announced {
    pub user_id: Uuid,
    pub name: String,
    pub size: u64,
    pub content_type: Option<String>,
    /// Bytes this user may have in the store that nothing uses yet.
    pub unused_cap: i64,
}

/// An upload as its sender finds it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub name: String,
    pub size: u64,
    /// Numbers of the parts that are here, from 1.
    pub received: Vec<u32>,
    /// Set once the file is whole.
    pub hash: Option<String>,
}

#[derive(Debug)]
pub enum UploadError {
    /// The part did not arrive as announced; it can be sent again.
    Broken(String),
    /// No such upload of this user, or it was removed.
    Gone,
    /// Not all parts are here.
    Incomplete,
    /// Too many files that nothing uses.
    Quota,
    /// Files in parts need a store outside of the database.
    NeedsStore,
    Store(String),
}

impl From<sqlx::Error> for UploadError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.to_string())
    }
}

fn store_failed(e: &anyhow::Error) -> UploadError {
    UploadError::Store(format!("{e:#}"))
}

fn external() -> Result<&'static BlobStore, UploadError> {
    let store = blob_store::current()?;
    if store.is_external() { Ok(store) } else { Err(UploadError::NeedsStore) }
}

const ROOM_SQL: &str = concat!(
    "WITH unused AS ( \
       SELECT b.byte_len AS size FROM blob_uploaders u JOIN daemon_blobs b ON b.hash = u.hash \
        WHERE u.user_id = $1 AND ",
    crate::unreferenced_blob!(),
    " UNION ALL SELECT size FROM file_uploads WHERE user_id = $1 AND hash IS NULL) \
     SELECT count(*) < $2 AND COALESCE(sum(size), 0) + $3 <= $4 FROM unused",
);

/// Opens an upload. What it will take counts from here on.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %file.user_id))]
pub async fn begin(pool: &sqlx::PgPool, file: &Announced) -> Result<Uuid, UploadError> {
    begin_with(pool, external()?, file).await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn begin_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    file: &Announced,
) -> Result<Uuid, UploadError> {
    let size = i64::try_from(file.size).unwrap_or(i64::MAX);
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query(crate::routes::USER_LOCK_SQL).bind(file.user_id).execute(&mut *tx).await?;
    let room: bool = sqlx::query_scalar(ROOM_SQL)
        .bind(file.user_id)
        .bind(crate::routes::MAX_UNLINKED_BLOBS_PER_USER)
        .bind(size)
        .bind(file.unused_cap)
        .fetch_one(&mut *tx)
        .await?;
    if !room {
        return Err(UploadError::Quota);
    }
    let name = store.parked_name(id);
    let store_id = store.begin(&name).await.map_err(|e| store_failed(&e))?;
    let written = sqlx::query(
        "INSERT INTO file_uploads (id, user_id, name, size, content_type, store_id) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(file.user_id)
    .bind(&file.name)
    .bind(size)
    .bind(&file.content_type)
    .bind(&store_id)
    .execute(&mut *tx)
    .await;
    let written = match written {
        Ok(_) => tx.commit().await,
        Err(e) => Err(e),
    };
    if let Err(e) = written {
        let _ = store.abandon(&Parked { name, store_id }).await;
        return Err(e.into());
    }
    Ok(id)
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    size: i64,
    content_type: Option<String>,
    store_id: String,
    hash: Option<String>,
}

impl Row {
    fn size(&self) -> u64 {
        u64::try_from(self.size).unwrap_or(0)
    }

    fn parts(&self) -> u64 {
        self.size().div_ceil(PART_BYTES)
    }

    /// Part `number` of this file, if it has one.
    fn part(&self, number: u32) -> Option<Part> {
        let offset = u64::from(number.checked_sub(1)?) * PART_BYTES;
        let size = self.size().checked_sub(offset)?.min(PART_BYTES);
        (size > 0).then_some(Part { number, offset, size })
    }

    fn parked(&self, store: &BlobStore, id: Uuid) -> Parked {
        Parked { name: store.parked_name(id), store_id: self.store_id.clone() }
    }
}

const ROW_SQL: &str = "SELECT name, size, content_type, store_id, hash FROM file_uploads \
     WHERE id = $1 AND user_id = $2";
/// Finishing, cancelling and sweeping exclude each other through the row.
const LOCKED_ROW_SQL: &str = "SELECT name, size, content_type, store_id, hash FROM file_uploads \
     WHERE id = $1 AND user_id = $2 FOR UPDATE";

#[tracing::instrument(target = "otel", skip_all)]
async fn row(pool: &sqlx::PgPool, user: Uuid, id: Uuid) -> Result<Row, UploadError> {
    let row = sqlx::query_as(ROW_SQL).bind(id).bind(user).fetch_optional(pool).await?;
    row.ok_or(UploadError::Gone)
}

/// What arrived so far, for a sender that comes back.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user))]
pub async fn progress(pool: &sqlx::PgPool, user: Uuid, id: Uuid) -> Result<Progress, UploadError> {
    let row = row(pool, user, id).await?;
    let received: Vec<i32> =
        sqlx::query_scalar("SELECT part FROM file_upload_parts WHERE upload_id = $1 ORDER BY part")
            .bind(id)
            .fetch_all(pool)
            .await?;
    Ok(Progress {
        size: row.size(),
        received: received.into_iter().filter_map(|n| u32::try_from(n).ok()).collect(),
        name: row.name,
        hash: row.hash,
    })
}

#[derive(Default)]
struct Tally {
    hash: Sha256,
    len: u64,
    broken: Option<String>,
}

type Counted = Arc<Mutex<Tally>>;

fn counted<S, B, E>(
    body: S,
    size: u64,
    tally: Counted,
) -> impl Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    body.map(move |chunk| {
        let chunk = chunk.map_err(|e| e.to_string());
        tally
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take(chunk.as_ref().map(AsRef::as_ref), size)
            .map_err(std::io::Error::other)
    })
}

impl Tally {
    /// The bytes to pass on, or why this part is broken.
    fn take(&mut self, chunk: Result<&[u8], &String>, size: u64) -> Result<Vec<u8>, String> {
        let taken = chunk.map_err(Clone::clone).and_then(|bytes| {
            self.len += bytes.len() as u64;
            if self.len > size {
                return Err("more bytes than announced".to_owned());
            }
            self.hash.update(bytes);
            Ok(bytes.to_vec())
        });
        self.broken = taken.as_ref().err().cloned();
        taken
    }
}

/// One part on its way in.
#[derive(Debug, Clone)]
pub struct Sent {
    pub user_id: Uuid,
    pub upload: Uuid,
    pub part: u32,
    pub size: u64,
    /// sha256 the sender computed, to be compared.
    pub sha256: Option<String>,
}

/// Passes a part on to the store while it arrives.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %sent.user_id))]
pub async fn take_part<S, B, E>(
    pool: &sqlx::PgPool,
    sent: &Sent,
    body: S,
) -> Result<(), UploadError>
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    take_part_with(pool, external()?, sent, body).await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn take_part_with<S, B, E>(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    sent: &Sent,
    body: S,
) -> Result<(), UploadError>
where
    S: Stream<Item = Result<B, E>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let row = row(pool, sent.user_id, sent.upload).await?;
    if row.hash.is_some() {
        return Ok(());
    }
    let part = row
        .part(sent.part)
        .ok_or_else(|| UploadError::Broken(format!("this file has {} parts", row.parts())))?;
    if sent.size != part.size {
        return Err(UploadError::Broken(format!(
            "part {} has {} bytes, not {}",
            part.number, part.size, sent.size
        )));
    }
    let number = i32::try_from(part.number).unwrap_or(i32::MAX);
    let parked = row.parked(store, sent.upload);
    let tally = Counted::default();
    let stored = store.take_part(&parked, part, counted(body, part.size, tally.clone())).await;
    let Tally { hash, len, broken } =
        std::mem::take(&mut *tally.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let hash = hex::encode(hash.finalize());
    let broken = broken.or_else(|| {
        if stored.is_err() {
            None
        } else if len < part.size {
            Some(format!("{len} of {} bytes", part.size))
        } else {
            let damaged = sent.sha256.as_ref().is_some_and(|said| *said != hash);
            damaged.then(|| "the part arrived damaged".to_owned())
        }
    });
    if let Some(why) = broken {
        // It may lie where the same part arrived whole before.
        sqlx::query("DELETE FROM file_upload_parts WHERE upload_id = $1 AND part = $2")
            .bind(sent.upload)
            .bind(number)
            .execute(pool)
            .await?;
        return Err(UploadError::Broken(why));
    }
    let tag = match stored {
        Ok(tag) => tag,
        Err(e) => {
            // Cancelled meanwhile, and the store said so first.
            self::row(pool, sent.user_id, sent.upload).await?;
            return Err(store_failed(&e));
        }
    };
    let kept = sqlx::query(
        "WITH upload AS (UPDATE file_uploads SET touched_at = now() WHERE id = $1 RETURNING id) \
         INSERT INTO file_upload_parts (upload_id, part, tag, sha256) \
         SELECT id, $2, $3, $4 FROM upload \
         ON CONFLICT (upload_id, part) DO UPDATE \
         SET tag = EXCLUDED.tag, sha256 = EXCLUDED.sha256",
    )
    .bind(sent.upload)
    .bind(number)
    .bind(&tag)
    .bind(&hash)
    .execute(pool)
    .await?;
    if kept.rows_affected() == 0 {
        // Cancelled while it was written: nobody else will remove it.
        let _ = store.abandon(&parked).await;
        return Err(UploadError::Gone);
    }
    Ok(())
}

/// Makes a blob of the parts and records its sender as one who holds the bytes.
/// Yields the hash; asked again, the same.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user))]
pub async fn finish(pool: &sqlx::PgPool, user: Uuid, id: Uuid) -> Result<String, UploadError> {
    finish_with(pool, external()?, user, id).await
}

/// Files a server finishes at a time. Each holds a connection of the pool while
/// it is read back from the store; the others wait without one.
static FINISHING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// In a task of its own: a sender that leaves now must not stop it between the
/// object and the row.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn finish_with(
    pool: &sqlx::PgPool,
    store: &'static BlobStore,
    user: Uuid,
    id: Uuid,
) -> Result<String, UploadError> {
    let pool = pool.clone();
    tokio::spawn(async move {
        let _turn = FINISHING.acquire().await;
        settle(&pool, store, user, id).await
    })
    .await
    .map_err(|e| UploadError::Store(format!("upload task: {e}")))?
}

#[tracing::instrument(target = "otel", skip_all)]
async fn settle(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    user: Uuid,
    id: Uuid,
) -> Result<String, UploadError> {
    let mut tx = pool.begin().await?;
    let row: Row = sqlx::query_as(LOCKED_ROW_SQL)
        .bind(id)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(UploadError::Gone)?;
    if let Some(hash) = &row.hash {
        return Ok(hash.clone());
    }
    let parts: Vec<(i32, String, String)> = sqlx::query_as(
        "SELECT part, tag, sha256 FROM file_upload_parts WHERE upload_id = $1 ORDER BY part",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    if parts.len() as u64 != row.parts() {
        return Err(UploadError::Incomplete);
    }
    let (tags, sums): (Vec<(u32, String)>, Vec<String>) =
        parts.into_iter().map(|(n, tag, sum)| ((u32::try_from(n).unwrap_or(0), tag), sum)).unzip();
    let parked = row.parked(store, id);
    store.assemble(&parked, &tags, row.size()).await.map_err(|e| store_failed(&e))?;
    let Content { hash, head, parts: seen } =
        digest(store, &parked.name, row.size()).await.map_err(|e| store_failed(&e))?;
    if seen != sums {
        // The parts are one object by now and cannot be sent again one by one.
        sqlx::query("DELETE FROM file_uploads WHERE id = $1").bind(id).execute(&mut *tx).await?;
        store.abandon(&parked).await.map_err(|e| store_failed(&e))?;
        tx.commit().await?;
        tracing::warn!(%id, "the store does not hold what arrived; the file has to come again");
        return Err(UploadError::Gone);
    }
    // Held to commit, so the sweep cannot delete a blob found here.
    let known: Option<bool> =
        sqlx::query_scalar("SELECT file_stored FROM daemon_blobs WHERE hash = $1 FOR KEY SHARE")
            .bind(&hash)
            .fetch_optional(&mut *tx)
            .await?;
    sqlx::query(crate::blob_orphans::OBJECT_LOCK_SHARED_SQL).bind(&hash).execute(&mut *tx).await?;
    let _: bool = sqlx::query_scalar(crate::routes::STORE_SQL)
        .bind(&hash)
        .bind(media_type(&row.name, row.content_type.as_deref(), &head))
        .bind(row.size)
        .bind(&[0_u8; 0][..])
        .bind(true)
        .fetch_one(&mut *tx)
        .await?;
    // A blob from before the store has its bytes in its row.
    if known != Some(false) {
        store.adopt(&parked.name, &hash, row.size()).await.map_err(|e| store_failed(&e))?;
    }
    sqlx::query(
        "INSERT INTO blob_uploaders (hash, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(&hash)
    .bind(user)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE file_uploads SET hash = $2, touched_at = now() WHERE id = $1")
        .bind(id)
        .bind(&hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM file_upload_parts WHERE upload_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if let Err(e) = store.drop_parked(&parked.name).await {
        tracing::warn!("parts of a finished upload stay until the sweep: {e:#}");
    }
    Ok(hash)
}

struct Content {
    hash: String,
    /// First bytes, for the media type.
    head: Vec<u8>,
    /// Hash of every part.
    parts: Vec<String>,
}

/// What was assembled, read back from the store.
#[tracing::instrument(target = "otel", skip_all)]
async fn digest(store: &BlobStore, name: &str, size: u64) -> anyhow::Result<Content> {
    let mut opened = store.open_named(name).await?;
    let (mut whole, mut head, mut len) = (Sha256::new(), Vec::new(), 0);
    let (mut part, mut parts) = (Sha256::new(), Vec::new());
    while let Some(chunk) = opened.chunk().await? {
        let missing = HEAD.saturating_sub(head.len()).min(chunk.len());
        head.extend_from_slice(&chunk[..missing]);
        whole.update(&chunk);
        let mut rest = chunk.as_slice();
        while !rest.is_empty() {
            let room = usize::try_from(PART_BYTES - len % PART_BYTES)?;
            let (now, later) = rest.split_at(room.min(rest.len()));
            part.update(now);
            len += now.len() as u64;
            if len % PART_BYTES == 0 || len == size {
                parts.push(hex::encode(std::mem::take(&mut part).finalize()));
            }
            rest = later;
        }
    }
    anyhow::ensure!(len == size, "{len} of {size} bytes are in the store");
    Ok(Content { hash: hex::encode(whole.finalize()), head, parts })
}

fn media_type(name: &str, said: Option<&str>, head: &[u8]) -> String {
    said.map(|ct| ct.split(';').next().unwrap_or(ct).trim())
        .filter(|ct| !ct.is_empty() && *ct != "application/octet-stream")
        .map_or_else(|| sniff_media_type(name, head).to_owned(), str::to_owned)
}

/// Removes an upload with all its bytes, finished or not. A file some message
/// uses already stays.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user))]
pub async fn cancel(pool: &sqlx::PgPool, user: Uuid, id: Uuid) -> Result<(), UploadError> {
    cancel_with(pool, external()?, user, id).await
}

const DISOWN_SQL: &str = concat!(
    "DELETE FROM blob_uploaders u USING daemon_blobs b \
     WHERE b.hash = u.hash AND u.hash = $1 AND u.user_id = $2 AND ",
    crate::unreferenced_blob!(),
);

#[tracing::instrument(target = "otel", skip_all)]
pub async fn cancel_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    user: Uuid,
    id: Uuid,
) -> Result<(), UploadError> {
    let mut tx = pool.begin().await?;
    let Some(row): Option<Row> =
        sqlx::query_as(LOCKED_ROW_SQL).bind(id).bind(user).fetch_optional(&mut *tx).await?
    else {
        return Ok(());
    };
    sqlx::query("DELETE FROM file_uploads WHERE id = $1").bind(id).execute(&mut *tx).await?;
    let Some(hash) = row.hash.clone() else {
        store.abandon(&row.parked(store, id)).await.map_err(|e| store_failed(&e))?;
        return Ok(tx.commit().await?);
    };
    sqlx::query(DISOWN_SQL).bind(&hash).bind(user).execute(&mut *tx).await?;
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM blob_uploaders WHERE hash = $1) \
             OR EXISTS (SELECT 1 FROM file_uploads WHERE hash = $1)",
    )
    .bind(&hash)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    if !held {
        blob_store::delete_unreferenced_with(pool, store, &hash).await;
    }
    Ok(())
}

/// Removes every upload that rested for `life`, and in a store of our own the
/// parts no row knows. Yields how many went.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    life: std::time::Duration,
    owned: bool,
) -> u64 {
    if !store.is_external() {
        return 0;
    }
    let mut removed = 0;
    match sweep_rows(pool, store, life).await {
        Ok(count) => removed += count,
        Err(e) => tracing::warn!("upload sweep: {e}"),
    }
    if owned {
        match sweep_strays(pool, store, life).await {
            Ok(count) => removed += count,
            Err(e) => tracing::warn!("stray upload sweep: {e:#}"),
        }
    }
    if removed > 0 {
        tracing::info!(removed, "abandoned uploads removed");
    }
    removed
}

const SWEEP_BATCH: i64 = 100;

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_rows(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    life: std::time::Duration,
) -> sqlx::Result<u64> {
    let resting: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM file_uploads WHERE touched_at < now() - make_interval(secs => $1) \
         ORDER BY touched_at LIMIT $2",
    )
    .bind(life.as_secs_f64())
    .bind(SWEEP_BATCH)
    .fetch_all(pool)
    .await?;
    let mut removed = 0;
    for id in resting {
        let mut tx = pool.begin().await?;
        let row: Option<Row> = sqlx::query_as(
            "DELETE FROM file_uploads WHERE id = (SELECT id FROM file_uploads WHERE id = $1 \
                AND touched_at < now() - make_interval(secs => $2) FOR UPDATE SKIP LOCKED) \
             RETURNING name, size, content_type, store_id, hash",
        )
        .bind(id)
        .bind(life.as_secs_f64())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { continue };
        if row.hash.is_none()
            && let Err(e) = store.abandon(&row.parked(store, id)).await
        {
            tracing::warn!(%id, "abandoned upload kept for the next sweep: {e:#}");
            continue;
        }
        tx.commit().await?;
        removed += 1;
    }
    Ok(removed)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_strays(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    life: std::time::Duration,
) -> anyhow::Result<u64> {
    let mut removed = 0;
    for (parked, began) in store.unfinished().await? {
        if !began.elapsed().is_ok_and(|age| age >= life) {
            continue;
        }
        let id =
            parked.name.strip_prefix(blob_store::PARKED).and_then(|id| id.parse::<Uuid>().ok());
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM file_uploads WHERE id = $1)")
                .bind(id)
                .fetch_one(pool)
                .await?;
        if !known {
            store.abandon(&parked).await?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// The blob as an answer, piece by piece.
#[tracing::instrument(target = "otel", skip_all)]
pub(crate) async fn streamed(store: &BlobStore, hash: &str, size: i64) -> anyhow::Result<Response> {
    let mut opened = store.open(hash).await?;
    let first = opened.chunk().await?.unwrap_or_default();
    let media_type = sniff_media_type("", &first);
    let rest = futures_util::stream::try_unfold(opened, |mut opened: Opened| async move {
        Ok::<_, std::io::Error>(opened.chunk().await?.map(|chunk| (chunk, opened)))
    });
    let body = futures_util::stream::once(async move { Ok(first) }).chain(rest);
    let mut answer = Response::new(axum::body::Body::from_stream(body));
    crate::routes::blob_headers(
        answer.headers_mut(),
        media_type,
        &content_disposition(media_type, hash),
    );
    answer.headers_mut().insert(header::CONTENT_LENGTH, size.into());
    Ok(answer)
}

const MACHINE_FILE_SQL: &str = "SELECT b.byte_len, b.file_stored FROM daemon_blobs b \
     WHERE b.hash = $1 \
       AND EXISTS (SELECT 1 FROM session_attachments a WHERE a.hash = b.hash AND a.session_id = $2) \
       AND (EXISTS (SELECT 1 FROM sessions s WHERE s.id = $2 AND s.machine_uuid = $3 \
                     AND s.status NOT IN ('draft', 'queued')) \
         OR EXISTS (SELECT 1 FROM machine_launches l \
                     WHERE l.session_id = $2 AND l.machine_id = $3))";

/// Size of a file of `session_id` and whether it is in the store, if `machine`
/// may have it.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn machine_file(
    pool: &sqlx::PgPool,
    machine: Uuid,
    session_id: &str,
    hash: &str,
) -> sqlx::Result<Option<(i64, bool)>> {
    sqlx::query_as(MACHINE_FILE_SQL)
        .bind(hash)
        .bind(session_id)
        .bind(machine)
        .fetch_optional(pool)
        .await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, hash = %hash))]
pub async fn get_machine_file<S: KernelContext>(
    State(state): State<S>,
    headers: axum::http::HeaderMap,
    Path((session_id, hash)): Path<(String, String)>,
) -> Result<Response, StatusCode> {
    let token = cctui_server_kernel::auth::bearer(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let ctx = state.auth_config().validate(token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let machine = ctx.machine_id.ok_or(StatusCode::FORBIDDEN)?;
    if !is_sha256_hex(&hash) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let failed = StatusCode::INTERNAL_SERVER_ERROR;
    let (size, external) = machine_file(state.pool(), machine, &session_id, &hash)
        .await
        .map_err(logged!("machine file", failed))?
        .ok_or(StatusCode::NOT_FOUND)?;
    if external {
        let store = blob_store::current().map_err(logged!("machine file", failed))?;
        return streamed(store, &hash, size).await.map_err(logged!("machine file", failed));
    }
    let mut conn = state.pool().acquire().await.map_err(logged!("machine file", failed))?;
    let bytes = crate::routes::read_blob_in(&mut conn, &hash)
        .await
        .map_err(logged!("machine file", failed))?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(crate::routes::blob_response(&hash, bytes))
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
