//! Releases before the `cctui-server/<version>` `application_name` label set
//! none, so an unlabelled client connection of the same role on the same
//! database counts as an older server.

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use cctui_server_kernel::schema::Origin;
use sqlx::PgPool;

pub const OVERRIDE_ENV: &str = "CCTUI_MIGRATE_WITH_OLD_SERVERS";
const LABEL_PREFIX: &str = "cctui-server/";
const POLL: Duration = Duration::from_secs(2);
const LOG_EVERY: Duration = Duration::from_secs(30);
const LISTED_PEERS: usize = 5;

#[must_use]
pub fn application_name() -> String {
    format!("{LABEL_PREFIX}{}", env!("CARGO_PKG_VERSION"))
}

/// The latest migration this binary knows, per stream.
#[derive(Debug, Clone)]
pub struct Known {
    pub legacy: Vec<i64>,
    pub packages: Vec<(&'static str, i64)>,
}

impl Known {
    #[must_use]
    pub fn for_server(legacy: Vec<i64>, search: bool) -> Self {
        let latest = |migrations: &[cctui_server_kernel::schema::Migration]| {
            migrations.last().map_or(0, |m| m.version)
        };
        let mut packages = vec![
            ("core", latest(cctui_server_kernel::schema::core::MIGRATIONS)),
            ("workspace", latest(crate::schema::MIGRATIONS)),
        ];
        if search {
            packages.push((
                cctui_server_search::schema::SEARCH_PACKAGE,
                latest(cctui_server_search::schema::SEARCH),
            ));
        }
        Self { legacy, packages }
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
    fn message(&self) -> String {
        let mut peers: Vec<String> =
            self.peers.iter().take(LISTED_PEERS).map(Peer::describe).collect();
        if self.peers.len() > LISTED_PEERS {
            peers.push(format!("and {} more", self.peers.len() - LISTED_PEERS));
        }
        format!(
            "schema migrations are pending ({}) but {} connection(s) from another cctui-server \
             version are open on this database: {}. Waiting for them to close before migrating, \
             so the running servers keep working. Scale the old version down (or deploy the \
             server with strategy Recreate); set {OVERRIDE_ENV}=1 to migrate anyway",
            self.pending.join(", "),
            self.peers.len(),
            peers.join("; "),
        )
    }
}

/// Streams this binary would migrate, as `name recorded→latest`.
pub async fn pending(pool: &PgPool, known: &Known) -> Result<Vec<String>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let tracked: bool =
        sqlx::query_scalar("SELECT to_regclass('_cctui_schema_migrations') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !tracked {
        return Ok(vec!["package schema tracking".to_owned()]);
    }
    let recorded: Vec<(String, i64)> = sqlx::query_as(
        "SELECT package, max(version) FROM _cctui_schema_migrations GROUP BY package",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut pending = Vec::new();
    for &(package, latest) in &known.packages {
        let at = recorded.iter().find(|(p, _)| p == package).map_or(0, |(_, v)| *v);
        if at < latest {
            pending.push(format!("{package} {at}→{latest}"));
        }
    }
    if cctui_server_kernel::schema::origin(&mut conn).await? != Some(Origin::Core) {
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
            pending.push(format!("{missing} legacy"));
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

pub async fn blocked(pool: &PgPool, known: &Known) -> Result<Option<Blocked>, sqlx::Error> {
    let pending = pending(pool, known).await?;
    if pending.is_empty() {
        return Ok(None);
    }
    let peers = other_servers(pool).await?;
    Ok((!peers.is_empty()).then_some(Blocked { pending, peers }))
}

pub struct Guard {
    pub known: Known,
    pub proceed_anyway: bool,
    pub poll: Duration,
}

impl Guard {
    #[must_use]
    pub fn from_env(known: Known) -> Self {
        let proceed_anyway = std::env::var(OVERRIDE_ENV)
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
        Self { known, proceed_anyway, poll: POLL }
    }

    /// Returns once nothing is pending or no other server version is connected.
    pub async fn wait(&self, pool: &PgPool) -> Result<(), sqlx::Error> {
        let started = Instant::now();
        let mut logged: Option<Instant> = None;
        loop {
            let Some(blocked) = blocked(pool, &self.known).await? else {
                if logged.is_some() {
                    let waited = started.elapsed();
                    tracing::info!(?waited, "other cctui-server versions are gone; migrating");
                }
                return Ok(());
            };
            if self.proceed_anyway {
                tracing::warn!("{}; {OVERRIDE_ENV} is set: migrating anyway", blocked.message());
                return Ok(());
            }
            if logged.is_none_or(|at| at.elapsed() >= LOG_EVERY) {
                tracing::warn!(
                    pending = ?blocked.pending,
                    peers = blocked.peers.len(),
                    "{}",
                    blocked.message()
                );
                logged = Some(Instant::now());
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    pub async fn clear(&self, pool: &PgPool) -> Result<bool, sqlx::Error> {
        Ok(self.proceed_anyway || blocked(pool, &self.known).await?.is_none())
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
