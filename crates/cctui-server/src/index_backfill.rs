use std::future::Future;
use std::time::{Duration, Instant};

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};

#[derive(Debug, Clone, Copy)]
pub struct IndexSpec {
    pub name: &'static str,
    pub table: &'static str,
    /// Everything after `ON <schema>.<table>`, as the migration writes it.
    pub tail: &'static str,
    /// Needs the `transcript_search` schema.
    pub search: bool,
}

impl IndexSpec {
    fn create(&self, schema: &str) -> String {
        format!(
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} ON {schema}.{} {}",
            self.name, self.table, self.tail
        )
    }
}

pub const SPECS: [IndexSpec; 7] = [
    IndexSpec {
        name: "idx_stream_events_unread_reply",
        table: "stream_events",
        tail: "(session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND payload->>'role' = 'assistant'
              AND (payload->'meta') IS DISTINCT FROM 'true'::jsonb
              AND btrim(COALESCE(payload->>'text', payload->>'content', '')) <> ''",
        search: false,
    },
    IndexSpec {
        name: "idx_stream_events_unread_boundary",
        table: "stream_events",
        tail: "(session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND (payload->>'role' = 'user'
                   OR (payload->>'role' = 'turn_annotation'
                       AND payload->>'annotation' = 'turn_duration'))",
        search: false,
    },
    IndexSpec {
        name: "idx_search_chunks_junctions",
        table: "search_chunks",
        tail: "USING gin (public.search_junctions(body)) WITH (fastupdate=off)",
        search: true,
    },
    IndexSpec {
        name: "idx_session_blob_links_hash",
        table: "session_blob_links",
        tail: "(hash)",
        search: false,
    },
    IndexSpec {
        name: "idx_session_attachments_hash",
        table: "session_attachments",
        tail: "(hash)",
        search: false,
    },
    IndexSpec {
        name: "idx_daemon_blobs_created_at_hash",
        table: "daemon_blobs",
        tail: "(created_at, hash)",
        search: false,
    },
    IndexSpec {
        name: "idx_session_token_usage_provider_created",
        table: "session_token_usage",
        tail: "(provider_id, created_at)
            WHERE provider_id IS NOT NULL",
        search: false,
    },
];

const LOCK_KEY: i64 = 0x6363_7475_6969_6478;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Busy,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    NoTable,
    Missing,
    Invalid,
    Valid,
}

const RETRY_FIRST: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_mins(15);

pub fn specs(search: bool) -> Vec<IndexSpec> {
    SPECS.into_iter().filter(|spec| search || !spec.search).collect()
}

pub async fn task(pool: PgPool, search: bool) {
    let options = pool.connect_options();
    repair(&options, "public", &specs(search), LOCK_KEY, tokio::time::sleep).await;
}

/// Runs [`run`] until no index of `specs` is missing or invalid, backing off
/// between attempts that were busy, failed, or left an index unbuilt.
async fn repair<S, F>(
    options: &PgConnectOptions,
    schema: &str,
    specs: &[IndexSpec],
    key: i64,
    sleep: S,
) where
    S: FnMut(Duration) -> F,
    F: Future<Output = ()>,
{
    let attempt = || async {
        let mut conn = PgConnection::connect_with(options).await?;
        run(&mut conn, schema, specs, key).await?;
        pending(&mut conn, schema, specs).await.map(|left| !left)
    };
    retry(attempt, sleep).await;
}

async fn retry<A, AF, S, SF>(mut attempt: A, mut sleep: S)
where
    A: FnMut() -> AF,
    AF: Future<Output = Result<bool, sqlx::Error>>,
    S: FnMut(Duration) -> SF,
    SF: Future<Output = ()>,
{
    let mut wait = RETRY_FIRST;
    loop {
        match attempt().await {
            Ok(true) => return,
            Ok(false) => tracing::info!(retry_secs = wait.as_secs(), "indexes still missing"),
            Err(err) => tracing::warn!(%err, retry_secs = wait.as_secs(), "index backfill failed"),
        }
        sleep(wait).await;
        wait = (wait * 2).min(RETRY_MAX);
    }
}

async fn pending(
    conn: &mut PgConnection,
    schema: &str,
    specs: &[IndexSpec],
) -> Result<bool, sqlx::Error> {
    for spec in specs {
        if matches!(state(conn, schema, spec).await?, State::Missing | State::Invalid) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Builds each missing or invalid index of `specs` unless another connection
/// holds `key`. The try-lock never waits, so no snapshot sits behind a
/// concurrent build.
pub async fn run(
    conn: &mut PgConnection,
    schema: &str,
    specs: &[IndexSpec],
    key: i64,
) -> Result<Outcome, sqlx::Error> {
    if !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
        .bind(key)
        .fetch_one(&mut *conn)
        .await?
    {
        tracing::info!("index backfill skipped: another replica is building");
        return Ok(Outcome::Busy);
    }
    let built = build_all(conn, schema, specs).await;
    let unlocked = sqlx::query("SELECT pg_advisory_unlock($1)").bind(key).execute(&mut *conn).await;
    built?;
    unlocked?;
    Ok(Outcome::Done)
}

async fn build_all(
    conn: &mut PgConnection,
    schema: &str,
    specs: &[IndexSpec],
) -> Result<(), sqlx::Error> {
    sqlx::query("SET statement_timeout = 0").execute(&mut *conn).await?;
    sqlx::query("SET lock_timeout = 0").execute(&mut *conn).await?;
    for spec in specs {
        match state(conn, schema, spec).await? {
            State::NoTable | State::Valid => continue,
            State::Invalid => {
                tracing::warn!(index = spec.name, "dropping an invalid index to rebuild it");
                drop_index(conn, schema, spec).await?;
            }
            State::Missing => {}
        }
        build(conn, schema, spec).await?;
    }
    Ok(())
}

async fn build(conn: &mut PgConnection, schema: &str, spec: &IndexSpec) -> Result<(), sqlx::Error> {
    tracing::info!(index = spec.name, "index backfill started");
    let started = Instant::now();
    let created = sqlx::query(AssertSqlSafe(spec.create(schema))).execute(&mut *conn).await;
    let secs = started.elapsed().as_secs();
    match created {
        Ok(_) if state(conn, schema, spec).await? == State::Valid => {
            tracing::info!(index = spec.name, secs, "index backfill built");
            Ok(())
        }
        result => {
            let err = result.err().map_or_else(|| "left invalid".to_owned(), |e| e.to_string());
            tracing::error!(index = spec.name, secs, %err, "index build failed");
            if state(conn, schema, spec).await? == State::Invalid {
                drop_index(conn, schema, spec).await?;
            }
            Ok(())
        }
    }
}

async fn drop_index(
    conn: &mut PgConnection,
    schema: &str,
    spec: &IndexSpec,
) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!("DROP INDEX CONCURRENTLY IF EXISTS {schema}.{}", spec.name)))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn state(
    conn: &mut PgConnection,
    schema: &str,
    spec: &IndexSpec,
) -> Result<State, sqlx::Error> {
    let (table, valid): (bool, Option<bool>) = sqlx::query_as(
        "SELECT to_regclass(format('%I.%I', $1::text, $2::text)) IS NOT NULL, \
                (SELECT i.indisvalid AND i.indisready FROM pg_index i \
                   JOIN pg_class c ON c.oid = i.indexrelid \
                   JOIN pg_namespace n ON n.oid = c.relnamespace \
                  WHERE n.nspname = $1 AND c.relname = $3)",
    )
    .bind(schema)
    .bind(spec.table)
    .bind(spec.name)
    .fetch_one(&mut *conn)
    .await?;
    Ok(match (table, valid) {
        (false, _) => State::NoTable,
        (true, None) => State::Missing,
        (true, Some(false)) => State::Invalid,
        (true, Some(true)) => State::Valid,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    use super::*;
    use crate::routes::gateway::test_db_url;

    fn normalize(sql: &str) -> String {
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn index_definitions_match_the_migrations() {
        let unread = normalize(include_str!("../schema/0039_unread_turn_indexes.sql"));
        let search = normalize(include_str!(
            "../../cctui-server-search/schema/search/0003_phrase_junction_index.sql"
        ));
        let blob_refs = normalize(include_str!("../schema/0045_blob_reference_hash_indexes.sql"));
        let blob_order = normalize(include_str!("../schema/0051_blob_sweep_order_index.sql"));
        let usage = normalize(include_str!(
            "../../cctui-server-kernel/schema/core/0026_usage_provider.sql"
        ));
        for spec in SPECS {
            let definition =
                normalize(&format!("{} ON public.{} {}", spec.name, spec.table, spec.tail));
            let migration = match spec.table {
                "search_chunks" => &search,
                "stream_events" => &unread,
                "daemon_blobs" => &blob_order,
                "session_token_usage" => &usage,
                _ => &blob_refs,
            };
            assert!(migration.contains(&definition), "{} drifted from its migration", spec.name);
            assert!(spec.create("public").starts_with("CREATE INDEX CONCURRENTLY IF NOT EXISTS "));
        }
    }

    struct Scratch {
        url: String,
        schema: String,
        key: i64,
    }

    impl Scratch {
        async fn new(test: &str) -> Option<Self> {
            let url = test_db_url(test)?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            let scratch = Self {
                url,
                schema: format!("index_backfill_{}", &id[..12]),
                key: i64::from_str_radix(&id[..15], 16).expect("hex"),
            };
            let mut conn = scratch.connect().await;
            let s = &scratch.schema;
            sqlx::raw_sql(AssertSqlSafe(format!(
                "CREATE SCHEMA {s}; \
                 CREATE TABLE {s}.stream_events (LIKE public.stream_events INCLUDING DEFAULTS);"
            )))
            .execute(&mut conn)
            .await
            .expect("scratch schema");
            Some(scratch)
        }

        async fn connect(&self) -> PgConnection {
            PgConnection::connect(&self.url).await.expect("connect test db")
        }

        async fn index(&self, name: &str) -> Option<(bool, bool, String)> {
            sqlx::query_as(
                "SELECT i.indisvalid, i.indisunique, pg_get_indexdef(i.indexrelid) FROM pg_index i \
                   JOIN pg_class c ON c.oid = i.indexrelid \
                   JOIN pg_namespace n ON n.oid = c.relnamespace \
                  WHERE n.nspname = $1 AND c.relname = $2",
            )
            .bind(&self.schema)
            .bind(name)
            .fetch_optional(&mut self.connect().await)
            .await
            .expect("index lookup")
        }

        async fn drop(self) {
            sqlx::query(AssertSqlSafe(format!("DROP SCHEMA {} CASCADE", self.schema)))
                .execute(&mut self.connect().await)
                .await
                .expect("drop scratch schema");
        }
    }

    #[tokio::test]
    async fn missing_unread_indexes_are_built_concurrently() {
        let Some(db) = Scratch::new("missing_unread_indexes_are_built_concurrently").await else {
            return;
        };
        let mut conn = db.connect().await;
        assert_eq!(run(&mut conn, &db.schema, &SPECS, db.key).await.unwrap(), Outcome::Done);
        for name in ["idx_stream_events_unread_reply", "idx_stream_events_unread_boundary"] {
            let (valid, _, def) = db.index(name).await.expect("index built");
            assert!(valid, "{name} is valid");
            assert!(def.contains("(session_id, created_at DESC, id DESC) WHERE"), "{def}");
        }
        assert!(
            db.index("idx_search_chunks_junctions").await.is_none(),
            "no search_chunks table, no junction index"
        );
        assert_eq!(run(&mut conn, &db.schema, &SPECS, db.key).await.unwrap(), Outcome::Done);
        db.drop().await;
    }

    #[tokio::test]
    async fn search_indexes_are_left_alone_when_transcript_search_is_off() {
        let Some(db) =
            Scratch::new("search_indexes_are_left_alone_when_transcript_search_is_off").await
        else {
            return;
        };
        sqlx::raw_sql(AssertSqlSafe(format!(
            "CREATE TABLE {}.search_chunks (LIKE public.search_chunks INCLUDING DEFAULTS)",
            db.schema
        )))
        .execute(&mut db.connect().await)
        .await
        .expect("scratch search_chunks");
        let options: PgConnectOptions = db.url.parse().expect("test db url");
        repair(&options, &db.schema, &specs(false), db.key, |_| async {
            panic!("search off leaves nothing pending")
        })
        .await;
        assert!(db.index("idx_stream_events_unread_reply").await.is_some_and(|(v, ..)| v));
        assert!(db.index("idx_search_chunks_junctions").await.is_none());
        db.drop().await;
    }

    #[tokio::test]
    async fn an_invalid_index_is_dropped_and_rebuilt() {
        let Some(db) = Scratch::new("an_invalid_index_is_dropped_and_rebuilt").await else {
            return;
        };
        let mut conn = db.connect().await;
        let s = &db.schema;
        let dup = "'00000000-0000-0000-0000-000000000001'";
        sqlx::raw_sql(AssertSqlSafe(format!(
            "INSERT INTO {s}.stream_events (session_id, event_type, payload) VALUES \
             ({dup}, 'message', '{{}}'), ({dup}, 'message', '{{}}')"
        )))
        .execute(&mut conn)
        .await
        .expect("seed duplicates");
        let failed = sqlx::query(AssertSqlSafe(format!(
            "CREATE UNIQUE INDEX CONCURRENTLY idx_stream_events_unread_reply \
             ON {s}.stream_events (session_id)"
        )))
        .execute(&mut conn)
        .await;
        assert!(failed.is_err(), "the duplicate rows fail the unique build");
        let (valid, unique, _) = db.index("idx_stream_events_unread_reply").await.expect("left");
        assert!(!valid && unique, "a failed concurrent build leaves an invalid index");

        assert_eq!(run(&mut conn, s, &SPECS, db.key).await.unwrap(), Outcome::Done);
        let (valid, unique, def) =
            db.index("idx_stream_events_unread_reply").await.expect("rebuilt");
        assert!(valid && !unique, "{def}");
        assert!(def.contains("created_at DESC"), "{def}");
        db.drop().await;
    }

    #[tokio::test]
    async fn the_backfill_retries_busy_and_failed_attempts_with_capped_backoff() {
        let script = RefCell::new(VecDeque::from([
            Ok(false),
            Err(sqlx::Error::PoolTimedOut),
            Ok(false),
            Ok(false),
            Ok(false),
            Ok(false),
            Ok(true),
        ]));
        let slept = RefCell::new(Vec::new());
        retry(
            || {
                let next = script.borrow_mut().pop_front().expect("no attempt after success");
                async move { next }
            },
            |d| {
                slept.borrow_mut().push(d);
                async {}
            },
        )
        .await;
        assert!(script.borrow().is_empty());
        let secs: Vec<u64> = slept.borrow().iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [30, 60, 120, 240, 480, 900]);
    }

    #[tokio::test]
    async fn a_busy_replica_builds_the_indexes_once_the_holder_lets_go() {
        let Some(db) =
            Scratch::new("a_busy_replica_builds_the_indexes_once_the_holder_lets_go").await
        else {
            return;
        };
        let mut holder = db.connect().await;
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                .bind(db.key)
                .fetch_one(&mut holder)
                .await
                .unwrap()
        );
        let options: PgConnectOptions = db.url.parse().expect("test db url");
        let holder = RefCell::new(Some(holder));
        let slept = Cell::new(0u32);
        repair(&options, &db.schema, &SPECS, db.key, |_| {
            slept.set(slept.get() + 1);
            assert!(slept.get() < 200, "the loop never stopped");
            let held = holder.borrow_mut().take();
            async move {
                match held {
                    Some(conn) => conn.close().await.expect("release the lock"),
                    None => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await;
        assert!(slept.get() >= 1, "the busy attempt was retried");
        for name in ["idx_stream_events_unread_reply", "idx_stream_events_unread_boundary"] {
            assert!(db.index(name).await.is_some_and(|(v, ..)| v), "{name} is valid");
        }
        repair(&options, &db.schema, &SPECS, db.key, |_| async {
            panic!("nothing is left to build")
        })
        .await;
        db.drop().await;
    }

    #[tokio::test]
    async fn a_second_replica_skips_while_one_builds() {
        let Some(db) = Scratch::new("a_second_replica_skips_while_one_builds").await else {
            return;
        };
        let mut builder = db.connect().await;
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                .bind(db.key)
                .fetch_one(&mut builder)
                .await
                .unwrap()
        );
        let mut replica = db.connect().await;
        assert_eq!(run(&mut replica, &db.schema, &SPECS, db.key).await.unwrap(), Outcome::Busy);
        assert!(db.index("idx_stream_events_unread_reply").await.is_none());

        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(db.key)
            .execute(&mut builder)
            .await
            .unwrap();
        assert_eq!(run(&mut replica, &db.schema, &SPECS, db.key).await.unwrap(), Outcome::Done);
        assert!(db.index("idx_stream_events_unread_reply").await.is_some_and(|(v, ..)| v));
        db.drop().await;
    }
}
