use super::*;
use crate::test_db::with_isolated_blobs;
use crate::test_s3::FakeS3;

const MB: usize = 1024 * 1024;
const MB_CAP: i64 = 1024 * 1024;

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn payload(len: usize) -> Vec<u8> {
    let seed = Uuid::new_v4();
    let mut out: Vec<u8> = seed.as_bytes().iter().copied().cycle().take(len).collect();
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = byte.wrapping_add((i / 16 % 251) as u8);
    }
    out
}

type Body = Vec<Result<Vec<u8>, String>>;

fn pieces(bytes: &[u8]) -> Body {
    bytes.chunks(64 * 1024).map(|c| Ok(c.to_vec())).collect()
}

fn announced(user_id: Uuid, size: usize) -> Announced {
    Announced {
        user_id,
        name: "film.bin".to_owned(),
        size: size as u64,
        content_type: None,
        unused_cap: 10 * 1024 * MB_CAP,
    }
}

struct Bench {
    pool: sqlx::PgPool,
    store: &'static BlobStore,
    user: Uuid,
}

impl Bench {
    async fn part(&self, id: Uuid, part: u32, size: usize, body: Body) -> Result<(), UploadError> {
        let sent = Sent { user_id: self.user, upload: id, part, size: size as u64, sha256: None };
        take_part_with(&self.pool, self.store, &sent, futures_util::stream::iter(body)).await
    }

    async fn begin(&self, size: usize) -> Uuid {
        begin_with(&self.pool, self.store, &announced(self.user, size)).await.unwrap()
    }

    async fn finish(&self, id: Uuid) -> Result<String, UploadError> {
        finish_with(&self.pool, self.store, self.user, id).await
    }

    /// All of it, the last part first.
    async fn upload(&self, bytes: &[u8]) -> String {
        let id = self.begin(bytes.len()).await;
        let parts: Vec<_> = (1..).zip(bytes.chunks(PART_BYTES as usize)).collect();
        for (n, part) in parts.into_iter().rev() {
            self.part(id, n, part.len(), pieces(part)).await.unwrap();
        }
        self.finish(id).await.unwrap()
    }

    async fn rows(&self) -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM file_uploads), (SELECT count(*) FROM file_upload_parts), \
             (SELECT count(*) FROM daemon_blobs)",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

fn leaked(store: BlobStore) -> &'static BlobStore {
    Box::leak(Box::new(store))
}

struct Seed {
    user: Uuid,
    machine: Uuid,
}

async fn seed(pool: &sqlx::PgPool) -> Seed {
    let seed = Seed { user: Uuid::new_v4(), machine: Uuid::new_v4() };
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $2)")
        .bind(seed.user)
        .bind(format!("files-{}", seed.user))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(seed.machine)
        .bind(seed.user)
        .bind(format!("files-{}", seed.machine))
        .execute(pool)
        .await
        .unwrap();
    seed
}

async fn session(pool: &sqlx::PgPool, on: &Seed, status: &str) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
         VALUES ($1, $2, $3, $4, '/w', $5)",
    )
    .bind(&id)
    .bind(on.machine.to_string())
    .bind(on.machine)
    .bind(on.user)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn attach(pool: &sqlx::PgPool, session: &str, hash: &str) {
    sqlx::query(
        "INSERT INTO session_attachments (session_id, name, hash, size) VALUES ($1, 'f', $2, 1)",
    )
    .bind(session)
    .bind(hash)
    .execute(pool)
    .await
    .unwrap();
}

async fn forget(pool: &sqlx::PgPool, seeds: &[&Seed]) {
    for seed in seeds {
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(seed.user).execute(pool).await.unwrap();
        }
    }
}

async fn read_back(store: &BlobStore, hash: &str) -> Vec<u8> {
    let mut opened = store.open(hash).await.unwrap();
    let mut out = Vec::new();
    while let Some(chunk) = opened.chunk().await.unwrap() {
        out.extend_from_slice(&chunk);
    }
    out
}

async fn stored_rows(pool: &sqlx::PgPool, hash: &str) -> Vec<(i64, i32, bool)> {
    sqlx::query_as("SELECT byte_len, length(bytes), file_stored FROM daemon_blobs WHERE hash = $1")
        .bind(hash)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Every store takes a file in parts of any order, keeps none of it in the
/// database, and leaves nothing beside the blob.
#[tokio::test]
async fn a_file_in_parts_comes_back_whole_from_either_store() {
    with_isolated_blobs("files_parts_whole", |pool| async move {
        let who = seed(&pool).await;
        let dir = tempfile::tempdir().unwrap();
        let (fake, s3) = FakeS3::start().await;
        for store in [leaked(s3), leaked(BlobStore::File(dir.path().to_path_buf()))] {
            let bench = Bench { pool: pool.clone(), store, user: who.user };
            let bytes = payload(33 * MB + 7);
            let hash = bench.upload(&bytes).await;
            assert_eq!(hash, sha(&bytes));
            assert_eq!(
                stored_rows(&pool, &hash).await,
                [(i64::try_from(bytes.len()).unwrap(), 0, true)]
            );
            assert!(read_back(store, &hash).await == bytes, "the same bytes come back");
        }
        assert_eq!((fake.count(), fake.unfinished()), (1, 0), "only the blob is in the bucket");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "and in the directory");
        forget(&pool, &[&who]).await;
    })
    .await;
}

#[tokio::test]
async fn a_part_that_breaks_is_sent_again_and_the_others_are_not() {
    with_isolated_blobs("files_part_again", |pool| async move {
        let who = seed(&pool).await;
        let (_fake, s3) = FakeS3::start().await;
        let bench = Bench { pool: pool.clone(), store: leaked(s3), user: who.user };
        let bytes = payload(PART_BYTES as usize + MB);
        let (first, second) = bytes.split_at(PART_BYTES as usize);
        let id = bench.begin(bytes.len()).await;

        let mut cut = pieces(first);
        cut.truncate(8);
        cut.push(Err("connection reset".to_owned()));
        let broken = bench.part(id, 1, first.len(), cut).await;
        assert!(matches!(broken, Err(UploadError::Broken(_))), "{broken:?}");
        let short = bench.part(id, 2, MB - 1, pieces(second)).await;
        assert!(matches!(short, Err(UploadError::Broken(_))), "{short:?}");
        let beyond = bench.part(id, 3, 1, pieces(b"x")).await;
        assert!(matches!(beyond, Err(UploadError::Broken(_))), "{beyond:?}");
        let damaged = Sent {
            user_id: who.user,
            upload: id,
            part: 2,
            size: MB as u64,
            sha256: Some(sha(b"something else")),
        };
        let body = futures_util::stream::iter(pieces(second));
        let damaged = take_part_with(&pool, bench.store, &damaged, body).await;
        assert!(matches!(damaged, Err(UploadError::Broken(_))), "{damaged:?}");

        bench.part(id, 2, MB, pieces(second)).await.unwrap();
        assert!(matches!(bench.finish(id).await, Err(UploadError::Incomplete)));
        let seen = progress(&pool, who.user, id).await.unwrap();
        assert_eq!((seen.received, seen.hash), (vec![2], None), "one part is missing");
        bench.part(id, 1, first.len(), pieces(first)).await.unwrap();
        let hash = bench.finish(id).await.unwrap();
        assert_eq!(hash, sha(&bytes));
        assert_eq!(bench.finish(id).await.unwrap(), hash, "asked again, the same");
        assert_eq!(progress(&pool, who.user, id).await.unwrap().hash, Some(hash));
        forget(&pool, &[&who]).await;
    })
    .await;
}

/// A repeat that arrives damaged lies where the good part was, so that part is
/// missing again. What gets past that is found when the file is read back.
#[tokio::test]
async fn a_damaged_repeat_never_ends_up_in_the_file() {
    with_isolated_blobs("files_damaged_repeat", |pool| async move {
        let who = seed(&pool).await;
        let dir = tempfile::tempdir().unwrap();
        let store = leaked(BlobStore::File(dir.path().to_path_buf()));
        let bench = Bench { pool: pool.clone(), store, user: who.user };
        let bytes = payload(PART_BYTES as usize + MB);
        let (first, second) = bytes.split_at(PART_BYTES as usize);
        let send_all = async || {
            let id = bench.begin(bytes.len()).await;
            bench.part(id, 1, first.len(), pieces(first)).await.unwrap();
            bench.part(id, 2, MB, pieces(second)).await.unwrap();
            id
        };
        let id = send_all().await;
        let sent = Sent {
            user_id: who.user,
            upload: id,
            part: 2,
            size: MB as u64,
            sha256: Some(sha(second)),
        };
        let other = futures_util::stream::iter(pieces(&payload(MB)));
        let damaged = take_part_with(&pool, store, &sent, other).await;
        assert!(matches!(damaged, Err(UploadError::Broken(_))), "{damaged:?}");
        assert!(matches!(bench.finish(id).await, Err(UploadError::Incomplete)));
        bench.part(id, 2, MB, pieces(second)).await.unwrap();
        assert_eq!(bench.finish(id).await.unwrap(), sha(&bytes));

        let id = send_all().await;
        let parked = dir.path().join(store.parked_name(id));
        let mut on_disk = std::fs::read(&parked).unwrap();
        on_disk[7] ^= 1;
        std::fs::write(&parked, on_disk).unwrap();
        assert!(matches!(bench.finish(id).await, Err(UploadError::Gone)));
        assert!(!parked.exists(), "and it does not stay");
        forget(&pool, &[&who]).await;
    })
    .await;
}

/// A server that stopped after it assembled the parts and before it wrote the
/// row is asked again.
#[tokio::test]
async fn finishing_goes_on_where_a_stopped_server_left_it() {
    with_isolated_blobs("files_finish_again", |pool| async move {
        let who = seed(&pool).await;
        let (fake, s3) = FakeS3::start().await;
        let bench = Bench { pool: pool.clone(), store: leaked(s3), user: who.user };
        let bytes = payload(MB);
        let id = bench.begin(MB).await;
        bench.part(id, 1, MB, pieces(&bytes)).await.unwrap();
        let store_id: String =
            sqlx::query_scalar("SELECT store_id FROM file_uploads").fetch_one(&pool).await.unwrap();
        let tags: Vec<String> =
            sqlx::query_scalar("SELECT tag FROM file_upload_parts").fetch_all(&pool).await.unwrap();
        let parked = Parked { name: bench.store.parked_name(id), store_id };
        bench.store.assemble(&parked, &[(1, tags[0].clone())], MB as u64).await.unwrap();
        assert_eq!(bench.finish(id).await.unwrap(), sha(&bytes));
        assert_eq!((fake.count(), fake.unfinished()), (1, 0));
        forget(&pool, &[&who]).await;
    })
    .await;
}

/// The file has its last name already, and the database never heard of it.
#[tokio::test]
async fn an_upload_whose_commit_failed_is_finished_by_the_next_try() {
    with_isolated_blobs("files_commit_failed", |pool| async move {
        let who = seed(&pool).await;
        let dir = tempfile::tempdir().unwrap();
        let store = leaked(BlobStore::File(dir.path().to_path_buf()));
        let bench = Bench { pool: pool.clone(), store, user: who.user };
        let bytes = payload(MB);
        let id = bench.begin(MB).await;
        bench.part(id, 1, MB, pieces(&bytes)).await.unwrap();
        for sql in [
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'the commit fails'; END $$",
            "CREATE CONSTRAINT TRIGGER refuse AFTER UPDATE ON file_uploads \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.hash IS NOT NULL) \
             EXECUTE FUNCTION refuse()",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        assert!(bench.finish(id).await.is_err());
        sqlx::query("DROP TRIGGER refuse ON file_uploads").execute(&pool).await.unwrap();
        assert_eq!(bench.finish(id).await.unwrap(), sha(&bytes));
        assert_eq!(read_back(store, &sha(&bytes)).await, bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "only the file stays");
        sqlx::query("DROP FUNCTION refuse()").execute(&pool).await.unwrap();
        forget(&pool, &[&who]).await;
    })
    .await;
}

/// Cancelled in the middle, cancelled when finished, forgotten in the middle,
/// forgotten when finished, and parts whose row is gone: nothing stays.
#[tokio::test]
async fn nothing_stays_of_an_upload_that_was_given_up() {
    with_isolated_blobs("files_nothing_stays", |pool| async move {
        let who = seed(&pool).await;
        let dir = tempfile::tempdir().unwrap();
        let (fake, s3) = FakeS3::start().await;
        let in_dir = || std::fs::read_dir(dir.path()).unwrap().count();
        let life = std::time::Duration::ZERO;
        for store in [leaked(s3), leaked(BlobStore::File(dir.path().to_path_buf()))] {
            crate::blob_owner::own(&pool, store).await;
            let bench = Bench { pool: pool.clone(), store, user: who.user };
            let half = async || {
                let id = bench.begin(PART_BYTES as usize + 1).await;
                let part = payload(PART_BYTES as usize);
                bench.part(id, 1, part.len(), pieces(&part)).await.unwrap();
                id
            };
            let left = async || (bench.rows().await, fake.count() + fake.unfinished() + in_dir());
            let nothing = left().await;
            assert_eq!(nothing.0, (0, 0, 0));

            let id = half().await;
            cancel_with(&pool, store, who.user, id).await.unwrap();
            assert_eq!(left().await, nothing, "cancelled in the middle");
            let late = bench.part(id, 2, 1, pieces(b"x")).await;
            assert!(matches!(late, Err(UploadError::Gone)), "{late:?}");
            cancel_with(&pool, store, who.user, id).await.expect("twice is fine");

            bench.upload(&payload(MB)).await;
            let id: Uuid =
                sqlx::query_scalar("SELECT id FROM file_uploads").fetch_one(&pool).await.unwrap();
            cancel_with(&pool, store, who.user, id).await.unwrap();
            assert_eq!(left().await, nothing, "cancelled when it was whole");

            half().await;
            assert_eq!(sweep(&pool, store, blob_store::UPLOAD_LIFE, true).await, 0, "too young");
            assert_eq!(bench.rows().await.0, 1);
            assert_eq!(sweep(&pool, store, life, true).await, 1);
            assert_eq!(left().await, nothing, "forgotten in the middle");

            let hash = bench.upload(&payload(MB)).await;
            sweep(&pool, store, life, true).await;
            blob_store::delete_unreferenced_with(&pool, store, &hash).await;
            assert_eq!(left().await, nothing, "forgotten when it was whole");
        }
        let bench =
            Bench { pool: pool.clone(), store: leaked(FakeS3::start().await.1), user: who.user };
        bench.begin(MB).await;
        sqlx::query("DELETE FROM file_uploads").execute(&pool).await.unwrap();
        assert_eq!(
            sweep(&pool, bench.store, life, false).await,
            0,
            "not in another server's store"
        );
        assert_eq!(sweep(&pool, bench.store, life, true).await, 1, "parts without a row");
        assert!(bench.store.unfinished().await.unwrap().is_empty());
        forget(&pool, &[&who]).await;
    })
    .await;
}

#[tokio::test]
async fn a_file_in_use_survives_the_cancelling_of_its_upload() {
    with_isolated_blobs("files_in_use_survive", |pool| async move {
        let (who, other) = (seed(&pool).await, seed(&pool).await);
        let (_fake, s3) = FakeS3::start().await;
        let bench = Bench { pool: pool.clone(), store: leaked(s3), user: who.user };
        let hash = bench.upload(&payload(MB)).await;
        let id: Uuid =
            sqlx::query_scalar("SELECT id FROM file_uploads").fetch_one(&pool).await.unwrap();
        cancel_with(&pool, bench.store, other.user, id).await.unwrap();
        assert_eq!(bench.rows().await.0, 1, "somebody else cancels nothing");
        assert!(matches!(progress(&pool, other.user, id).await, Err(UploadError::Gone)));
        let used = session(&pool, &who, "active").await;
        attach(&pool, &used, &hash).await;
        cancel_with(&pool, bench.store, who.user, id).await.unwrap();
        assert_eq!(bench.rows().await, (0, 0, 1), "a message has the file");
        forget(&pool, &[&who, &other]).await;
    })
    .await;
}

#[tokio::test]
async fn unused_files_past_the_cap_are_refused_before_a_byte_is_taken() {
    with_isolated_blobs("files_unused_cap", |pool| async move {
        let who = seed(&pool).await;
        let (fake, s3) = FakeS3::start().await;
        let bench = Bench { pool: pool.clone(), store: leaked(s3), user: who.user };
        let capped = |len| Announced { unused_cap: MB_CAP, ..announced(who.user, len) };
        let id = begin_with(&pool, bench.store, &capped(MB)).await.unwrap();
        let refused = begin_with(&pool, bench.store, &capped(1)).await;
        assert!(matches!(refused, Err(UploadError::Quota)), "an open upload counts: {refused:?}");
        assert_eq!(fake.unfinished(), 1);
        bench.part(id, 1, MB, pieces(&payload(MB))).await.unwrap();
        let hash = bench.finish(id).await.unwrap();
        let refused = begin_with(&pool, bench.store, &capped(1)).await;
        assert!(matches!(refused, Err(UploadError::Quota)), "so does an unused file: {refused:?}");
        let used = session(&pool, &who, "active").await;
        attach(&pool, &used, &hash).await;
        begin_with(&pool, bench.store, &capped(1)).await.expect("a used file does not");
        forget(&pool, &[&who]).await;
    })
    .await;
}

/// Two people upload the same file, so there is one blob. Each machine gets it
/// through its own session only.
#[tokio::test]
async fn a_machine_gets_a_file_only_through_a_session_of_its_own() {
    with_isolated_blobs("files_machine_rights", |pool| async move {
        let (a, b) = (seed(&pool).await, seed(&pool).await);
        let dir = tempfile::tempdir().unwrap();
        let store = leaked(BlobStore::File(dir.path().to_path_buf()));
        let bytes = payload(MB);
        let hash = Bench { pool: pool.clone(), store, user: a.user }.upload(&bytes).await;
        let again = Bench { pool: pool.clone(), store, user: b.user }.upload(&bytes).await;
        assert_eq!(hash, again);
        let (of_a, of_b) = (session(&pool, &a, "active").await, session(&pool, &b, "active").await);
        let other_of_a = session(&pool, &a, "active").await;
        let draft_of_a = session(&pool, &a, "draft").await;
        for with_file in [&of_a, &draft_of_a] {
            attach(&pool, with_file, &hash).await;
        }
        let may = |machine: Uuid, session: &str| {
            let (pool, session, hash) = (pool.clone(), session.to_owned(), hash.clone());
            async move { machine_file(&pool, machine, &session, &hash).await.unwrap().is_some() }
        };
        assert!(may(a.machine, &of_a).await, "its own session, which has the file");
        assert!(!may(b.machine, &of_a).await, "a session of another machine");
        assert!(!may(b.machine, &of_b).await, "its own session, which does not have the file");
        assert!(!may(a.machine, &other_of_a).await, "nor by the hash of a neighbour's file");
        assert!(!may(a.machine, &draft_of_a).await, "a draft runs nowhere yet");
        attach(&pool, &of_b, &hash).await;
        assert!(may(b.machine, &of_b).await);
        assert!(!may(a.machine, &of_b).await);

        let launch = Uuid::new_v4().to_string();
        attach(&pool, &launch, &hash).await;
        assert!(!may(a.machine, &launch).await, "no launch of that name");
        sqlx::query(
            "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir, state) \
             VALUES ($1, $2, $3, $4, $4, 'claude-code', '/w', 'prepared')",
        )
        .bind(Uuid::new_v4())
        .bind(&launch)
        .bind(a.machine)
        .bind(a.user)
        .execute(&pool)
        .await
        .unwrap();
        assert!(may(a.machine, &launch).await, "a launch on this machine, not registered yet");
        assert!(!may(b.machine, &launch).await);
        sqlx::query("DELETE FROM machine_launches WHERE session_id = $1")
            .bind(&launch)
            .execute(&pool)
            .await
            .unwrap();
        forget(&pool, &[&a, &b]).await;
    })
    .await;
}
