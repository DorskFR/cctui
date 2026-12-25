//! Which server may delete from an external blob store.
//!
//! The store holds a marker with a token that only its owner's database knows, replaced on every
//! sweep, so neither another server nor a restored copy of the database
//! mistakes the objects it does not know for its own leftovers.

use std::time::Duration;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::blob_orphans::{OrphanCursor, Removed, candidates};
use crate::blob_store::BlobStore;

/// No dot in front: such names are swept as stale temporary files.
pub const MARKER: &str = "cctui-store-owner";
/// Written over a marker two databases both had a claim to.
const CONTESTED: &str = "contested";

const TURN_SQL: &str =
    "SELECT pg_try_advisory_xact_lock(hashtext('cctui_blob_store_claim:' || current_schema()))";
const RENEW_SQL: &str = "UPDATE blob_store_claims SET token = $1, next = $2, renewed_at = now() \
     WHERE token = $1 OR next = $1";

/// Whether this database owns the store, renewing its claim.
///
/// A store without a marker is taken when most of its objects are known here.
/// `false` also while another replica renews.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "claim_blob_store"))]
pub async fn claim(pool: &sqlx::PgPool, store: &BlobStore, grace: Duration) -> sqlx::Result<bool> {
    if !store.is_external() {
        return Ok(false);
    }
    let mut turn = pool.begin().await?;
    let ours: bool = sqlx::query_scalar(TURN_SQL).fetch_one(&mut *turn).await?;
    if !ours {
        return Ok(false);
    }
    let claimed = claim_in_turn(pool, store, grace).await?;
    turn.commit().await?;
    Ok(claimed)
}

/// The database learns the next token before the store does, so a crash in
/// between leaves a marker that is still known.
async fn claim_in_turn(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: Duration,
) -> sqlx::Result<bool> {
    let next = Uuid::new_v4();
    let Some(marker) = read(store).await? else {
        if !mostly_known(pool, store, grace).await? {
            tracing::warn!(
                "the blob store holds mostly objects this database does not know: nothing is \
                 deleted from it, see docs/image-blobs.md"
            );
            return Ok(false);
        }
        sqlx::query("INSERT INTO blob_store_claims (token, next) VALUES ($1, $1)")
            .bind(next)
            .execute(pool)
            .await?;
        write(store, &next.to_string()).await?;
        return Ok(true);
    };
    if let Ok(held) = Uuid::parse_str(&marker) {
        let renewed = sqlx::query(RENEW_SQL).bind(held).bind(next).execute(pool).await?;
        if renewed.rows_affected() > 0 {
            write(store, &next.to_string()).await?;
            return Ok(true);
        }
    }
    // Two copies of one database cannot tell which of them is the original, so
    // the one that finds itself overtaken stops the other as well.
    let claimed_before: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM blob_store_claims)")
            .fetch_one(pool)
            .await?;
    if claimed_before && marker != CONTESTED {
        write(store, CONTESTED).await?;
    }
    tracing::warn!(
        "the blob store belongs to another server or another copy of this database: nothing is \
         deleted from it, see docs/image-blobs.md"
    );
    Ok(false)
}

/// Whether the store carries a marker this database does not know.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn foreign(conn: &mut sqlx::PgConnection, store: &BlobStore) -> sqlx::Result<bool> {
    let Some(marker) = read(store).await? else { return Ok(false) };
    let Ok(held) = Uuid::parse_str(&marker) else { return Ok(true) };
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM blob_store_claims WHERE token = $1 OR next = $1)",
    )
    .bind(held)
    .fetch_one(conn)
    .await
}

async fn mostly_known(
    pool: &sqlx::PgPool,
    store: &BlobStore,
    grace: Duration,
) -> sqlx::Result<bool> {
    let listed = candidates(store, grace, &OrphanCursor::new(), &mut Removed::default()).await?;
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs WHERE hash = ANY($1)")
        .bind(&listed)
        .fetch_one(pool)
        .await?;
    Ok(usize::try_from(known).is_ok_and(|known| known * 2 >= listed.len()))
}

async fn read(store: &BlobStore) -> sqlx::Result<Option<String>> {
    let bytes = match store {
        BlobStore::Postgres => None,
        BlobStore::File(root) => match tokio::fs::read(root.join(MARKER)).await {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        },
        BlobStore::S3 { client, prefix } => {
            client.get_object(&format!("{prefix}{MARKER}")).await.map_err(|e| s3_error(&e))?
        }
    };
    Ok(bytes.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned()))
}

async fn write(store: &BlobStore, text: &str) -> sqlx::Result<()> {
    match store {
        BlobStore::Postgres => Ok(()),
        BlobStore::File(root) => {
            tokio::fs::create_dir_all(root).await?;
            let tmp = root.join(format!(".{MARKER}.{}", Uuid::new_v4()));
            tokio::fs::write(&tmp, text).await?;
            Ok(tokio::fs::rename(&tmp, root.join(MARKER)).await?)
        }
        BlobStore::S3 { client, prefix } => {
            let hash = hex::encode(Sha256::digest(text.as_bytes()));
            client
                .put_object(&format!("{prefix}{MARKER}"), text.as_bytes(), &hash)
                .await
                .map_err(|e| s3_error(&e))
        }
    }
}

fn s3_error(e: &anyhow::Error) -> sqlx::Error {
    sqlx::Error::Protocol(format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blob_store::delete_unreferenced_with;
    use crate::test_db::with_isolated_blobs;

    const NOW: Duration = Duration::ZERO;

    async fn stored(pool: &sqlx::PgPool, store: &BlobStore, tag: &str) -> String {
        let bytes = format!("{tag} {}", Uuid::new_v4()).into_bytes();
        let mut conn = pool.acquire().await.unwrap();
        crate::routes::store_blob_with(&mut conn, store, &bytes, None).await.unwrap().hash
    }

    async fn copy_claims(from: &sqlx::PgPool, to: &sqlx::PgPool) {
        let claims: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT token, next FROM blob_store_claims")
            .fetch_all(from)
            .await
            .unwrap();
        for (token, next) in claims {
            sqlx::query("INSERT INTO blob_store_claims (token, next) VALUES ($1, $2)")
                .bind(token)
                .bind(next)
                .execute(to)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn another_server_on_the_same_store_deletes_nothing_from_it() {
        with_isolated_blobs("blob_owner_first", |first| async move {
            with_isolated_blobs("blob_owner_second", |second| async move {
                let dir = tempfile::tempdir().unwrap();
                let store = BlobStore::File(dir.path().to_owned());
                let hash = stored(&first, &store, "picture").await;
                assert!(!claim(&second, &store, NOW).await.unwrap(), "unmarked, but not its own");
                assert!(claim(&first, &store, NOW).await.unwrap(), "an existing store is taken");
                assert!(!claim(&second, &store, NOW).await.unwrap());

                sqlx::query(
                    "INSERT INTO daemon_blobs (hash, byte_len, bytes, file_stored) \
                     VALUES ($1, 1, ''::bytea, true)",
                )
                .bind(&hash)
                .execute(&second)
                .await
                .unwrap();
                delete_unreferenced_with(&second, &store, &hash).await;
                let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs")
                    .fetch_one(&second)
                    .await
                    .unwrap();
                assert_eq!(rows, 0, "the second server forgets its row");
                assert!(dir.path().join(&hash).exists(), "the first server's object stays");

                assert!(claim(&first, &store, NOW).await.unwrap(), "the owner is not disturbed");
                delete_unreferenced_with(&first, &store, &hash).await;
                assert!(!dir.path().join(&hash).exists(), "the owner still deletes");
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_restored_copy_beside_the_original_stops_deletes_until_the_marker_goes() {
        with_isolated_blobs("blob_owner_original", |original| async move {
            with_isolated_blobs("blob_owner_copy", |copy| async move {
                let (_s3, store) = crate::test_s3::FakeS3::start().await;
                assert!(claim(&original, &store, NOW).await.unwrap(), "an empty store is taken");
                copy_claims(&original, &copy).await;
                assert!(claim(&original, &store, NOW).await.unwrap());
                assert!(claim(&original, &store, NOW).await.unwrap());

                assert!(!claim(&copy, &store, NOW).await.unwrap(), "its token is outdated");
                assert!(!claim(&original, &store, NOW).await.unwrap(), "which one is right?");
                let mut conn = original.acquire().await.unwrap();
                assert!(foreign(&mut conn, &store).await.unwrap());
                drop(conn);

                let BlobStore::S3 { client, prefix } = &store else { unreachable!() };
                client.delete_object(&format!("{prefix}{MARKER}")).await.unwrap();
                assert!(claim(&original, &store, NOW).await.unwrap(), "settled by hand");
            })
            .await;
        })
        .await;
    }
}
