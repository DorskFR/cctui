//! Releases before the `cctui-server/<version>` `application_name` label set
//! none, so an unlabelled client connection of the same role on the same
//! database may be an older server: it holds migrations for a bounded grace.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use cctui_server_kernel::schema::{self as schema, Compat, Migration, Origin};
use sqlx::PgPool;

pub const OVERRIDE_ENV: &str = "CCTUI_MIGRATE_WITH_OLD_SERVERS";
pub const GRACE_ENV: &str = "CCTUI_MIGRATE_UNLABELLED_GRACE_SECS";
const UNLABELLED_GRACE_SECS: u64 = 180;
const LABEL_PREFIX: &str = "cctui-server/";
const POLL: Duration = Duration::from_secs(2);
const LOG_EVERY: Duration = Duration::from_secs(30);
const LISTED_PEERS: usize = 5;

#[must_use]
pub fn application_name() -> String {
    format!("{LABEL_PREFIX}{}", env!("CARGO_PKG_VERSION"))
}

/// A package stream this binary knows: its latest version and the breaking ones.
#[derive(Debug, Clone)]
pub struct Stream {
    pub package: &'static str,
    pub latest: i64,
    pub breaking: Vec<i64>,
}

impl Stream {
    fn of(package: &'static str, migrations: &[Migration], compat: &[(i64, Compat)]) -> Self {
        Self {
            package,
            latest: migrations.last().map_or(0, |m| m.version),
            breaking: schema::breaking(compat).collect(),
        }
    }
}

/// The migrations this binary knows, per stream.
#[derive(Debug, Clone)]
pub struct Known {
    pub legacy: Vec<i64>,
    pub packages: Vec<Stream>,
}

impl Known {
    #[must_use]
    pub fn for_server(legacy: Vec<i64>, search: bool) -> Self {
        let mut packages = vec![
            Stream::of("core", schema::core::MIGRATIONS, schema::core::COMPAT),
            Stream::of("workspace", crate::schema::MIGRATIONS, crate::schema::COMPAT),
        ];
        if search {
            packages.push(Stream::of(
                cctui_server_search::schema::SEARCH_PACKAGE,
                cctui_server_search::schema::SEARCH,
                cctui_server_search::schema::SEARCH_COMPAT,
            ));
        }
        Self { legacy, packages }
    }
}

/// A stream this binary would migrate; `breaking` when an older server
/// still running fails once it is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub stream: String,
    pub breaking: bool,
}

impl Pending {
    const fn breaking(stream: String) -> Self {
        Self { stream, breaking: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Peer {
    pub pid: i32,
    pub application_name: String,
    pub client: String,
    pub since: String,
}

impl Peer {
    fn describe(&self) -> String {
        let who = if self.application_name.is_empty() {
            "unlabelled (a release without connection labels)"
        } else {
            &self.application_name
        };
        format!("pid {} {who} from {} since {}", self.pid, self.client, self.since)
    }
}

#[derive(Debug)]
pub struct Blocked {
    pub pending: Vec<String>,
    pub peers: Vec<Peer>,
}

impl Blocked {
    fn labelled(&self) -> bool {
        self.peers.iter().any(|p| !p.application_name.is_empty())
    }

    fn peer_list(&self) -> String {
        let mut peers: Vec<String> =
            self.peers.iter().take(LISTED_PEERS).map(Peer::describe).collect();
        if self.peers.len() > LISTED_PEERS {
            peers.push(format!("and {} more", self.peers.len() - LISTED_PEERS));
        }
        peers.join("; ")
    }

    fn message(&self, grace: Duration) -> String {
        let (pending, count, peers) = (self.pending.join(", "), self.peers.len(), self.peer_list());
        let way_out = "Scale the old version down (or deploy the server with strategy Recreate)";
        if self.labelled() {
            format!(
                "breaking schema migrations are pending ({pending}) but {count} connection(s) from another \
                 cctui-server version are open on this database: {peers}. Waiting for them to \
                 close before migrating, so the running servers keep working. {way_out}; set \
                 {OVERRIDE_ENV}=1 to migrate anyway"
            )
        } else {
            format!(
                "breaking schema migrations are pending ({pending}) and {count} unlabelled connection(s) of \
                 this role are open on this database, possibly an older cctui-server: {peers}. \
                 Waiting up to {}s ({GRACE_ENV}) for them to close before migrating. {way_out}; \
                 name other clients with an application_name, or set {OVERRIDE_ENV}=1 to migrate \
                 anyway",
                grace.as_secs()
            )
        }
    }

    fn migrating_now(&self, grace: Duration) -> String {
        format!(
            "MIGRATING NOW with {} unlabelled connection(s) still open after the {}s grace \
             ({GRACE_ENV}): {}. If one of them is an older cctui-server, it fails on the new \
             schema: stop it",
            self.peers.len(),
            grace.as_secs(),
            self.peer_list()
        )
    }
}

/// Streams this binary would migrate, as `name recorded→latest`.
pub async fn pending(pool: &PgPool, known: &Known) -> Result<Vec<Pending>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let tracked: bool =
        sqlx::query_scalar("SELECT to_regclass('_cctui_schema_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !tracked {
        return Ok(vec![Pending::breaking("package schema tracking".to_owned())]);
    }
    let recorded: Vec<(String, i64)> = sqlx::query_as(
        "SELECT package, max(version) FROM _cctui_schema_migrations GROUP BY package",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut pending = Vec::new();
    for stream in &known.packages {
        let (package, latest) = (stream.package, stream.latest);
        let at = recorded.iter().find(|(p, _)| p == package).map_or(0, |(_, v)| *v);
        if at >= latest {
            continue;
        }
        let breaking: Vec<i64> =
            stream.breaking.iter().copied().filter(|v| (at + 1..=latest).contains(v)).collect();
        pending.push(if breaking.is_empty() {
            Pending { stream: format!("{package} {at}→{latest}"), breaking: false }
        } else {
            Pending::breaking(format!("{package} {at}→{latest} (breaking: {breaking:?})"))
        });
    }
    if schema::origin(&mut conn).await? != Some(Origin::Core) {
        let ledger: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
        let applied: Vec<i64> = if ledger {
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
                .fetch_all(&mut *conn)
                .await?
        } else {
            Vec::new()
        };
        let missing = known.legacy.iter().filter(|v| !applied.contains(v)).count();
        if missing > 0 {
            pending.push(Pending::breaking(format!("{missing} legacy")));
        }
    }
    Ok(pending)
}

/// Client connections of this role on this database that belong to another
/// cctui-server version, labelled or not.
pub async fn other_servers(pool: &PgPool) -> Result<Vec<Peer>, sqlx::Error> {
    sqlx::query_as(
        "SELECT pid, application_name, COALESCE(host(client_addr), 'a local socket') AS client, \
         COALESCE(to_char(backend_start AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS \"UTC\"'), '?') AS since \
         FROM pg_stat_activity \
         WHERE datname = current_database() AND usename = current_user \
           AND backend_type = 'client backend' AND pid <> pg_backend_pid() \
           AND (application_name = '' \
                OR (left(application_name, length($1)) = $1 AND application_name <> $2)) \
         ORDER BY backend_start, pid",
    )
    .bind(LABEL_PREFIX)
    .bind(application_name())
    .fetch_all(pool)
    .await
}

/// Only a breaking migration waits for other server versions: additive ones
/// apply while they run, as a rolling update needs.
pub async fn blocked(pool: &PgPool, known: &Known) -> Result<Option<Blocked>, sqlx::Error> {
    let pending: Vec<String> =
        pending(pool, known).await?.into_iter().filter(|p| p.breaking).map(|p| p.stream).collect();
    if pending.is_empty() {
        return Ok(None);
    }
    let peers = other_servers(pool).await?;
    Ok((!peers.is_empty()).then_some(Blocked { pending, peers }))
}

pub struct Guard {
    pub known: Known,
    pub proceed_anyway: bool,
    pub unlabelled_grace: Duration,
    pub poll: Duration,
    pub started: Instant,
}

impl Guard {
    #[must_use]
    pub fn from_env(known: Known) -> Self {
        let proceed_anyway = std::env::var(OVERRIDE_ENV)
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        let grace = std::env::var(GRACE_ENV).ok().and_then(|v| v.trim().parse().ok());
        Self {
            known,
            proceed_anyway,
            unlabelled_grace: Duration::from_secs(grace.unwrap_or(UNLABELLED_GRACE_SECS)),
            poll: POLL,
            started: Instant::now(),
        }
    }

    /// Labelled servers of another version hold migrations indefinitely;
    /// unlabelled connections only until the grace ends.
    fn holds(&self, blocked: &Blocked) -> bool {
        !self.proceed_anyway
            && (blocked.labelled() || self.started.elapsed() < self.unlabelled_grace)
    }

    /// Returns once nothing breaking is pending or no other server version holds the migration.
    pub async fn wait(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        let mut logged: Option<Instant> = None;
        loop {
            let Some(blocked) = blocked(pool, &self.known).await? else {
                if logged.is_some() {
                    let waited = self.started.elapsed();
                    tracing::info!(?waited, "other cctui-server versions are gone; migrating");
                }
                return Ok(());
            };
            if !self.holds(&blocked) {
                let grace = self.unlabelled_grace;
                if self.proceed_anyway {
                    let message = blocked.message(grace);
                    tracing::warn!("{message}; {OVERRIDE_ENV} is set: migrating anyway");
                } else {
                    tracing::warn!("{}", blocked.migrating_now(grace));
                }
                return Ok(());
            }
            if logged.is_none_or(|at| at.elapsed() >= LOG_EVERY) {
                tracing::warn!(
                    pending = ?blocked.pending,
                    peers = blocked.peers.len(),
                    "{}",
                    blocked.message(self.unlabelled_grace)
                );
                logged = Some(Instant::now());
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    pub async fn clear(&self, pool: &PgPool) -> Result<bool, sqlx::Error> {
        Ok(blocked(pool, &self.known).await?.is_none_or(|b| !self.holds(&b)))
    }
}

/// Answers `/health` and fails readiness on the server's address until the
/// schema is ready, so a liveness probe does not restart a waiting pod.
pub struct Probes(Option<tokio::task::JoinHandle<()>>);

impl Probes {
    pub async fn serve(addr: &str) -> Self {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => Self::on(listener),
            Err(err) => {
                tracing::warn!(%err, addr, "cannot answer probes while preparing the schema");
                Self(None)
            }
        }
    }

    fn on(listener: tokio::net::TcpListener) -> Self {
        let app = axum::Router::new()
            .route("/health", axum::routing::get(|| async { "ok" }))
            .fallback(|| async {
                (StatusCode::SERVICE_UNAVAILABLE, "starting: preparing the database schema\n")
            });
        Self(Some(tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, app).await {
                tracing::warn!(%err, "startup probe listener stopped");
            }
        })))
    }

    /// Releases the address for the real listener.
    pub async fn stop(self) {
        if let Some(task) = self.0 {
            task.abort();
            let _ = task.await;
        }
    }
}

#[cfg(test)]
#[path = "migrate_guard_tests.rs"]
mod tests;
