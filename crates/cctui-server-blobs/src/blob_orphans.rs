use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::blob_store::BlobStore;
use crate::routes::is_sha256_hex;

/// Every external write holds this shared until its row commits; the orphan
/// pass takes it exclusively before removing an object that has no row.
pub(crate) const OBJECT_LOCK_SHARED_SQL: &str =
    "SELECT pg_advisory_xact_lock_shared(hashtext('cctui_blob_object'), hashtext($1))";
const OBJECT_TRY_LOCK_SQL: &str =
    "SELECT pg_try_advisory_xact_lock(hashtext('cctui_blob_object'), hashtext($1))";

const ORPHAN_BATCH: u16 = 1_000;
pub const TEMP_FILE_GRACE: Duration = Duration::from_hours(1);

#[derive(Default)]
pub struct OrphanCursor(Mutex<Option<String>>);

impl OrphanCursor {
    #[must_use]
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn get(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn set(&self, name: Option<String>) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = name;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub temp_files: u64,
    pub objects: u64,
}

impl Removed {
    #[must_use]
    pub const fn any(&self) -> bool {
        self.temp_files > 0 || self.objects > 0
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "reconcile_orphans"))]
pub async fn reconcile_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: Duration,
    cursor: &OrphanCursor,
) -> sqlx::Result<Removed> {
    let mut removed = Removed::default();
    let candidates = candidates(store, grace, cursor, &mut removed).await?;
    if candidates.is_empty() {
        return Ok(removed);
    }
    let owned: Vec<String> =
        sqlx::query_scalar("SELECT hash FROM daemon_blobs WHERE hash = ANY($1)")
            .bind(&candidates)
            .fetch_all(pool)
            .await?;
    for hash in candidates.iter().filter(|h| !owned.contains(h)) {
        if remove_unowned(pool, store, hash, grace).await? {
            removed.objects += 1;
        }
    }
    Ok(removed)
}

/// The next page of object names older than `grace`.
pub(crate) async fn candidates(
    store: &BlobStore,
    grace: Duration,
    cursor: &OrphanCursor,
    removed: &mut Removed,
) -> sqlx::Result<Vec<String>> {
    match store {
        BlobStore::Postgres => Ok(Vec::new()),
        BlobStore::File(root) => file_candidates(root, grace, cursor, removed).await,
        BlobStore::S3 { client, prefix } => object_candidates(client, prefix, grace, cursor).await,
    }
}

/// Removes stale temporary files on the way; yields old object names.
async fn file_candidates(
    root: &Path,
    grace: Duration,
    cursor: &OrphanCursor,
    removed: &mut Removed,
) -> sqlx::Result<Vec<String>> {
    let names = names_after(root, cursor.get().as_deref()).await?;
    cursor.set(if names.len() >= usize::from(ORPHAN_BATCH) { names.last().cloned() } else { None });
    let mut candidates = Vec::new();
    for name in names {
        let path = root.join(&name);
        let Some(age) = file_age(&path).await else { continue };
        if name.starts_with('.') {
            if age >= TEMP_FILE_GRACE && remove(&path).await {
                removed.temp_files += 1;
            }
        } else if is_sha256_hex(&name) && age >= grace {
            candidates.push(name);
        }
    }
    Ok(candidates)
}

async fn object_candidates(
    client: &cctui_aws::s3::S3Client,
    prefix: &str,
    grace: Duration,
    cursor: &OrphanCursor,
) -> sqlx::Result<Vec<String>> {
    let page = client
        .list_objects(prefix, cursor.get().as_deref(), ORPHAN_BATCH)
        .await
        .map_err(|e| sqlx::Error::Protocol(format!("{e:#}")))?;
    cursor.set(if page.len() >= usize::from(ORPHAN_BATCH) {
        page.last().map(|o| o.key.clone())
    } else {
        None
    });
    Ok(page
        .into_iter()
        .filter(|o| o.last_modified.elapsed().is_ok_and(|age| age >= grace))
        .filter_map(|o| o.key.strip_prefix(prefix).map(str::to_owned))
        .filter(|hash| is_sha256_hex(hash))
        .collect())
}

async fn remove_unowned(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    hash: &str,
    grace: Duration,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let locked: bool =
        sqlx::query_scalar(OBJECT_TRY_LOCK_SQL).bind(hash).fetch_one(&mut *tx).await?;
    if !locked {
        return Ok(false);
    }
    let owned: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM daemon_blobs WHERE hash = $1)")
            .bind(hash)
            .fetch_one(&mut *tx)
            .await?;
    let removed = !owned
        && match store {
            BlobStore::File(root) => {
                let path = root.join(hash);
                file_age(&path).await.is_some_and(|age| age >= grace) && remove(&path).await
            }
            _ => match store.delete_external(hash).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(hash, "orphaned blob object not removed: {e:#}");
                    false
                }
            },
        };
    tx.commit().await?;
    Ok(removed)
}

async fn names_after(root: &Path, after: Option<&str>) -> sqlx::Result<Vec<String>> {
    let mut dir = match tokio::fs::read_dir(root).await {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut names = BTreeSet::new();
    while let Some(entry) = dir.next_entry().await? {
        let Ok(name) = entry.file_name().into_string() else { continue };
        if after.is_some_and(|after| name.as_str() <= after) {
            continue;
        }
        names.insert(name);
        if names.len() > usize::from(ORPHAN_BATCH) {
            names.pop_last();
        }
    }
    Ok(names.into_iter().collect())
}

async fn file_age(path: &Path) -> Option<Duration> {
    let meta = tokio::fs::symlink_metadata(path).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(meta.modified().ok()?.elapsed().unwrap_or_default())
}

async fn remove(path: &Path) -> bool {
    match tokio::fs::remove_file(path).await {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            tracing::warn!(path = %path.display(), "orphaned blob file not removed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::time::SystemTime;

    const GRACE: Duration = Duration::from_hours(24);

    fn put(root: &Path, name: &str, bytes: &[u8], age: Duration) {
        let path = root.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    fn object(tag: &str) -> (String, Vec<u8>) {
        let bytes = format!("{tag} {}", uuid::Uuid::new_v4()).into_bytes();
        (hex::encode(Sha256::digest(&bytes)), bytes)
    }

    #[tokio::test]
    async fn the_orphan_pass_removes_stale_temporary_files_and_objects_without_a_row() {
        crate::test_db::with_isolated_blobs("blob_orphans_removed", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let store = BlobStore::File(root.to_owned());
            let (orphan, bytes) = object("orphan");
            put(root, &orphan, &bytes, GRACE * 2);
            let (fresh, bytes) = object("fresh orphan");
            put(root, &fresh, &bytes, Duration::ZERO);
            let (owned, bytes) = object("owned");
            let mut conn = pool.acquire().await.unwrap();
            crate::routes::store_blob_with(&mut conn, &store, &bytes, None).await.unwrap();
            drop(conn);
            put(root, &owned, &bytes, GRACE * 2);
            put(root, &format!(".{orphan}.stale"), b"partial", Duration::from_hours(2));
            put(root, &format!(".{fresh}.writing"), b"partial", Duration::ZERO);

            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;

            assert_eq!(removed.unwrap(), Removed { temp_files: 1, objects: 1 });
            assert!(!root.join(&orphan).exists(), "an old object without a row goes");
            assert!(root.join(&fresh).exists(), "a young object may still be committing");
            assert!(root.join(&owned).exists(), "an object with a row stays");
            assert!(!root.join(format!(".{orphan}.stale")).exists());
            assert!(root.join(format!(".{fresh}.writing")).exists(), "a write may be running");
        })
        .await;
    }

    #[tokio::test]
    async fn the_orphan_pass_removes_s3_objects_without_a_row_only() {
        crate::test_db::with_isolated_blobs("blob_orphans_s3", |pool| async move {
            let (s3, store) = crate::test_s3::FakeS3::start().await;
            let (orphan, bytes) = object("s3 orphan");
            store.write_external(&orphan, &bytes).await.unwrap();
            s3.age(&orphan, GRACE * 2);
            let (fresh, bytes) = object("s3 fresh orphan");
            store.write_external(&fresh, &bytes).await.unwrap();
            let (owned, bytes) = object("s3 owned");
            let mut conn = pool.acquire().await.unwrap();
            crate::routes::store_blob_with(&mut conn, &store, &bytes, None).await.unwrap();
            drop(conn);
            s3.age(&owned, GRACE * 2);

            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;

            assert_eq!(removed.unwrap(), Removed { temp_files: 0, objects: 1 });
            assert!(!s3.holds(&orphan), "an old object without a row goes");
            assert!(s3.holds(&fresh), "a young object may still be committing");
            assert!(s3.holds(&owned), "an object with a row stays");
        })
        .await;
    }

    #[tokio::test]
    async fn the_orphan_pass_keeps_an_s3_object_whose_upload_has_not_committed() {
        crate::test_db::with_isolated_blobs("blob_orphans_s3_in_flight", |pool| async move {
            let (s3, store) = crate::test_s3::FakeS3::start().await;
            let (hash, bytes) = object("s3 uploaded again");
            store.write_external(&hash, &bytes).await.unwrap();
            s3.age(&hash, GRACE * 2);

            let mut upload = pool.begin().await.unwrap();
            crate::routes::store_blob_with(&mut upload, &store, &bytes, None).await.unwrap();
            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;
            upload.commit().await.unwrap();

            assert_eq!(removed.unwrap(), Removed::default());
            assert!(s3.holds(&hash), "the committed row keeps its object");
        })
        .await;
    }

    #[tokio::test]
    async fn the_orphan_pass_keeps_an_object_whose_upload_has_not_committed() {
        crate::test_db::with_isolated_blobs("blob_orphans_in_flight", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let store = BlobStore::File(root.to_owned());
            let (hash, bytes) = object("uploaded again");
            put(root, &hash, &bytes, GRACE * 2);

            let mut upload = pool.begin().await.unwrap();
            crate::routes::store_blob_with(&mut upload, &store, &bytes, None).await.unwrap();
            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;
            upload.commit().await.unwrap();
            let owned: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM daemon_blobs WHERE hash = $1)")
                    .bind(&hash)
                    .fetch_one(&pool)
                    .await
                    .unwrap();

            assert_eq!(removed.unwrap(), Removed::default());
            assert!(owned && root.join(&hash).exists(), "the committed row keeps its bytes");
        })
        .await;
    }
}
