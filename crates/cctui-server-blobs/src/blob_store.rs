//! Where blob bytes live. `daemon_blobs.file_stored = true` rows keep only
//! metadata; their bytes are in the external store configured at boot.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use cctui_aws::AwsCredentials;
use cctui_aws::s3::S3Client;
use sha2::{Digest, Sha256};

use crate::routes::is_sha256_hex;

const DEFAULT_REGION: &str = "us-east-1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Config {
    Postgres,
    File(PathBuf),
    S3(S3Config),
}

#[derive(Clone, PartialEq, Eq)]
pub struct S3Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub prefix: String,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("access_key_id", &"<redacted>")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let var = |k: &str| get(k).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        match (var("CCTUI_BLOB_S3_BUCKET"), var("CCTUI_BLOB_PATH")) {
            (Some(_), Some(_)) => anyhow::bail!(
                "CCTUI_BLOB_S3_BUCKET and CCTUI_BLOB_PATH are both set: configure one blob store"
            ),
            (None, Some(path)) => Ok(Self::File(path.into())),
            (None, None) => Ok(Self::Postgres),
            (Some(bucket), None) => {
                let required = |k: &str| {
                    var(k).ok_or_else(|| {
                        anyhow::anyhow!("{k} is required when CCTUI_BLOB_S3_BUCKET is set")
                    })
                };
                Ok(Self::S3(S3Config {
                    endpoint: required("CCTUI_BLOB_S3_ENDPOINT")?,
                    bucket,
                    region: var("CCTUI_BLOB_S3_REGION")
                        .unwrap_or_else(|| DEFAULT_REGION.to_owned()),
                    access_key_id: required("CCTUI_BLOB_S3_ACCESS_KEY_ID")?,
                    secret_access_key: required("CCTUI_BLOB_S3_SECRET_ACCESS_KEY")?,
                    prefix: var("CCTUI_BLOB_S3_PREFIX").unwrap_or_default(),
                }))
            }
        }
    }
}

#[derive(Debug)]
pub enum BlobStore {
    Postgres,
    File(PathBuf),
    S3 { client: S3Client, prefix: String },
}

/// Where a directory keeps the hash that the parked file `name` is renamed to.
fn renamed(name: &str) -> String {
    format!("{name}.hash")
}

impl BlobStore {
    pub fn from_config(config: Config) -> anyhow::Result<Self> {
        Ok(match config {
            Config::Postgres => Self::Postgres,
            Config::File(root) => Self::File(root),
            Config::S3(s3) => Self::S3 {
                client: S3Client::new(
                    &s3.endpoint,
                    &s3.bucket,
                    &s3.region,
                    AwsCredentials::new(s3.access_key_id, s3.secret_access_key),
                )?,
                prefix: s3.prefix,
            },
        })
    }

    #[must_use]
    pub const fn is_external(&self) -> bool {
        !matches!(self, Self::Postgres)
    }

    fn describe(&self) -> String {
        match self {
            Self::Postgres => "postgres".to_owned(),
            Self::File(root) => format!("file {}", root.display()),
            Self::S3 { client, prefix } => {
                format!(
                    "s3 origin {} bucket {} prefix {prefix:?}",
                    client.origin(),
                    client.bucket()
                )
            }
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(hash = %hash))]
    pub async fn write_external(&self, hash: &str, bytes: &[u8]) -> sqlx::Result<()> {
        if !is_sha256_hex(hash) {
            return Err(protocol("invalid blob key"));
        }
        if hex::encode(Sha256::digest(bytes)) != hash {
            return Err(protocol("blob bytes do not match their hash"));
        }
        match self {
            Self::Postgres => Err(protocol("no external blob store is configured")),
            Self::File(root) => write_file(root, hash, bytes).await,
            Self::S3 { client, prefix } => {
                let key = format!("{prefix}{hash}");
                let present = client.head_object(&key).await.map_err(|e| s3_error(&e))?;
                if present == Some(bytes.len() as u64) {
                    return Ok(());
                }
                client.put_object(&key, bytes, hash).await.map_err(|e| s3_error(&e))
            }
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(hash = %hash))]
    pub async fn read_external(&self, hash: &str, byte_len: i64) -> sqlx::Result<Vec<u8>> {
        if !is_sha256_hex(hash) {
            return Err(protocol("invalid blob key"));
        }
        let bytes = match self {
            Self::Postgres => {
                return Err(protocol(
                    "an externally stored blob needs CCTUI_BLOB_PATH or CCTUI_BLOB_S3_BUCKET",
                ));
            }
            Self::File(root) => tokio::fs::read(root.join(hash)).await?,
            Self::S3 { client, prefix } => client
                .get_object(&format!("{prefix}{hash}"))
                .await
                .map_err(|e| s3_error(&e))?
                .ok_or_else(|| protocol("blob object is missing"))?,
        };
        if i64::try_from(bytes.len()).ok() != Some(byte_len)
            || hex::encode(Sha256::digest(&bytes)) != hash
        {
            return Err(protocol("blob file hash mismatch"));
        }
        Ok(bytes)
    }

    /// Opens an upload under `name`, a [`parked_name`]. Yields what the store
    /// calls it.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn begin(&self, name: &str) -> anyhow::Result<String> {
        match self {
            Self::Postgres => anyhow::bail!("no external blob store is configured"),
            Self::File(root) => {
                tokio::fs::create_dir_all(root).await?;
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(root.join(name))
                    .await?;
                Ok(String::new())
            }
            Self::S3 { client, prefix } => {
                client.create_multipart(&format!("{prefix}{name}")).await
            }
        }
    }

    /// Writes one part as it arrives. A part sent again replaces the first.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn take_part<S>(
        &self,
        to: &Parked,
        part: Part,
        body: S,
    ) -> anyhow::Result<String>
    where
        S: futures_util::Stream<Item = std::io::Result<Vec<u8>>> + Send + 'static,
    {
        match self {
            Self::Postgres => anyhow::bail!("no external blob store is configured"),
            Self::File(root) => {
                use futures_util::StreamExt as _;
                use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};
                let mut file =
                    tokio::fs::OpenOptions::new().write(true).open(root.join(&to.name)).await?;
                file.seek(std::io::SeekFrom::Start(part.offset)).await?;
                let mut body = std::pin::pin!(body);
                while let Some(chunk) = body.next().await {
                    file.write_all(&chunk?).await?;
                }
                file.sync_all().await?;
                Ok(String::new())
            }
            Self::S3 { client, prefix } => {
                let key = format!("{prefix}{}", to.name);
                client.upload_part(&key, &to.store_id, part.number, part.size, body).await
            }
        }
    }

    /// Makes one file of the parts and returns its name: the parked one, or its
    /// hash when an earlier try got as far as [`Self::adopt`]. May be asked again
    /// after a server stopped half way.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn assemble(
        &self,
        parked: &Parked,
        parts: &[(u32, String)],
        size: u64,
    ) -> anyhow::Result<String> {
        match self {
            Self::Postgres => anyhow::bail!("no external blob store is configured"),
            Self::File(root) => {
                let mut name = parked.name.clone();
                if !tokio::fs::try_exists(root.join(&name)).await? {
                    let hash = tokio::fs::read_to_string(root.join(renamed(&name))).await?;
                    anyhow::ensure!(is_sha256_hex(&hash), "invalid blob key");
                    name = hash;
                }
                let len = tokio::fs::metadata(root.join(&name)).await?.len();
                anyhow::ensure!(len == size, "{len} of {size} bytes are in the file");
                Ok(name)
            }
            Self::S3 { client, prefix } => {
                let key = format!("{prefix}{}", parked.name);
                if client.head_object(&key).await? != Some(size) {
                    client.complete_multipart(&key, &parked.store_id, parts).await?;
                }
                Ok(parked.name.clone())
            }
        }
    }

    /// Removes an upload in whatever state it is.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn abandon(&self, parked: &Parked) -> anyhow::Result<()> {
        if let Self::S3 { client, prefix } = self {
            client.abort_multipart(&format!("{prefix}{}", parked.name), &parked.store_id).await?;
        }
        self.drop_parked(&parked.name).await
    }

    /// Uploads in parts the bucket still holds, with the time they began.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn unfinished(&self) -> anyhow::Result<Vec<(Parked, std::time::SystemTime)>> {
        let Self::S3 { client, prefix } = self else { return Ok(Vec::new()) };
        let uploads = client.list_multipart(&format!("{prefix}{PARKED}")).await?;
        Ok(uploads
            .into_iter()
            .filter_map(|u| {
                let name = u.key.strip_prefix(prefix.as_str())?.to_owned();
                Some((Parked { name, store_id: u.id }, u.initiated))
            })
            .collect())
    }

    /// Gives parked bytes their hash as name. Runs under the lock of the row
    /// that owns them.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn adopt(&self, name: &str, hash: &str, size: u64) -> anyhow::Result<()> {
        anyhow::ensure!(is_sha256_hex(hash), "invalid blob key");
        if name == hash {
            return Ok(());
        }
        match self {
            Self::Postgres => anyhow::bail!("no external blob store is configured"),
            Self::File(root) => {
                // The transaction this is part of may still fail, and then the
                // parked name is gone.
                let note = tokio::fs::File::create(root.join(renamed(name))).await?;
                let mut note = tokio::io::BufWriter::new(note);
                tokio::io::AsyncWriteExt::write_all(&mut note, hash.as_bytes()).await?;
                tokio::io::AsyncWriteExt::flush(&mut note).await?;
                note.get_ref().sync_all().await?;
                tokio::fs::rename(root.join(name), root.join(hash)).await?;
                Ok(tokio::fs::File::open(root).await?.sync_all().await?)
            }
            Self::S3 { client, prefix } => {
                let key = format!("{prefix}{hash}");
                if client.head_object(&key).await? == Some(size) {
                    return Ok(());
                }
                client.copy_object(&format!("{prefix}{name}"), &key).await
            }
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn drop_parked(&self, name: &str) -> anyhow::Result<()> {
        match self {
            Self::Postgres => Ok(()),
            Self::File(root) => {
                for name in [name, &renamed(name)] {
                    if let Err(e) = tokio::fs::remove_file(root.join(name)).await
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(e.into());
                    }
                }
                Ok(())
            }
            Self::S3 { client, prefix } => client.delete_object(&format!("{prefix}{name}")).await,
        }
    }

    /// A blob to be read piece by piece. Nobody checks its hash on the way: the
    /// reader does, or trusts the store.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn open(&self, hash: &str) -> anyhow::Result<Opened> {
        anyhow::ensure!(is_sha256_hex(hash), "invalid blob key");
        self.open_named(hash).await
    }

    #[tracing::instrument(target = "otel", skip_all)]
    pub(crate) async fn open_named(&self, name: &str) -> anyhow::Result<Opened> {
        match self {
            Self::Postgres => anyhow::bail!("no external blob store is configured"),
            Self::File(root) => Ok(Opened::File(tokio::fs::File::open(root.join(name)).await?)),
            Self::S3 { client, prefix } => client
                .open_object(&format!("{prefix}{name}"))
                .await?
                .map(Opened::Object)
                .ok_or_else(|| anyhow::anyhow!("blob object is missing")),
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(hash = %hash))]
    /// An object that is already gone counts as deleted.
    pub async fn delete_external(&self, hash: &str) -> anyhow::Result<()> {
        if !is_sha256_hex(hash) {
            anyhow::bail!("invalid blob key");
        }
        match self {
            Self::Postgres => Ok(()),
            Self::File(root) => tokio::fs::remove_file(root.join(hash)).await.or_else(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(anyhow::Error::new(e))
                }
            }),
            Self::S3 { client, prefix } => client.delete_object(&format!("{prefix}{hash}")).await,
        }
    }
}

/// Names of bytes whose hash is not known yet, told apart from blobs so that
/// the sweep can remove what an interrupted upload left.
pub(crate) const PARKED: &str = "incoming-";

/// How long an upload may rest before the sweep removes it.
pub const UPLOAD_LIFE: std::time::Duration = std::time::Duration::from_hours(24);

/// Bytes on their way in: where they lie, and what the store calls the upload.
#[derive(Debug, Clone)]
pub(crate) struct Parked {
    pub name: String,
    pub store_id: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Part {
    /// Counted from 1, as S3 does.
    pub number: u32,
    pub offset: u64,
    pub size: u64,
}

impl BlobStore {
    pub(crate) fn parked_name(&self, id: uuid::Uuid) -> String {
        match self {
            // The sweep of a directory takes names with a dot for temporary files.
            Self::File(_) => format!(".{PARKED}{id}"),
            _ => format!("{PARKED}{id}"),
        }
    }
}

pub(crate) enum Opened {
    File(tokio::fs::File),
    Object(cctui_aws::s3::ObjectBody),
}

impl Opened {
    const PIECE: usize = 256 * 1024;

    pub(crate) async fn chunk(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        match self {
            Self::File(file) => {
                let mut piece = vec![0; Self::PIECE];
                let read = tokio::io::AsyncReadExt::read(file, &mut piece).await?;
                piece.truncate(read);
                Ok((read > 0).then_some(piece))
            }
            Self::Object(body) => body.chunk().await.map_err(std::io::Error::other),
        }
    }
}

static STORE: OnceLock<Result<BlobStore, String>> = OnceLock::new();

fn load() -> Result<BlobStore, String> {
    Config::from_env().and_then(BlobStore::from_config).map_err(|e| format!("{e:#}"))
}

pub fn init() -> anyhow::Result<()> {
    let store = STORE.get_or_init(load).as_ref().map_err(|e| anyhow::anyhow!("blob store: {e}"))?;
    tracing::info!(backend = %store.describe(), "blob store");
    Ok(())
}

pub fn current() -> sqlx::Result<&'static BlobStore> {
    STORE.get_or_init(load).as_ref().map_err(|e| protocol(&format!("blob store: {e}")))
}

/// Removes the blob's row and its external bytes once nothing references it.
pub async fn delete_unreferenced(pool: &sqlx::PgPool, hash: &str) {
    let store = match current() {
        Ok(store) => store,
        Err(e) => {
            tracing::warn!(hash, "blob delete skipped: {e}");
            return;
        }
    };
    delete_unreferenced_with(pool, store, hash).await;
}

pub async fn delete_unreferenced_with(pool: &sqlx::PgPool, store: &BlobStore, hash: &str) {
    if let Err(e) = collect_unreferenced(pool, store, hash).await {
        tracing::warn!(hash, "blob delete skipped: {e}");
    }
}

/// How long an uploaded blob may stay unreferenced before the sweep collects
/// it: the daemon links what it uploads within seconds.
pub const UNLINKED_BLOB_GRACE: std::time::Duration = std::time::Duration::from_hours(24);

pub const SWEEP_PERIOD: std::time::Duration = std::time::Duration::from_mins(10);
const SWEEP_BATCH: i64 = 100;
const SWEEP_RETRY_BATCH: i64 = 10;

/// One [`sweep`] pass keeps paging while pages come back full, up to either
/// bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SweepBudget {
    pub rows: u64,
    pub time: std::time::Duration,
}

pub const SWEEP_PASS_BUDGET: SweepBudget =
    SweepBudget { rows: 5_000, time: std::time::Duration::from_secs(30) };

type Timestamp = sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc>;
type SweepKey = (Timestamp, String);

/// Where the next sweep resumes, so blobs whose collection keeps failing
/// cannot hold back the ones after them.
#[derive(Default)]
pub struct SweepCursor(Mutex<CursorState>);

/// A lap runs from the oldest eligible blob to a short page. Mid-lap, each
/// sweep also retries a few blobs behind `after` from its own rotating
/// `retry_after`, so a backlog that keeps every page full cannot hold failed
/// blobs back until it clears. `high_water` is the newest key ever examined:
/// an eligible blob at or before it is one a sweep passed without collecting.
#[derive(Default, Clone)]
struct CursorState {
    after: Option<SweepKey>,
    retry_after: Option<SweepKey>,
    high_water: Option<SweepKey>,
}

impl SweepCursor {
    #[must_use]
    pub const fn new() -> Self {
        Self(Mutex::new(CursorState { after: None, retry_after: None, high_water: None }))
    }

    fn get(&self) -> CursorState {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn set(&self, state: CursorState) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SweepOutcome {
    pub collected: u64,
    pub failed: u64,
    /// Age of the oldest eligible blob that sweeps have passed without
    /// collecting, 0 when there is none; `None` before any blob was examined.
    pub oldest_age_secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SweepMetrics {
    pub failed_collections_total: u64,
    pub oldest_uncollected_age_secs: Option<u64>,
    /// Whether this server deletes from the external store, once it knows.
    pub store_owned: Option<bool>,
}

static CURSOR: SweepCursor = SweepCursor::new();
static ORPHAN_CURSOR: crate::blob_orphans::OrphanCursor = crate::blob_orphans::OrphanCursor::new();
static FAILED_COLLECTIONS: AtomicU64 = AtomicU64::new(0);
static OLDEST_UNCOLLECTED_AGE: AtomicU64 = AtomicU64::new(u64::MAX);

#[must_use]
pub fn sweep_metrics() -> SweepMetrics {
    let age = OLDEST_UNCOLLECTED_AGE.load(Ordering::Relaxed);
    SweepMetrics {
        failed_collections_total: FAILED_COLLECTIONS.load(Ordering::Relaxed),
        oldest_uncollected_age_secs: (age != u64::MAX).then_some(age),
        store_owned: crate::blob_owner::owned(),
    }
}

pub async fn sweep(pool: &sqlx::PgPool) {
    let store = match current() {
        Ok(store) => store,
        Err(e) => return tracing::warn!("blob sweep: {e}"),
    };
    sweep_store(pool, store).await;
}

async fn sweep_store(pool: &sqlx::PgPool, store: &BlobStore) {
    let owned = match crate::blob_owner::claim(pool, store).await {
        Ok(owned) => owned,
        Err(e) => {
            tracing::warn!("blob store claim: {e}");
            crate::blob_owner::note_owned(false);
            false
        }
    };
    match sqlx::query_scalar(RESTORED_SQL).fetch_one(pool).await {
        Ok(true) => {}
        Ok(false) => {
            if store.is_external() {
                crate::blob_owner::note_owned(false);
            }
            return tracing::warn!(
                "no blob is deleted: the database lacks primary keys, so a restore did not \
                 finish. Restore it again, see docs/image-blobs.md"
            );
        }
        Err(e) => return tracing::warn!("blob sweep: {e}"),
    }
    match sweep_pass_with(pool, store, UNLINKED_BLOB_GRACE, &CURSOR, SWEEP_PASS_BUDGET).await {
        Ok(outcome) => record(&outcome),
        Err(e) => tracing::warn!("blob sweep: {e}"),
    }
    crate::files::sweep(pool, store, UPLOAD_LIFE, owned).await;
    if !owned {
        return;
    }
    match crate::blob_orphans::reconcile_with(pool, store, UNLINKED_BLOB_GRACE, &ORPHAN_CURSOR)
        .await
    {
        Ok(removed) if removed.any() => tracing::info!(
            temp_files = removed.temp_files,
            objects = removed.objects,
            "orphaned blob files removed"
        ),
        Ok(_) => {}
        Err(e) => tracing::warn!("blob orphan pass: {e}"),
    }
}

fn record(outcome: &SweepOutcome) {
    FAILED_COLLECTIONS.fetch_add(outcome.failed, Ordering::Relaxed);
    if let Some(age) = outcome.oldest_age_secs {
        OLDEST_UNCOLLECTED_AGE.store(age, Ordering::Relaxed);
    }
    if outcome.collected > 0 {
        tracing::info!(collected = outcome.collected, "unreferenced blobs collected");
    }
    if outcome.failed > 0 {
        tracing::warn!(
            failed = outcome.failed,
            oldest_age_secs = outcome.oldest_age_secs,
            "unreferenced blobs kept after failed collections"
        );
    }
}

/// Steps while main pages come back full, within `budget`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "sweep_pass"))]
pub async fn sweep_pass_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: std::time::Duration,
    cursor: &SweepCursor,
    budget: SweepBudget,
) -> sqlx::Result<SweepOutcome> {
    let started = tokio::time::Instant::now();
    let mut outcome = SweepOutcome::default();
    let mut examined = 0;
    loop {
        let step = sweep_step(pool, store, grace.as_secs_f64(), cursor, &mut outcome).await?;
        examined += step.examined;
        if !step.full || examined >= budget.rows || started.elapsed() >= budget.time {
            break;
        }
    }
    outcome.oldest_age_secs = oldest_passed_age(pool, grace.as_secs_f64(), cursor).await?;
    Ok(outcome)
}

/// One step: a retry page behind the cursor, then one main page.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "sweep_unreferenced"))]
pub async fn sweep_unreferenced_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: std::time::Duration,
    cursor: &SweepCursor,
) -> sqlx::Result<SweepOutcome> {
    let mut outcome = SweepOutcome::default();
    sweep_step(pool, store, grace.as_secs_f64(), cursor, &mut outcome).await?;
    outcome.oldest_age_secs = oldest_passed_age(pool, grace.as_secs_f64(), cursor).await?;
    Ok(outcome)
}

struct Step {
    examined: u64,
    full: bool,
}

async fn sweep_step(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: f64,
    cursor: &SweepCursor,
    outcome: &mut SweepOutcome,
) -> sqlx::Result<Step> {
    let mut state = cursor.get();
    let mut examined = 0;
    if let Some(behind) = state.after.clone() {
        let retry = eligible_page(
            pool,
            grace,
            state.retry_after.as_ref(),
            Some(&behind),
            SWEEP_RETRY_BATCH,
        )
        .await?;
        state.retry_after = full_page_end(&retry, SWEEP_RETRY_BATCH);
        examined += collect_page(pool, store, grace, &retry, outcome).await;
    }
    let page = eligible_page(pool, grace, state.after.as_ref(), None, SWEEP_BATCH).await?;
    examined += collect_page(pool, store, grace, &page, outcome).await;
    if let Some(last) = page.last()
        && state.high_water.as_ref().is_none_or(|high| last > high)
    {
        state.high_water = Some(last.clone());
    }
    state.after = full_page_end(&page, SWEEP_BATCH);
    if state.after.is_none() {
        state.retry_after = None;
    }
    let full = state.after.is_some();
    cursor.set(state);
    Ok(Step { examined, full })
}

const PAGE_SQL: &str = concat!(
    "SELECT b.created_at, b.hash FROM daemon_blobs b \
     WHERE b.created_at < now() - make_interval(secs => $1) \
     AND ($3::timestamptz IS NULL OR (b.created_at, b.hash) > ($3, $4)) \
     AND ($5::timestamptz IS NULL OR (b.created_at, b.hash) < ($5, $6)) AND ",
    crate::unreferenced_blob!(),
    " ORDER BY b.created_at, b.hash LIMIT $2",
);

/// Unreferenced blobs past the grace, in `(created_at, hash)` order, strictly
/// between `after` and `before`.
async fn eligible_page(
    pool: &sqlx::PgPool,
    grace: f64,
    after: Option<&SweepKey>,
    before: Option<&SweepKey>,
    limit: i64,
) -> sqlx::Result<Vec<SweepKey>> {
    let (after_at, after_hash) = after.cloned().unzip();
    let (before_at, before_hash) = before.cloned().unzip();
    sqlx::query_as(PAGE_SQL)
        .bind(grace)
        .bind(limit)
        .bind(after_at)
        .bind(after_hash)
        .bind(before_at)
        .bind(before_hash)
        .fetch_all(pool)
        .await
}

async fn oldest_passed_age(
    pool: &sqlx::PgPool,
    grace: f64,
    cursor: &SweepCursor,
) -> sqlx::Result<Option<u64>> {
    let Some((high_at, high_hash)) = cursor.get().high_water else { return Ok(None) };
    let age: Option<i64> = sqlx::query_scalar(concat!(
        "SELECT EXTRACT(EPOCH FROM now() - b.created_at)::bigint FROM daemon_blobs b \
         WHERE b.created_at < now() - make_interval(secs => $1) \
         AND (b.created_at, b.hash) <= ($2, $3) AND ",
        crate::unreferenced_blob!(),
        " ORDER BY b.created_at, b.hash LIMIT 1",
    ))
    .bind(grace)
    .bind(high_at)
    .bind(high_hash)
    .fetch_optional(pool)
    .await?;
    Ok(Some(age.map_or(0, |secs| u64::try_from(secs).unwrap_or(0))))
}

fn full_page_end(page: &[SweepKey], limit: i64) -> Option<SweepKey> {
    if i64::try_from(page.len()).is_ok_and(|n| n >= limit) { page.last().cloned() } else { None }
}

async fn collect_page(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: f64,
    page: &[SweepKey],
    outcome: &mut SweepOutcome,
) -> u64 {
    for (_, hash) in page {
        let collection = match collect_outcome(pool, store, hash, Some(grace)).await {
            Ok(collection) => collection,
            Err(e) => {
                tracing::warn!(hash, "blob collection failed, kept for the next sweep: {e}");
                Collection::Failed
            }
        };
        match collection {
            Collection::Collected => outcome.collected += 1,
            Collection::Failed => outcome.failed += 1,
            Collection::Kept => {}
        }
    }
    u64::try_from(page.len()).unwrap_or(u64::MAX)
}

/// Whether no restore stopped half way. `pg_restore` adds a table's key after
/// its rows, so without all four keys a blob in use may look unreferenced.
const RESTORED_SQL: &str = "SELECT count(*) = 4 FROM pg_constraint WHERE contype = 'p' \
     AND conrelid IN (to_regclass('daemon_blobs'), to_regclass('plugins'), \
                      to_regclass('session_attachments'), to_regclass('session_blob_links'))";

/// Every table that points at a `daemon_blobs` row.
const REFERENCED_SQL: &str = "SELECT EXISTS (SELECT 1 FROM plugins WHERE archive_hash = $1) \
     OR EXISTS (SELECT 1 FROM session_attachments WHERE hash = $1) \
     OR EXISTS (SELECT 1 FROM session_blob_links WHERE hash = $1)";

/// The row lock comes first so the reference check runs on a snapshot taken
/// after any concurrent store or referencing write committed, and the
/// external bytes go while the row is still locked.
#[tracing::instrument(target = "otel", skip_all, fields(hash = %hash))]
async fn collect_unreferenced(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    hash: &str,
) -> sqlx::Result<bool> {
    collect(pool, store, hash, None).await
}

async fn collect(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    hash: &str,
    older_than: Option<f64>,
) -> sqlx::Result<bool> {
    Ok(collect_outcome(pool, store, hash, older_than).await? == Collection::Collected)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Collection {
    Collected,
    Kept,
    Failed,
}

/// With `older_than`, the age is checked on the locked row, so a re-upload
/// that restarted its grace period while the sweep waited keeps it. A failed
/// object delete rolls back and keeps the row for the next sweep. In a store of
/// another server only the row goes; a store not
/// taken yet loses the object to the orphan pass later.
async fn collect_outcome(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    hash: &str,
    older_than: Option<f64>,
) -> sqlx::Result<Collection> {
    let mut tx = pool.begin().await?;
    let row: Option<bool> = sqlx::query_scalar(
        "SELECT file_stored FROM daemon_blobs WHERE hash = $1 \
         AND ($2::float8 IS NULL OR created_at < now() - make_interval(secs => $2)) FOR UPDATE",
    )
    .bind(hash)
    .bind(older_than)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(file_stored) = row else { return Ok(Collection::Kept) };
    let referenced: bool =
        sqlx::query_scalar(REFERENCED_SQL).bind(hash).fetch_one(&mut *tx).await?;
    if referenced || !sqlx::query_scalar::<_, bool>(RESTORED_SQL).fetch_one(&mut *tx).await? {
        return Ok(Collection::Kept);
    }
    sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1").bind(hash).execute(&mut *tx).await?;
    if file_stored
        && !crate::blob_owner::foreign(&mut tx, store).await?
        && let Err(e) = store.delete_external(hash).await
    {
        tracing::warn!(hash, "external blob delete failed, kept for the next sweep: {e:#}");
        return Ok(Collection::Failed);
    }
    tx.commit().await?;
    Ok(Collection::Collected)
}

fn protocol(msg: &str) -> sqlx::Error {
    sqlx::Error::Protocol(msg.to_owned())
}

fn s3_error(e: &anyhow::Error) -> sqlx::Error {
    sqlx::Error::Protocol(format!("{e:#}"))
}

async fn write_file(root: &Path, hash: &str, bytes: &[u8]) -> sqlx::Result<()> {
    tokio::fs::create_dir_all(root).await?;
    let path = root.join(hash);
    if let Ok(existing) = tokio::fs::read(&path).await {
        if existing == bytes {
            return Ok(());
        }
        return Err(protocol("blob file hash mismatch"));
    }
    // A unique temporary inode and atomic publication keep concurrent uploads
    // and interrupted writes from exposing partial content.
    let tmp = root.join(format!(".{}.{}", hash, uuid::Uuid::new_v4()));
    let mut guard = TempFile(Some(tmp.clone()));
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, bytes).await?;
    file.sync_all().await?;
    tokio::fs::rename(&tmp, &path).await?;
    guard.0 = None;
    // Persist the directory entry before a database commit references it.
    let dir = tokio::fs::File::open(root).await?;
    Ok(dir.sync_all().await?)
}

/// Removes the temporary file also when the writing future is dropped.
struct TempFile(Option<PathBuf>);

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
        let vars: HashMap<String, String> =
            vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        Config::from_lookup(|k| vars.get(k).cloned())
    }

    const S3_VARS: [(&str, &str); 4] = [
        ("CCTUI_BLOB_S3_BUCKET", "cctui-1"),
        ("CCTUI_BLOB_S3_ENDPOINT", "http://versitygw.storage.svc:7070"),
        ("CCTUI_BLOB_S3_ACCESS_KEY_ID", "AKID"),
        ("CCTUI_BLOB_S3_SECRET_ACCESS_KEY", "s3-secret"),
    ];

    #[test]
    fn blob_store_config_selects_s3() {
        let Config::S3(s3) = lookup(&S3_VARS).unwrap() else { panic!("expected s3") };
        assert_eq!(
            s3,
            S3Config {
                endpoint: "http://versitygw.storage.svc:7070".to_owned(),
                bucket: "cctui-1".to_owned(),
                region: "us-east-1".to_owned(),
                access_key_id: "AKID".to_owned(),
                secret_access_key: "s3-secret".to_owned(),
                prefix: String::new(),
            }
        );
        assert!(!format!("{s3:?}").contains("s3-secret"));
        assert!(!format!("{s3:?}").contains("AKID"));
        let mut vars = S3_VARS.to_vec();
        vars.extend([("CCTUI_BLOB_S3_REGION", "eu-west-3"), ("CCTUI_BLOB_S3_PREFIX", "blobs/")]);
        let Config::S3(s3) = lookup(&vars).unwrap() else { panic!("expected s3") };
        assert_eq!((s3.region.as_str(), s3.prefix.as_str()), ("eu-west-3", "blobs/"));
    }

    #[test]
    fn blob_store_debug_redacts_the_key_id() {
        cctui_server_kernel::client::install_crypto_provider();
        let store = BlobStore::from_config(lookup(&S3_VARS).unwrap()).unwrap();
        let described = store.describe();
        assert_eq!(
            described,
            "s3 origin http://versitygw.storage.svc:7070 bucket cctui-1 prefix \"\""
        );
        for shown in [described, format!("{store:?}")] {
            assert!(!shown.contains("AKID"), "{shown}");
            assert!(!shown.contains("s3-secret"), "{shown}");
        }
    }

    #[test]
    fn blob_store_config_selects_the_file_backend() {
        assert_eq!(
            lookup(&[("CCTUI_BLOB_PATH", "/data/blobs")]).unwrap(),
            Config::File("/data/blobs".into())
        );
    }

    #[test]
    fn blob_store_config_refuses_both_backends() {
        let mut vars = S3_VARS.to_vec();
        vars.push(("CCTUI_BLOB_PATH", "/data/blobs"));
        let err = lookup(&vars).unwrap_err().to_string();
        assert!(err.contains("CCTUI_BLOB_S3_BUCKET") && err.contains("CCTUI_BLOB_PATH"), "{err}");
    }

    #[test]
    fn blob_store_config_requires_every_s3_field() {
        for missing in [
            "CCTUI_BLOB_S3_ENDPOINT",
            "CCTUI_BLOB_S3_ACCESS_KEY_ID",
            "CCTUI_BLOB_S3_SECRET_ACCESS_KEY",
        ] {
            let vars: Vec<_> = S3_VARS.iter().copied().filter(|(k, _)| *k != missing).collect();
            let err = lookup(&vars).unwrap_err().to_string();
            assert!(err.contains(missing), "{err}");
            assert!(!err.contains("s3-secret"), "{err}");
        }
    }

    #[test]
    fn blob_store_config_defaults_to_postgres() {
        assert_eq!(lookup(&[]).unwrap(), Config::Postgres);
        assert_eq!(
            lookup(&[("CCTUI_BLOB_PATH", " "), ("CCTUI_BLOB_S3_BUCKET", "")]).unwrap(),
            Config::Postgres
        );
        assert_eq!(
            lookup(&[("CCTUI_BLOB_S3_ENDPOINT", "http://unused:7070")]).unwrap(),
            Config::Postgres
        );
    }

    #[tokio::test]
    async fn file_backend_publishes_verified_bytes_and_refuses_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let store = BlobStore::File(dir.path().to_owned());
        let bytes = b"durable attachment";
        let hash = hex::encode(Sha256::digest(bytes));
        let len = i64::try_from(bytes.len()).unwrap();
        store.write_external(&hash, bytes).await.unwrap();
        store.write_external(&hash, bytes).await.unwrap();
        assert_eq!(store.read_external(&hash, len).await.unwrap(), bytes);
        assert!(store.read_external("../private", 1).await.is_err());
        assert!(store.read_external(&hash, 1).await.is_err());
        assert!(store.write_external(&hash, b"other bytes").await.is_err(), "hash checked");
        tokio::fs::write(dir.path().join(&hash), b"damaged").await.unwrap();
        assert!(store.read_external(&hash, len).await.is_err());
        assert!(store.write_external(&hash, bytes).await.is_err());
        store.delete_external(&hash).await.unwrap();
        store.delete_external(&hash).await.unwrap();
        assert!(!dir.path().join(&hash).exists());
    }

    #[tokio::test]
    async fn concurrent_file_uploads_are_complete() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("blobs");
        let bytes = vec![7; 128 * 1024];
        let hash = hex::encode(Sha256::digest(&bytes));
        let (a, b) =
            tokio::join!(write_file(&root, &hash, &bytes), write_file(&root, &hash, &bytes));
        a.unwrap();
        b.unwrap();
        let store = BlobStore::File(root.clone());
        let len = i64::try_from(bytes.len()).unwrap();
        assert_eq!(store.read_external(&hash, len).await.unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_file_write_dropped_mid_way_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = vec![7; 32 * 1024 * 1024];
        let hash = hex::encode(Sha256::digest(&bytes));
        let temporary = |root: &Path| {
            std::fs::read_dir(root)
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().starts_with('.'))
        };
        let started = async {
            while !temporary(dir.path()) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            result = write_file(dir.path(), &hash, &bytes) => panic!("finished first: {result:?}"),
            () = started => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!temporary(dir.path()), "the dropped write removed its temporary file");
    }

    #[tokio::test]
    async fn postgres_backend_refuses_external_io() {
        let hash = hex::encode(Sha256::digest(b"x"));
        assert!(BlobStore::Postgres.write_external(&hash, b"x").await.is_err());
        assert!(BlobStore::Postgres.read_external(&hash, 1).await.is_err());
    }

    async fn gc_pool(name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(3)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    /// Stores a blob in a store of this database's own.
    async fn store(pool: &sqlx::PgPool, store: &BlobStore, tag: &str) -> String {
        let mut conn = pool.acquire().await.unwrap();
        let foreign = crate::blob_owner::foreign(&mut conn, store).await.unwrap();
        drop(conn);
        if foreign {
            crate::blob_owner::own(pool, store).await;
        }
        let bytes = format!("{tag} {}", uuid::Uuid::new_v4()).into_bytes();
        let mut conn = pool.acquire().await.unwrap();
        crate::routes::store_blob_with(&mut conn, store, &bytes, None).await.unwrap().hash
    }

    async fn row_exists(pool: &sqlx::PgPool, hash: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM daemon_blobs WHERE hash = $1)")
            .bind(hash)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn drop_session(pool: &sqlx::PgPool, uid: uuid::Uuid, hash: &str) {
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(uid).execute(pool).await.unwrap();
        }
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(hash)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_unreferenced_blob_is_collected_with_its_bytes() {
        let Some(pool) = gc_pool("blob_gc_unreferenced").await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let hash = store(&pool, &store_, "unreferenced").await;
        assert!(dir.path().join(&hash).exists());

        assert!(collect_unreferenced(&pool, &store_, &hash).await.unwrap());
        assert!(!row_exists(&pool, &hash).await);
        assert!(!dir.path().join(&hash).exists());
        assert!(!collect_unreferenced(&pool, &store_, &hash).await.unwrap(), "already gone");
    }

    #[tokio::test]
    async fn a_blob_linked_to_a_session_is_not_collected() {
        let name = "blob_gc_session_link";
        let Some(pool) = gc_pool(name).await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let (uid, sid) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
        let hash = store(&pool, &store_, "linked").await;
        sqlx::query("INSERT INTO session_blob_links (session_id, hash) VALUES ($1, $2)")
            .bind(&sid)
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();

        delete_unreferenced_with(&pool, &store_, &hash).await;
        assert!(row_exists(&pool, &hash).await);
        assert!(dir.path().join(&hash).exists(), "a linked blob keeps its bytes");
        drop_session(&pool, uid, &hash).await;
    }

    #[tokio::test]
    async fn the_sweep_collects_a_stale_unlinked_blob_and_keeps_linked_and_fresh_ones() {
        let name = "blob_sweep_grace";
        crate::test_db::with_isolated_blobs(name, |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let (uid, sid) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
            let stale = store(&pool, &store_, "stale unlinked").await;
            let linked = store(&pool, &store_, "stale linked").await;
            let fresh = store(&pool, &store_, "fresh unlinked").await;
            sqlx::query("INSERT INTO session_blob_links (session_id, hash) VALUES ($1, $2)")
                .bind(&sid)
                .bind(&linked)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
            "UPDATE daemon_blobs SET created_at = now() - interval '2 days' WHERE hash = ANY($1)",
        )
        .bind(vec![stale.clone(), linked.clone()])
        .execute(&pool)
        .await
        .unwrap();

            let swept = sweep_unreferenced_with(
                &pool,
                &store_,
                std::time::Duration::from_hours(1),
                &SweepCursor::new(),
            )
            .await;
            assert!(
                swept.unwrap().collected >= 1,
                "the stale unlinked blob is counted as collected"
            );
            assert!(!row_exists(&pool, &stale).await, "a stale unlinked blob is collected");
            assert!(!dir.path().join(&stale).exists(), "its external bytes go with it");
            assert!(row_exists(&pool, &linked).await, "a linked blob is kept past the grace");
            assert!(dir.path().join(&linked).exists());
            assert!(row_exists(&pool, &fresh).await, "an unlinked blob inside the grace is kept");
            assert!(dir.path().join(&fresh).exists());

            drop_session(&pool, uid, &linked).await;
            for hash in [&stale, &fresh] {
                sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
                    .bind(hash)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        })
        .await;
    }

    #[tokio::test]
    async fn uploading_an_old_unlinked_blob_again_restarts_its_grace_period() {
        crate::test_db::with_isolated_blobs("blob_sweep_reupload", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let hash = store(&pool, &store_, "uploaded again").await;
            sqlx::query(
                "UPDATE daemon_blobs SET created_at = now() - interval '2 days' WHERE hash = $1",
            )
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
            let bytes = tokio::fs::read(dir.path().join(&hash)).await.unwrap();
            let mut conn = pool.acquire().await.unwrap();
            let again =
                crate::routes::store_blob_with(&mut conn, &store_, &bytes, None).await.unwrap();
            drop(conn);
            assert!(!again.created, "the second store finds the row");

            sweep_unreferenced_with(
                &pool,
                &store_,
                std::time::Duration::from_hours(1),
                &SweepCursor::new(),
            )
            .await
            .unwrap();
            let kept = row_exists(&pool, &hash).await;
            sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
                .bind(&hash)
                .execute(&pool)
                .await
                .unwrap();
            assert!(kept, "the re-upload restarted the grace period");
            assert!(dir.path().join(&hash).exists());
        })
        .await;
    }

    #[tokio::test]
    async fn a_stale_candidate_uploaded_again_while_the_sweep_waits_is_kept() {
        let Some(pool) = gc_pool("blob_sweep_races_reupload").await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let hash = store(&pool, &store_, "raced").await;
        sqlx::query(
            "UPDATE daemon_blobs SET created_at = now() - interval '2 days' WHERE hash = $1",
        )
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
        let bytes = tokio::fs::read(dir.path().join(&hash)).await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        crate::routes::store_blob_with(&mut tx, &store_, &bytes, None).await.unwrap();
        let gc = tokio::spawn({
            let (pool, root, hash) = (pool.clone(), dir.path().to_owned(), hash.clone());
            async move { collect(&pool, &BlobStore::File(root), &hash, Some(3600.0)).await.unwrap() }
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!gc.is_finished(), "the collection waits for the storing transaction");
        tx.commit().await.unwrap();

        let collected = gc.await.unwrap();
        let kept = row_exists(&pool, &hash).await;
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!collected && kept, "the age is checked on the row the re-upload committed");
        assert!(dir.path().join(&hash).exists());
    }

    /// Older than `COLLECT_GRACE` but younger than the hour other tests sweep
    /// with, so only the test that aged the row collects it.
    const AGED: &str = "now() - interval '30 minutes'";
    const COLLECT_GRACE: Option<f64> = Some(600.0);

    async fn age(pool: &sqlx::PgPool, hash: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE daemon_blobs SET created_at = {AGED} WHERE hash = $1"
        )))
        .bind(hash)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn forget(pool: &sqlx::PgPool, hash: &str) {
        sqlx::query("DELETE FROM daemon_blobs WHERE hash = $1")
            .bind(hash)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_failed_external_delete_keeps_the_row_until_the_store_recovers() {
        let Some(pool) = gc_pool("blob_gc_failed_external_delete").await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let hash = store(&pool, &store_, "undeletable").await;
        let object = dir.path().join(&hash);
        let bytes = tokio::fs::read(&object).await.unwrap();
        age(&pool, &hash).await;
        // A non-empty directory cannot be unlinked, also by root.
        tokio::fs::remove_file(&object).await.unwrap();
        tokio::fs::create_dir(&object).await.unwrap();
        tokio::fs::write(object.join("pinned"), b"").await.unwrap();

        let failed = collect(&pool, &store_, &hash, COLLECT_GRACE).await;
        let kept = row_exists(&pool, &hash).await;
        tokio::fs::remove_dir_all(&object).await.unwrap();
        tokio::fs::write(&object, &bytes).await.unwrap();
        let recovered = collect(&pool, &store_, &hash, COLLECT_GRACE).await;
        let row_gone = !row_exists(&pool, &hash).await;
        forget(&pool, &hash).await;

        assert!(!matches!(failed, Ok(true)), "a failed delete is not collected: {failed:?}");
        assert!(kept, "the row stays for the next sweep to retry");
        assert!(matches!(recovered, Ok(true)), "the next sweep collects it: {recovered:?}");
        assert!(row_gone && !object.exists(), "row and object both go once the store recovers");
    }

    const FAIR_GRACE: std::time::Duration = std::time::Duration::from_mins(35);
    static FAIR_CURSOR: SweepCursor = SweepCursor::new();

    async fn pin(root: &Path, hash: &str) -> Vec<u8> {
        let object = root.join(hash);
        let bytes = tokio::fs::read(&object).await.unwrap();
        tokio::fs::remove_file(&object).await.unwrap();
        tokio::fs::create_dir(&object).await.unwrap();
        tokio::fs::write(object.join("pinned"), b"").await.unwrap();
        bytes
    }

    async fn sweep_until_gone(pool: &sqlx::PgPool, store: &BlobStore, hashes: &[String]) -> i64 {
        let mut sweeps = 0;
        loop {
            let left: i64 =
                sqlx::query_scalar("SELECT count(*) FROM daemon_blobs WHERE hash = ANY($1)")
                    .bind(hashes)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            if left == 0 || sweeps == 4 {
                return left;
            }
            sweep_unreferenced_with(pool, store, FAIR_GRACE, &FAIR_CURSOR).await.unwrap();
            sweeps += 1;
        }
    }

    #[tokio::test]
    async fn blobs_that_keep_failing_to_delete_do_not_starve_newer_ones() {
        crate::test_db::with_isolated_blobs("blob_sweep_fair", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let mut stuck = Vec::new();
            let mut bytes = Vec::new();
            for i in 0..SWEEP_BATCH {
                let hash = store(&pool, &store_, "stuck").await;
                sqlx::query(
                    "UPDATE daemon_blobs SET created_at = \
                 now() - interval '55 minutes' + make_interval(secs => $2::float8) \
                 WHERE hash = $1",
                )
                .bind(&hash)
                .bind(i)
                .execute(&pool)
                .await
                .unwrap();
                bytes.push(pin(dir.path(), &hash).await);
                stuck.push(hash);
            }
            let newer = store(&pool, &store_, "newer").await;
            sqlx::query(
            "UPDATE daemon_blobs SET created_at = now() - interval '45 minutes' WHERE hash = $1",
        )
        .bind(&newer)
        .execute(&pool)
        .await
        .unwrap();

            let newer_left = sweep_until_gone(&pool, &store_, std::slice::from_ref(&newer)).await;
            let stuck_kept: i64 =
                sqlx::query_scalar("SELECT count(*) FROM daemon_blobs WHERE hash = ANY($1)")
                    .bind(&stuck)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            for (hash, bytes) in stuck.iter().zip(&bytes) {
                let object = dir.path().join(hash);
                tokio::fs::remove_dir_all(&object).await.unwrap();
                tokio::fs::write(&object, bytes).await.unwrap();
            }
            let stuck_left = sweep_until_gone(&pool, &store_, &stuck).await;
            let mut all = stuck.clone();
            all.push(newer.clone());
            sqlx::query("DELETE FROM daemon_blobs WHERE hash = ANY($1)")
                .bind(&all)
                .execute(&pool)
                .await
                .unwrap();

            assert_eq!(newer_left, 0, "sweeps reach the newer blob past the failing ones");
            assert!(!dir.path().join(&newer).exists(), "its bytes go with it");
            assert_eq!(stuck_kept, SWEEP_BATCH, "every failed delete keeps its row");
            assert_eq!(stuck_left, 0, "the sweep comes back to the failed ones once they recover");
        })
        .await;
    }

    #[tokio::test]
    async fn a_sweep_counts_failed_collections_and_the_oldest_uncollected_age() {
        crate::test_db::with_isolated_blobs("blob_sweep_failed_count", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let hash = store(&pool, &store_, "counted").await;
            sqlx::query(
            "UPDATE daemon_blobs SET created_at = now() - interval '59 minutes' WHERE hash = $1",
        )
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
            pin(dir.path(), &hash).await;

            let outcome =
                sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &SweepCursor::new()).await;
            let kept = row_exists(&pool, &hash).await;
            forget(&pool, &hash).await;

            let outcome = outcome.unwrap();
            assert!(kept);
            assert!(outcome.failed >= 1, "the pinned blob counts as failed: {outcome:?}");
            assert!(
                outcome.oldest_age_secs.is_some_and(|secs| secs >= 59 * 60),
                "the kept blob is the oldest left: {outcome:?}"
            );
        })
        .await;
    }

    /// Makes the commit of any transaction that deletes `hash`'s row fail.
    struct FailingCommit {
        name: String,
    }

    impl FailingCommit {
        async fn install(pool: &sqlx::PgPool, hash: &str) -> Self {
            assert!(is_sha256_hex(hash));
            let name = format!("blob_commit_fails_{}", uuid::Uuid::new_v4().simple());
            for sql in [
                format!(
                    "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS \
                     $$BEGIN RAISE EXCEPTION 'commit refused'; END$$"
                ),
                format!(
                    "CREATE CONSTRAINT TRIGGER {name} AFTER DELETE ON daemon_blobs \
                     DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                     WHEN (OLD.hash = '{hash}') EXECUTE FUNCTION {name}()"
                ),
            ] {
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await.unwrap();
            }
            Self { name }
        }

        async fn remove(self, pool: &sqlx::PgPool) {
            let name = self.name;
            for sql in
                [format!("DROP TRIGGER {name} ON daemon_blobs"), format!("DROP FUNCTION {name}()")]
            {
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn a_failed_blob_is_retried_while_a_backlog_keeps_every_page_full() {
        crate::test_db::with_isolated_blobs("blob_sweep_backlog_retry", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let failing = store(&pool, &store_, "fails once").await;
            sqlx::query(
                "UPDATE daemon_blobs SET created_at = now() - interval '59 minutes' \
                 WHERE hash = $1",
            )
            .bind(&failing)
            .execute(&pool)
            .await
            .unwrap();
            let bytes = pin(dir.path(), &failing).await;
            sqlx::query(
                "INSERT INTO daemon_blobs (hash, byte_len, bytes, file_stored, created_at) \
                 SELECT encode(sha256(convert_to($1 || g::text, 'UTF8')), 'hex'), 0, '', false, \
                        now() - interval '50 minutes' \
                 FROM generate_series(1, $2) g",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(2 * SWEEP_BATCH - 1)
            .execute(&pool)
            .await
            .unwrap();
            let cursor = SweepCursor::new();

            let first = sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &cursor).await.unwrap();
            let object = dir.path().join(&failing);
            tokio::fs::remove_dir_all(&object).await.unwrap();
            tokio::fs::write(&object, &bytes).await.unwrap();
            let second =
                sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &cursor).await.unwrap();
            let kept = row_exists(&pool, &failing).await;

            assert_eq!((first.collected, first.failed), (99, 1), "{first:?}");
            assert!(second.collected >= 100, "the backlog page still advances: {second:?}");
            assert!(!kept, "the recovered blob is retried before the backlog clears");
        })
        .await;
    }

    async fn seed_metadata_rows(pool: &sqlx::PgPool, count: i64, age: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO daemon_blobs (hash, byte_len, bytes, file_stored, created_at) \
             SELECT encode(sha256(convert_to($1 || g::text, 'UTF8')), 'hex'), 0, '', false, \
                    now() - interval '{age}' \
             FROM generate_series(1, $2) g"
        )))
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(count)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_sweep_removes_objects_without_a_row_only_from_its_own_store() {
        crate::test_db::with_isolated_blobs("blob_sweep_own_store", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let object = dir.path().join(hex::encode(sha2::Sha256::digest(b"of another server")));
            std::fs::write(&object, b"of another server").unwrap();
            let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_hours(48);
            let file = std::fs::File::options().write(true).open(&object).unwrap();
            file.set_modified(two_days_ago).unwrap();

            sweep_store(&pool, &store_).await;
            sweep_store(&pool, &store_).await;
            assert!(object.exists(), "nothing here says that the store is this server's");

            crate::blob_owner::own(&pool, &store_).await;
            sweep_store(&pool, &store_).await;
            assert!(!object.exists(), "a leftover in its own store goes");
        })
        .await;
    }

    #[tokio::test]
    async fn an_unfinished_restore_costs_no_blob() {
        crate::test_db::with_isolated_blobs("blob_sweep_no_keys", |pool| async move {
            let run = async |sql: String| {
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&pool).await.unwrap();
            };
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let hash = store(&pool, &store_, "restored").await;
            run("UPDATE daemon_blobs SET created_at = now() - interval '3 days'".into()).await;
            for table in ["daemon_blobs", "plugins", "session_attachments", "session_blob_links"] {
                let (name, key): (String, String) = sqlx::query_as(
                    "SELECT conname::text, pg_get_constraintdef(oid) FROM pg_constraint \
                     WHERE contype = 'p' AND conrelid = to_regclass($1)",
                )
                .bind(table)
                .fetch_one(&pool)
                .await
                .unwrap();
                run(format!("ALTER TABLE {table} DROP CONSTRAINT {name} CASCADE")).await;
                sweep_store(&pool, &store_).await;
                assert!(row_exists(&pool, &hash).await, "swept while {table} was restored");
                delete_unreferenced_with(&pool, &store_, &hash).await;
                assert!(row_exists(&pool, &hash).await, "deleted while {table} was restored");
                assert!(dir.path().join(&hash).exists(), "lost while {table} was restored");
                run(format!("ALTER TABLE {table} ADD CONSTRAINT {name} {key}")).await;
            }
            sweep_store(&pool, &store_).await;
            assert!(!row_exists(&pool, &hash).await, "a finished restore is swept as ever");
            assert!(!dir.path().join(&hash).exists());
        })
        .await;
    }

    #[tokio::test]
    async fn one_sweep_pass_works_through_a_backlog_of_several_pages() {
        crate::test_db::with_isolated_blobs("blob_sweep_pass_pages", |pool| async move {
            seed_metadata_rows(&pool, 2 * SWEEP_BATCH + 50, "2 days").await;

            sweep(&pool).await;
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(left, 0, "one pass keeps paging while pages come back full");
        })
        .await;
    }

    #[tokio::test]
    async fn a_sweep_page_reads_daemon_blobs_in_index_order() {
        crate::test_db::with_isolated_blobs("blob_sweep_page_index", |pool| async move {
            seed_metadata_rows(&pool, 2_000, "2 days").await;
            let mut conn = pool.acquire().await.unwrap();
            sqlx::raw_sql(
                "ANALYZE daemon_blobs; SET enable_seqscan = off; \
                 SET enable_hashjoin = off; SET enable_mergejoin = off",
            )
            .execute(&mut *conn)
            .await
            .unwrap();
            let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "EXPLAIN {}",
                PAGE_SQL
                    .replace("$1", "86400::float8")
                    .replace("$2", "100")
                    .replace("$3::timestamptz", "'2000-01-01'::timestamptz")
                    .replace("$3", "'2000-01-01'::timestamptz")
                    .replace("$4", "''")
                    .replace("$5::timestamptz", "NULL::timestamptz")
                    .replace("($5, $6)", "(NULL::timestamptz, NULL::text)")
            )))
            .fetch_all(&mut *conn)
            .await
            .unwrap();
            sqlx::raw_sql("RESET enable_seqscan; RESET enable_hashjoin; RESET enable_mergejoin")
                .execute(&mut *conn)
                .await
                .unwrap();
            let plan = plan.join("\n");

            let scan = plan
                .lines()
                .position(|l| l.contains("Scan using") && l.contains("on daemon_blobs b"));
            let keyset = scan.and_then(|i| plan.lines().nth(i + 1)).is_some_and(|l| {
                l.contains("Index Cond") && l.contains("ROW(created_at, hash) > ROW(")
            });
            assert!(keyset, "the cursor's keyset is an index condition: {plan}");
            assert!(!plan.contains("Sort Key: b.created_at"), "{plan}");
        })
        .await;
    }

    #[tokio::test]
    async fn the_oldest_age_forgets_a_failed_blob_collected_mid_lap() {
        crate::test_db::with_isolated_blobs("blob_sweep_gauge_mid_lap", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let failing = store(&pool, &store_, "fails then recovers").await;
            sqlx::query(
                "UPDATE daemon_blobs SET created_at = now() - interval '59 minutes' \
                 WHERE hash = $1",
            )
            .bind(&failing)
            .execute(&pool)
            .await
            .unwrap();
            let bytes = pin(dir.path(), &failing).await;
            seed_metadata_rows(&pool, 2 * SWEEP_BATCH - 1, "50 minutes").await;
            let cursor = SweepCursor::new();

            let first = sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &cursor).await.unwrap();
            let object = dir.path().join(&failing);
            tokio::fs::remove_dir_all(&object).await.unwrap();
            tokio::fs::write(&object, &bytes).await.unwrap();
            let second =
                sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &cursor).await.unwrap();
            let kept = row_exists(&pool, &failing).await;

            assert!(first.oldest_age_secs.is_some_and(|secs| secs >= 59 * 60), "{first:?}");
            assert!(!kept, "the retry collected it while the lap is still open");
            assert_eq!(second.oldest_age_secs, Some(0), "nothing failed is left: {second:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn a_row_whose_collection_errors_does_not_stop_the_rest_of_the_page() {
        crate::test_db::with_isolated_blobs("blob_sweep_row_error", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store_ = BlobStore::File(dir.path().to_owned());
            let erroring = store(&pool, &store_, "commit refused in a sweep").await;
            let after = store(&pool, &store_, "after the refused one").await;
            let failing = FailingCommit::install(&pool, &erroring).await;
            for (hash, age) in [(&erroring, "58 minutes"), (&after, "57 minutes")] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE daemon_blobs SET created_at = now() - interval '{age}' WHERE hash = $1"
                )))
                .bind(hash)
                .execute(&pool)
                .await
                .unwrap();
            }

            let outcome =
                sweep_unreferenced_with(&pool, &store_, FAIR_GRACE, &SweepCursor::new()).await;
            failing.remove(&pool).await;
            let after_kept = row_exists(&pool, &after).await;
            forget(&pool, &erroring).await;
            forget(&pool, &after).await;

            let outcome = outcome.expect("a per-row error does not abort the sweep");
            assert!(outcome.failed >= 1, "the refused commit counts as failed: {outcome:?}");
            assert!(!after_kept, "the blob after the erroring one is still collected");
        })
        .await;
    }

    #[tokio::test]
    async fn an_object_lost_to_a_failed_collection_commit_is_rewritten_by_the_next_upload() {
        let Some(pool) = gc_pool("blob_gc_failed_commit").await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let hash = store(&pool, &store_, "commit refused").await;
        let object = dir.path().join(&hash);
        let bytes = tokio::fs::read(&object).await.unwrap();
        age(&pool, &hash).await;

        let failing = FailingCommit::install(&pool, &hash).await;
        let collected = collect(&pool, &store_, &hash, COLLECT_GRACE).await;
        failing.remove(&pool).await;
        let kept = row_exists(&pool, &hash).await;
        let mut conn = pool.acquire().await.unwrap();
        let again = crate::routes::store_blob_with(&mut conn, &store_, &bytes, None).await;
        let read = crate::routes::read_blob_with(&mut conn, &store_, &hash).await;
        drop(conn);
        forget(&pool, &hash).await;

        assert!(!matches!(collected, Ok(true)), "a refused commit is not collected: {collected:?}");
        assert!(kept, "the refused commit keeps the row");
        assert!(again.is_ok_and(|s| !s.created), "the upload finds the kept row");
        assert_eq!(read.unwrap(), Some(bytes), "the kept row serves its bytes again");
    }

    #[tokio::test]
    async fn collection_waits_for_a_concurrent_store_and_its_reference() {
        let name = "blob_gc_races_store";
        let Some(pool) = gc_pool(name).await else { return };
        let dir = tempfile::tempdir().unwrap();
        let store_ = BlobStore::File(dir.path().to_owned());
        let (uid, sid) = cctui_server_kernel::test_support::seed_session(&pool, name).await;
        let hash = store(&pool, &store_, "restored").await;
        let bytes = tokio::fs::read(dir.path().join(&hash)).await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        let again = crate::routes::store_blob_with(&mut tx, &store_, &bytes, None).await.unwrap();
        assert!(!again.created);
        let gc = tokio::spawn({
            let (pool, root, hash) = (pool.clone(), dir.path().to_owned(), hash.clone());
            async move { collect_unreferenced(&pool, &BlobStore::File(root), &hash).await.unwrap() }
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!gc.is_finished(), "the collection waits for the storing transaction");
        sqlx::query("INSERT INTO session_blob_links (session_id, hash) VALUES ($1, $2)")
            .bind(&sid)
            .bind(&hash)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert!(!gc.await.unwrap(), "the reference committed with the store keeps the blob");
        assert!(row_exists(&pool, &hash).await);
        assert!(dir.path().join(&hash).exists());
        drop_session(&pool, uid, &hash).await;
    }
}
