//! Which server may delete from an external blob store.
//!
//! The store holds a marker with a token that only its owner's database knows, replaced on every
//! sweep, so neither another server nor a restored copy of the database
//! mistakes the objects it does not know for its own leftovers.

use std::sync::atomic::{AtomicU8, Ordering};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::blob_orphans::first_page;
use crate::blob_store::{BlobStore, SWEEP_PERIOD};

/// No dot in front: such names are swept as stale temporary files.
pub const MARKER: &str = "cctui-store-owner";
/// Written over a marker two databases both had a claim to, followed by a new
/// token: whoever a person lets know it owns the store from then on.
const CONTESTED: &str = "contested";
/// What a store without a marker counts as carrying, for the same purpose.
const UNMARKED: Uuid = Uuid::nil();

const TURN_SQL: &str =
    "SELECT pg_try_advisory_xact_lock(hashtext('cctui_blob_store_claim:' || current_schema()))";
const RENEW_SQL: &str = "UPDATE blob_store_claims \
        SET token = $1, next = $2, place = $3, renewed_at = now() \
      WHERE token = $1 OR next = $1 \
  RETURNING taken_at <= now() - make_interval(secs => $4)";

/// 0: not known yet, 1: deletes are stopped, 2: this server deletes.
static OWNED: AtomicU8 = AtomicU8::new(0);

pub(crate) fn note_owned(owned: bool) {
    OWNED.store(1 + u8::from(owned), Ordering::Relaxed);
}

/// Whether this server deletes from the external store; `None` before it knows.
#[must_use]
pub fn owned() -> Option<bool> {
    match OWNED.load(Ordering::Relaxed) {
        0 => None,
        n => Some(n == 2),
    }
}

/// How long a claim rests once taken: two servers that take a store at once must
/// find out about each other before one of them deletes, however often the
/// replicas of one of them sweep.
fn rest_secs() -> f64 {
    2.0 * SWEEP_PERIOD.as_secs_f64()
}

/// The token in a marker, contested or not.
fn token(marker: &str) -> Option<Uuid> {
    Uuid::parse_str(marker.strip_prefix(CONTESTED).unwrap_or(marker).trim()).ok()
}

/// Names the store across restarts, so that a claim to another one says
/// nothing about it.
fn place(store: &BlobStore) -> String {
    match store {
        BlobStore::Postgres => String::new(),
        BlobStore::File(root) => root.display().to_string(),
        BlobStore::S3 { client, prefix } => {
            format!("{}/{}/{prefix}", client.origin(), client.bucket())
        }
    }
}

/// How a person gives the store with this token to a server.
fn take(token: Uuid) -> String {
    format!("INSERT INTO blob_store_claims (token, next) VALUES ('{token}', '{token}')")
}

/// Whether this database owns the store, renewing its claim.
///
/// A store without a marker is taken when nearly all its objects are known here.
/// `false` while a claim still rests, and while another replica renews.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "claim_blob_store"))]
pub async fn claim(pool: &sqlx::PgPool, store: &BlobStore) -> sqlx::Result<bool> {
    if !store.is_external() {
        return Ok(false);
    }
    let mut turn = pool.begin().await?;
    let ours: bool = sqlx::query_scalar(TURN_SQL).fetch_one(&mut *turn).await?;
    if !ours {
        return Ok(false);
    }
    let claimed = claim_in_turn(pool, store).await?;
    turn.commit().await?;
    Ok(claimed)
}

/// The database learns the next token before the store does, so a crash in
/// between leaves a marker that is still known.
async fn claim_in_turn(pool: &sqlx::PgPool, store: &BlobStore) -> sqlx::Result<bool> {
    let next = Uuid::new_v4();
    let marker = read(store).await?;
    let held = marker.as_deref().map_or(Some(UNMARKED), token);
    let renewed: Option<bool> = sqlx::query_scalar(RENEW_SQL)
        .bind(held)
        .bind(next)
        .bind(place(store))
        .bind(rest_secs())
        .fetch_optional(pool)
        .await?;
    if let Some(rested) = renewed {
        write(store, &next.to_string()).await?;
        if !rested {
            note_owned(true);
        }
        return Ok(rested);
    }
    let Some(marker) = marker else {
        if !nearly_all_known(pool, store).await? {
            note_owned(false);
            tracing::warn!(
                "the blob store has no owner and holds objects this database does not know: \
                 nothing is deleted from it. If it is this server's alone, run: {}; see \
                 docs/image-blobs.md",
                take(UNMARKED)
            );
            return Ok(false);
        }
        sqlx::query("INSERT INTO blob_store_claims (token, next, place) VALUES ($1, $1, $2)")
            .bind(next)
            .bind(place(store))
            .execute(pool)
            .await?;
        write(store, &next.to_string()).await?;
        note_owned(true);
        tracing::info!("the blob store is taken; its leftovers are deleted from later sweeps on");
        return Ok(false);
    };
    note_owned(false);
    // Two copies of one database cannot tell which of them is the original, so
    // the one that finds itself overtaken stops the other as well. So does one
    // that knows the objects but has no claim yet: a copy may have come first.
    let claimed_before: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM blob_store_claims WHERE place = $1)")
            .bind(place(store))
            .fetch_one(pool)
            .await?;
    let mut contested = marker.starts_with(CONTESTED).then_some(held).flatten();
    if contested.is_none() && (claimed_before || nearly_all_known(pool, store).await?) {
        write(store, &format!("{CONTESTED} {next}")).await?;
        contested = Some(next);
    }
    if let Some(token) = contested {
        tracing::warn!(
            "two databases claimed the blob store, so nothing is deleted from it any more. Keep \
             it configured where its pictures are in use, make sure that only one server uses \
             it, and run in that server's database: {}; see docs/image-blobs.md",
            take(token)
        );
    } else {
        tracing::warn!(
            "the blob store belongs to another server: this one deletes nothing from it, but the \
             owner deletes what this one stores there after a day. Give this server a store of \
             its own, see docs/image-blobs.md"
        );
    }
    Ok(false)
}

/// Whether the store does not carry a marker of this database, or one taken only
/// now: another server that ignores markers may use one without any.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn foreign(conn: &mut sqlx::PgConnection, store: &BlobStore) -> sqlx::Result<bool> {
    let Some(marker) = read(store).await? else { return Ok(true) };
    let Some(held) = token(&marker) else { return Ok(true) };
    sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM blob_store_claims \
                             WHERE (token = $1 OR next = $1) \
                               AND taken_at <= now() - make_interval(secs => $2))",
    )
    .bind(held)
    .bind(rest_secs())
    .fetch_one(conn)
    .await
}

/// Objects of any age count: a store of new pictures only is another server's
/// just as well. One unknown object may be an upload that failed.
async fn nearly_all_known(pool: &sqlx::PgPool, store: &BlobStore) -> sqlx::Result<bool> {
    let page = first_page(store).await?;
    let listed = page.blobs;
    if listed.is_empty() {
        return Ok(!page.full);
    }
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs WHERE hash = ANY($1)")
        .bind(&listed)
        .fetch_one(pool)
        .await?;
    let known = usize::try_from(known).unwrap_or_default();
    Ok(known * 2 > listed.len() && listed.len() - known <= (listed.len() / 20).max(1))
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

/// Makes the store this database's own, whatever it holds.
#[cfg(test)]
pub(crate) async fn own(pool: &sqlx::PgPool, store: &BlobStore) {
    let token = Uuid::new_v4();
    sqlx::query("INSERT INTO blob_store_claims (token, next, place) VALUES ($1, $1, $2)")
        .bind(token)
        .bind(place(store))
        .execute(pool)
        .await
        .unwrap();
    write(store, &token.to_string()).await.unwrap();
    rested(pool).await;
}

/// The claims here were taken long ago.
#[cfg(test)]
pub(crate) async fn rested(pool: &sqlx::PgPool) {
    sqlx::query("UPDATE blob_store_claims SET taken_at = now() - interval '1 hour'")
        .execute(pool)
        .await
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blob_store::delete_unreferenced_with;
    use crate::test_db::with_isolated_blobs;

    async fn stored(pool: &sqlx::PgPool, store: &BlobStore, tag: &str) -> String {
        let bytes = format!("{tag} {}", Uuid::new_v4()).into_bytes();
        let mut conn = pool.acquire().await.unwrap();
        crate::routes::store_blob_with(&mut conn, store, &bytes, None).await.unwrap().hash
    }

    async fn copy_claims(from: &sqlx::PgPool, to: &sqlx::PgPool) {
        let claims: Vec<(Uuid, Uuid, Option<String>)> =
            sqlx::query_as("SELECT token, next, place FROM blob_store_claims")
                .fetch_all(from)
                .await
                .unwrap();
        for (token, next, place) in claims {
            sqlx::query("INSERT INTO blob_store_claims (token, next, place) VALUES ($1, $2, $3)")
                .bind(token)
                .bind(next)
                .bind(place)
                .execute(to)
                .await
                .unwrap();
        }
        rested(to).await;
    }

    async fn know(pool: &sqlx::PgPool, hashes: &[String]) {
        sqlx::query(
            "INSERT INTO daemon_blobs (hash, byte_len, bytes, file_stored) \
             SELECT h, 1, ''::bytea, true FROM unnest($1::text[]) h",
        )
        .bind(hashes)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn an_unmarked_store_is_taken_only_by_who_knows_nearly_all_of_it() {
        with_isolated_blobs("blob_owner_original_unmarked", |original| async move {
            with_isolated_blobs("blob_owner_old_copy", |copy| async move {
                let dir = tempfile::tempdir().unwrap();
                let store = BlobStore::File(dir.path().to_owned());
                let mut hashes = Vec::new();
                for _ in 0..10 {
                    hashes.push(stored(&original, &store, "picture").await);
                }
                know(&copy, &hashes[..8]).await;
                assert!(!claim(&copy, &store).await.unwrap());
                assert!(read(&store).await.unwrap().is_none(), "two were stored after the backup");
                know(&copy, &hashes[8..9]).await;
                assert!(!claim(&copy, &store).await.unwrap());
                assert!(read(&store).await.unwrap().is_some(), "one may be a failed upload");
                assert!(!claim(&copy, &store).await.unwrap(), "a second replica, seconds later");
                rested(&copy).await;
                assert!(claim(&copy, &store).await.unwrap());
                assert!(!claim(&original, &store).await.unwrap());
                assert!(!claim(&copy, &store).await.unwrap(), "the original stops the copy");
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn two_servers_that_take_a_store_at_once_both_stop() {
        with_isolated_blobs("blob_owner_race_a", |a| async move {
            with_isolated_blobs("blob_owner_race_b", |b| async move {
                let dir = tempfile::tempdir().unwrap();
                let store = BlobStore::File(dir.path().to_owned());
                assert!(!claim(&a, &store).await.unwrap());
                own(&b, &store).await;
                assert!(!claim(&a, &store).await.unwrap(), "overwritten by the other");
                assert!(!claim(&b, &store).await.unwrap(), "which one is right?");
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn another_server_on_the_same_store_deletes_nothing_from_it() {
        with_isolated_blobs("blob_owner_first", |first| async move {
            with_isolated_blobs("blob_owner_second", |second| async move {
                let dir = tempfile::tempdir().unwrap();
                let store = BlobStore::File(dir.path().to_owned());
                let hash = stored(&first, &store, "picture").await;
                assert!(!claim(&second, &store).await.unwrap());
                assert!(read(&store).await.unwrap().is_none(), "unmarked, but not its own");
                let collects_a_row_of_its_own = async || {
                    know(&second, std::slice::from_ref(&hash)).await;
                    delete_unreferenced_with(&second, &store, &hash).await;
                    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM daemon_blobs")
                        .fetch_one(&second)
                        .await
                        .unwrap();
                    assert_eq!(rows, 0, "the second server forgets its row");
                    assert!(dir.path().join(&hash).exists(), "the first server's object stays");
                };
                collects_a_row_of_its_own().await;

                assert!(!claim(&first, &store).await.unwrap(), "taken, but nothing deleted yet");
                rested(&first).await;
                assert!(claim(&first, &store).await.unwrap(), "an existing store is taken");
                let elsewhere = tempfile::tempdir().unwrap();
                own(&second, &BlobStore::File(elsewhere.path().to_owned())).await;
                assert!(!claim(&second, &store).await.unwrap());
                collects_a_row_of_its_own().await;

                assert!(claim(&first, &store).await.unwrap(), "the owner is not disturbed");
                delete_unreferenced_with(&first, &store, &hash).await;
                assert!(!dir.path().join(&hash).exists(), "the owner still deletes");
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_restored_copy_beside_the_original_stops_deletes_until_a_person_decides() {
        with_isolated_blobs("blob_owner_original", |original| async move {
            with_isolated_blobs("blob_owner_copy", |copy| async move {
                let (_s3, store) = crate::test_s3::FakeS3::start().await;
                assert!(!claim(&original, &store).await.unwrap());
                rested(&original).await;
                assert!(claim(&original, &store).await.unwrap(), "an empty store is taken");
                copy_claims(&original, &copy).await;
                assert!(claim(&original, &store).await.unwrap());
                assert!(claim(&original, &store).await.unwrap());

                assert!(!claim(&copy, &store).await.unwrap(), "its token is outdated");
                assert!(!claim(&original, &store).await.unwrap(), "which one is right?");
                let mut conn = original.acquire().await.unwrap();
                assert!(foreign(&mut conn, &store).await.unwrap());
                drop(conn);

                let marker = read(&store).await.unwrap().unwrap();
                let sql = take(token(&marker).expect("a contested marker names its token"));
                sqlx::query(sqlx::AssertSqlSafe(sql)).execute(&original).await.unwrap();
                assert!(!claim(&original, &store).await.unwrap());
                rested(&original).await;
                assert!(claim(&original, &store).await.unwrap(), "given back by a person");
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_person_may_give_a_store_without_an_owner_to_a_server() {
        with_isolated_blobs("blob_owner_given", |pool| async move {
            let dir = tempfile::tempdir().unwrap();
            let store = BlobStore::File(dir.path().to_owned());
            std::fs::write(dir.path().join("a".repeat(64)), b"unknown").unwrap();
            assert!(!claim(&pool, &store).await.unwrap());
            assert!(read(&store).await.unwrap().is_none());

            sqlx::query(sqlx::AssertSqlSafe(take(UNMARKED))).execute(&pool).await.unwrap();
            assert!(!claim(&pool, &store).await.unwrap());
            assert!(read(&store).await.unwrap().is_some());
            rested(&pool).await;
            assert!(claim(&pool, &store).await.unwrap());
            assert!(claim(&pool, &store).await.unwrap(), "and stays with it");
        })
        .await;
    }
}
