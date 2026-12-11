use std::time::Instant;

use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};

#[derive(Debug, Clone, Copy)]
pub struct IndexSpec {
    pub name: &'static str,
    pub table: &'static str,
    /// Everything after `ON <schema>.<table>`, as the migration writes it.
    pub tail: &'static str,
}

impl IndexSpec {
    fn create(&self, schema: &str) -> String {
        format!(
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} ON {schema}.{} {}",
            self.name, self.table, self.tail
        )
    }
}

pub const SPECS: [IndexSpec; 3] = [
    IndexSpec {
        name: "idx_stream_events_unread_reply",
        table: "stream_events",
        tail: "(session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND payload->>'role' = 'assistant'
              AND (payload->'meta') IS DISTINCT FROM 'true'::jsonb
              AND btrim(COALESCE(payload->>'text', payload->>'content', '')) <> ''",
    },
    IndexSpec {
        name: "idx_stream_events_unread_boundary",
        table: "stream_events",
        tail: "(session_id, created_at DESC, id DESC)
            WHERE event_type = 'message'
              AND (payload->>'role' = 'user'
                   OR (payload->>'role' = 'turn_annotation'
                       AND payload->>'annotation' = 'turn_duration'))",
    },
    IndexSpec {
        name: "idx_search_chunks_junctions",
        table: "search_chunks",
        tail: "USING gin (public.search_junctions(body)) WITH (fastupdate=off)",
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

pub async fn task(pool: PgPool) {
    let options = pool.connect_options();
    let result = async {
        let mut conn = PgConnection::connect_with(&options).await?;
        run(&mut conn, "public", &SPECS, LOCK_KEY).await
    }
    .await;
    if let Err(err) = result {
        tracing::warn!(%err, "index backfill could not run; next start retries");
    }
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
            tracing::error!(index = spec.name, secs, %err, "index backfill failed; next start retries");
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
        for spec in SPECS {
            let definition =
                normalize(&format!("{} ON public.{} {}", spec.name, spec.table, spec.tail));
            let migration = if spec.table == "search_chunks" { &search } else { &unread };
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
