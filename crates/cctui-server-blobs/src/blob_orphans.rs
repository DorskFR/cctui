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
/// A page of fewer objects says nothing about the database.
const TELLING_PAGE: usize = 20;
const OVERRULED_SQL: &str =
    "SELECT EXISTS (SELECT 1 FROM blob_store_claims WHERE delete_unknown_until > now())";
pub const TEMP_FILE_GRACE: Duration = Duration::from_hours(1);
/// Parts of an upload go with its row; this is for those that lost theirs.
const PARKED_GRACE: Duration =
    crate::blob_store::UPLOAD_LIFE.saturating_add(Duration::from_hours(1));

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

/// Removes the old objects of the next page that have no row.
///
/// Unless they are so many that the database is more likely to be incomplete.
/// Such a page is judged again next time: those behind it may be too short to
/// tell.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "reconcile_orphans"))]
pub async fn reconcile_with(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: Duration,
    cursor: &OrphanCursor,
) -> sqlx::Result<Removed> {
    let mut removed = Removed::default();
    let from = cursor.get();
    let candidates = candidates(store, grace, cursor, &mut removed).await?;
    if candidates.is_empty() {
        crate::blob_owner::note_owned(true);
        return Ok(removed);
    }
    let owned: Vec<String> =
        sqlx::query_scalar("SELECT hash FROM daemon_blobs WHERE hash = ANY($1)")
            .bind(&candidates)
            .fetch_all(pool)
            .await?;
    let unknown = candidates.len() - owned.len();
    let doubtful = candidates.len() >= TELLING_PAGE
        && unknown * 4 > candidates.len()
        && !sqlx::query_scalar::<_, bool>(OVERRULED_SQL).fetch_one(pool).await?;
    crate::blob_owner::note_owned(!doubtful);
    if doubtful {
        cursor.set(from);
        tracing::warn!(
            unknown,
            of = candidates.len(),
            "too many blob objects have no row in the database: a restore may be incomplete, so \
             none is deleted. If they are leftovers, run: UPDATE blob_store_claims SET \
             delete_unknown_until = now() + interval '1 day'; see docs/image-blobs.md"
        );
        return Ok(removed);
    }
    for hash in candidates.iter().filter(|h| !owned.contains(h)) {
        if remove_unowned(pool, store, hash, grace).await? {
            removed.objects += 1;
        }
    }
    Ok(removed)
}

pub(crate) struct FirstPage {
    pub blobs: Vec<String>,
    /// More may follow.
    pub full: bool,
}

/// The first names of the store, whatever their age; removes nothing.
pub(crate) async fn first_page(store: &BlobStore) -> sqlx::Result<FirstPage> {
    let names = match store {
        BlobStore::Postgres => Vec::new(),
        BlobStore::File(root) => names_after(root, None).await?,
        BlobStore::S3 { client, prefix } => client
            .list_objects(prefix, None, ORPHAN_BATCH)
            .await
            .map_err(|e| sqlx::Error::Protocol(format!("{e:#}")))?
            .into_iter()
            .filter_map(|o| o.key.strip_prefix(prefix.as_str()).map(str::to_owned))
            .collect(),
    };
    let full = names.len() >= usize::from(ORPHAN_BATCH);
    Ok(FirstPage { blobs: names.into_iter().filter(|name| is_sha256_hex(name)).collect(), full })
}

/// The next page of object names older than `grace`.
async fn candidates(
    store: &BlobStore,
    grace: Duration,
    cursor: &OrphanCursor,
    removed: &mut Removed,
) -> sqlx::Result<Vec<String>> {
    match store {
        BlobStore::Postgres => Ok(Vec::new()),
        BlobStore::File(root) => file_candidates(root, grace, cursor, removed).await,
        BlobStore::S3 { client, prefix } => {
            object_candidates(client, prefix, grace, cursor, removed).await
        }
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
        if let Some(hidden) = name.strip_prefix('.') {
            let parked = hidden.starts_with(crate::blob_store::PARKED);
            let grace = if parked { PARKED_GRACE } else { TEMP_FILE_GRACE };
            if age >= grace && remove(&path).await {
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
    removed: &mut Removed,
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
    let parked = format!("{prefix}{}", crate::blob_store::PARKED);
    for stale in page.iter().filter(|o| {
        o.key.starts_with(&parked) && o.last_modified.elapsed().is_ok_and(|age| age >= PARKED_GRACE)
    }) {
        match client.delete_object(&stale.key).await {
            Ok(()) => removed.temp_files += 1,
            Err(e) => tracing::warn!("interrupted upload not removed: {e:#}"),
        }
    }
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
    async fn a_half_restored_database_deletes_nothing_until_a_person_says_so() {
        crate::test_db::with_isolated_blobs("blob_orphans_half_restored", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let store = BlobStore::File(root.to_owned());
            crate::blob_owner::own(&pool, &store).await;
            let mut missing = Vec::new();
            for n in 0..24 {
                let (hash, bytes) = object("before the dump");
                if n % 3 == 0 {
                    missing.push(hash.clone());
                } else {
                    let mut conn = pool.acquire().await.unwrap();
                    crate::routes::store_blob_with(&mut conn, &store, &bytes, None).await.unwrap();
                }
                put(root, &hash, &bytes, GRACE * 2);
            }
            let left = || missing.iter().filter(|hash| root.join(hash).exists()).count();

            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;
            assert_eq!((removed.unwrap(), left()), (Removed::default(), 8));

            sqlx::query(
                "UPDATE blob_store_claims SET delete_unknown_until = now() + interval '1 day'",
            )
            .execute(&pool)
            .await
            .unwrap();
            let removed = reconcile_with(&pool, &store, GRACE, &OrphanCursor::new()).await;
            assert_eq!((removed.unwrap().objects, left()), (8, 0));
            assert!(root.join(crate::blob_owner::MARKER).exists(), "the marker is no leftover");
        })
        .await;
    }

    #[tokio::test]
    async fn a_short_last_page_behind_a_doubtful_one_is_left_alone() {
        crate::test_db::with_isolated_blobs("blob_orphans_last_page", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let store = BlobStore::File(root.to_owned());
            let all = usize::from(ORPHAN_BATCH) + TELLING_PAGE / 2;
            for _ in 0..all {
                let (hash, bytes) = object("without a row");
                put(root, &hash, &bytes, GRACE * 2);
            }
            let cursor = OrphanCursor::new();
            for _ in 0..2 {
                let removed = reconcile_with(&pool, &store, GRACE, &cursor).await;
                assert_eq!(removed.unwrap(), Removed::default());
            }
            assert_eq!(std::fs::read_dir(root).unwrap().count(), all);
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
