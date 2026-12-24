//! Shared coordination of package-owned schema changes.
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, PgPool};
use std::ops::{Deref, DerefMut};
use std::time::{Duration, Instant};

pub mod core;

/// Last migration in the historical, shared migration stream.
pub const LEGACY_BASELINE: i64 = 191;
/// One immutable, numbered package migration. Version one is its baseline.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

/// A [`Migration`] named after its file: `migration!(version: 7,
/// include_str!("../schema/0007_name.sql"))`.
#[macro_export]
macro_rules! migration {
    (version: $version:literal, include_str!($path:literal)) => {
        $crate::schema::Migration {
            version: $version,
            name: $crate::schema::migration_name($path),
            sql: include_str!($path),
        }
    };
}

/// The `name` of a path ending in `NNNN_name.sql`.
#[must_use]
pub const fn migration_name(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut file = bytes.len();
    while file > 0 && bytes[file - 1] != b'/' {
        file -= 1;
    }
    let (_, name) = path.split_at(file + "NNNN_".len());
    name.split_at(name.len() - ".sql".len()).0
}

/// Whether older servers still running keep working once a migration is applied.
///
/// A stream lists its verdicts in `COMPAT` next to its migrations; an unlisted
/// version is additive. `scripts/check-migrations.sh` requires a verdict for any
/// migration that drops, renames or tightens to NOT NULL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compat {
    /// Older servers keep working: rolling updates migrate while they run.
    Additive,
    /// Removes or tightens what older servers use: migration waits for them to stop.
    Breaking,
}

/// Breaking versions of a stream's `compat` list.
pub fn breaking(compat: &[(i64, Compat)]) -> impl Iterator<Item = i64> + '_ {
    compat.iter().filter(|(_, c)| *c == Compat::Breaking).map(|(v, _)| *v)
}

/// A checksum `version` shipped with before its SQL was amended.
///
/// A database that recorded it ran the earlier text: it is accepted as applied
/// and keeps its recorded checksum, so a binary from before the amendment
/// still boots.
#[derive(Debug, Clone, Copy)]
pub struct Superseded {
    pub version: i64,
    /// Hex sha256 of the earlier SQL.
    pub checksum: &'static str,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn applied_as(migration: &Migration, checksum: &[u8], superseded: &[Superseded]) -> bool {
    checksum == Sha256::digest(migration.sql.as_bytes()).as_slice()
        || superseded.iter().any(|s| s.version == migration.version && s.checksum == hex(checksum))
}

/// A migration another released line of the stream numbered `recorded_as`,
/// which this stream numbers `moved_to`.
///
/// Both numberings ran on real databases, so neither can be rewritten. The
/// migrations this stream places in `recorded_as..moved_to` must commute with
/// the moved one: [`realign`] applies them after it.
#[derive(Debug, Clone, Copy)]
pub struct Renumbered {
    pub recorded_as: i64,
    /// Hex sha256 of the moved migration's SQL, identical in both lines.
    pub checksum: &'static str,
    pub moved_to: i64,
}

/// Move a history that ends with the other line's [`Renumbered`] migration
/// onto `migrations`, in one transaction.
///
/// Only a history whose known prefix matches and whose last row is exactly
/// the entry's `recorded_as` and checksum is touched; any other mismatch is left
/// for [`install_package_accepting`] to refuse.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "realign", package = %package))]
pub async fn realign(
    conn: &mut MigrationConnection,
    package: &str,
    migrations: &[Migration],
    superseded: &[Superseded],
    compat: &[(i64, Compat)],
    renumbered: &[Renumbered],
) -> Result<(), sqlx::Error> {
    for entry in renumbered {
        realign_one(conn, package, migrations, superseded, compat, *entry).await?;
    }
    Ok(())
}

async fn realign_one(
    conn: &mut MigrationConnection,
    package: &str,
    migrations: &[Migration],
    superseded: &[Superseded],
    compat: &[(i64, Compat)],
    entry: Renumbered,
) -> Result<(), sqlx::Error> {
    let span = usize::try_from(entry.recorded_as).ok().zip(usize::try_from(entry.moved_to).ok());
    let Some((at, to)) = span.filter(|(at, to)| {
        *at > 0
            && at < to
            && *to <= migrations.len()
            && hex(&Sha256::digest(migrations[to - 1].sql.as_bytes())) == entry.checksum
    }) else {
        return Err(incompatible(format!(
            "{package} renumbering of {} to {} does not match this release's migrations",
            entry.recorded_as, entry.moved_to
        )));
    };
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version,checksum FROM _cctui_schema_migrations WHERE package=$1 ORDER BY version",
    )
    .bind(package)
    .fetch_all(&mut **conn)
    .await?;
    let other_line = rows.len() == at
        && rows.last().is_some_and(|(v, c)| *v == entry.recorded_as && hex(c) == entry.checksum)
        && rows[..at - 1]
            .iter()
            .zip(migrations)
            .all(|((v, c), m)| *v == m.version && applied_as(m, c, superseded));
    if !other_line {
        return Ok(());
    }
    let mut tx = conn.begin().await?;
    sqlx::query(
        "UPDATE _cctui_schema_migrations SET version=$3, breaking=$4 \
         WHERE package=$1 AND version=$2",
    )
    .bind(package)
    .bind(entry.recorded_as)
    .bind(entry.moved_to)
    .bind(compat_of(compat, entry.moved_to) == Compat::Breaking)
    .execute(&mut *tx)
    .await?;
    for migration in &migrations[at - 1..to - 1] {
        sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
        record_compat(&mut tx, package, *migration, false, compat_of(compat, migration.version))
            .await?;
    }
    tx.commit().await?;
    let skipped: Vec<i64> = migrations[at - 1..to - 1].iter().map(|m| m.version).collect();
    tracing::warn!(
        package,
        from = entry.recorded_as,
        to = entry.moved_to,
        ?skipped,
        "realigned {package} migration {} to {} and applied {skipped:?}: this database ran a \
         release that numbered it {}",
        entry.recorded_as,
        entry.moved_to,
        entry.recorded_as
    );
    Ok(())
}

const LOCK_KEY: i64 = 0x6363_7475_695f_6d67;
pub const TRACKING: &str = "\
    CREATE TABLE _cctui_schema_lineage ( \
        singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton), \
        origin text NOT NULL CHECK (origin IN ('core', 'legacy_full')), \
        legacy_baseline bigint NOT NULL); \
    CREATE TABLE _cctui_schema_migrations ( \
        package text NOT NULL, version bigint NOT NULL, checksum bytea NOT NULL, \
        installation text NOT NULL CHECK (installation IN ('bootstrap', 'adopted')), \
        installed_on timestamptz NOT NULL DEFAULT now(), \
        breaking boolean NOT NULL DEFAULT false, PRIMARY KEY (package, version));";

/// Adds what [`TRACKING`] gained since a database was created, without
/// changing what an older binary reads or writes.
const TRACKING_UPGRADE: &str = "\
    ALTER TABLE _cctui_schema_migrations \
        ADD COLUMN IF NOT EXISTS breaking boolean NOT NULL DEFAULT false;";

/// Bring the tracking tables of an existing database up to [`TRACKING`].
pub async fn upgrade_tracking(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = '_cctui_schema_migrations'::regclass AND attname = 'breaking' \
           AND NOT attisdropped)",
    )
    .fetch_one(&mut *conn)
    .await?;
    if !current {
        sqlx::raw_sql(TRACKING_UPGRADE).execute(conn).await?;
    }
    Ok(())
}

/// The schema's original provisioning path, retained after core-to-full expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Core,
    LegacyFull,
}

/// Owns the database migration lock until its physical connection is dropped.
///
/// A detached connection cannot return an advisory lock to the pool after an
/// error or cancellation. The lock key matches the full server's existing lock.
pub struct MigrationConnection(PgConnection);
impl Deref for MigrationConnection {
    type Target = PgConnection;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl DerefMut for MigrationConnection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

const LOCK_POLL: Duration = Duration::from_millis(250);
const LOCK_LOG_EVERY: Duration = Duration::from_secs(30);

/// A wait for the migration lock, reported on the first miss and periodically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockWait {
    pub waited: Duration,
    /// The session holding the lock, when `pg_locks` shows it.
    pub holder: Option<String>,
}

impl LockWait {
    #[must_use]
    pub fn message(&self) -> String {
        let holder = self.holder.as_deref().unwrap_or("a session this role cannot see");
        format!(
            "waiting {:?} for the schema migration lock held by {holder}; another server is \
             migrating, this one starts once it finishes",
            self.waited
        )
    }
}

/// Serialize schema work without holding a waiting `PostgreSQL` snapshot.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "migration_connection"))]
pub async fn migration_connection(pool: &PgPool) -> Result<MigrationConnection, sqlx::Error> {
    migration_connection_reporting(pool, LOCK_LOG_EVERY, |wait| {
        if wait.waited < LOCK_LOG_EVERY {
            tracing::info!(holder = ?wait.holder, "{}", wait.message());
        } else {
            tracing::warn!(holder = ?wait.holder, waited = ?wait.waited, "{}", wait.message());
        }
    })
    .await
}

/// [`migration_connection`], calling `report` on the first miss and every `every` after.
pub async fn migration_connection_reporting(
    pool: &PgPool,
    every: Duration,
    mut report: impl FnMut(&LockWait),
) -> Result<MigrationConnection, sqlx::Error> {
    let mut conn = pool.acquire().await?.detach();
    let started = Instant::now();
    let mut reported: Option<Instant> = None;
    while !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
        .bind(LOCK_KEY)
        .fetch_one(&mut conn)
        .await?
    {
        if reported.is_none_or(|at| at.elapsed() >= every) {
            let holder = lock_holder(&mut conn).await.unwrap_or_else(|err| {
                tracing::debug!(%err, "cannot read the migration lock holder");
                None
            });
            report(&LockWait { waited: started.elapsed(), holder });
            reported = Some(Instant::now());
        }
        tokio::time::sleep(LOCK_POLL).await;
    }
    if reported.is_some() {
        let waited = started.elapsed();
        tracing::info!(?waited, "acquired the schema migration lock after {waited:?}");
    }
    Ok(MigrationConnection(conn))
}

async fn lock_holder(conn: &mut PgConnection) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT format('pid %s %s from %s since %s', l.pid, \
                COALESCE(NULLIF(a.application_name, ''), 'unlabelled'), \
                COALESCE(host(a.client_addr), 'a local socket'), \
                COALESCE(to_char(a.backend_start AT TIME ZONE 'UTC', \
                                 'YYYY-MM-DD HH24:MI:SS \"UTC\"'), '?')) \
         FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE l.locktype = 'advisory' AND l.granted \
           AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
           AND l.classid = ($1 >> 32)::oid AND l.objid = ($1 & 4294967295)::oid \
           AND l.objsubid = 1 \
         LIMIT 1",
    )
    .bind(LOCK_KEY)
    .fetch_optional(conn)
    .await
}

pub fn incompatible(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

/// Read lineage without creating or changing any schema objects.
pub async fn origin(conn: &mut PgConnection) -> Result<Option<Origin>, sqlx::Error> {
    let tracked: bool =
        sqlx::query_scalar("SELECT to_regclass('_cctui_schema_lineage') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await?;
    if !tracked {
        return Ok(None);
    }
    let row: (String, i64) =
        sqlx::query_as("SELECT origin, legacy_baseline FROM _cctui_schema_lineage WHERE singleton")
            .fetch_one(&mut *conn)
            .await?;
    if row.1 != LEGACY_BASELINE {
        return Err(incompatible("unsupported schema baseline"));
    }
    match row.0.as_str() {
        "core" => Ok(Some(Origin::Core)),
        "legacy_full" => Ok(Some(Origin::LegacyFull)),
        _ => Err(incompatible("unrecognized schema lineage")),
    }
}

pub async fn installed(
    conn: &mut PgConnection,
    package: &str,
    sql: &str,
) -> Result<bool, sqlx::Error> {
    let checksum: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT checksum FROM _cctui_schema_migrations WHERE package=$1 AND version=1",
    )
    .bind(package)
    .fetch_optional(conn)
    .await?;
    match checksum {
        None => Ok(false),
        Some(checksum) if checksum == Sha256::digest(sql.as_bytes()).to_vec() => Ok(true),
        Some(_) => Err(incompatible(format!("altered {package} baseline"))),
    }
}

pub async fn record(
    conn: &mut PgConnection,
    package: &str,
    migration: Migration,
    adopted: bool,
) -> Result<(), sqlx::Error> {
    record_compat(conn, package, migration, adopted, Compat::Additive).await
}

async fn record_compat(
    conn: &mut PgConnection,
    package: &str,
    migration: Migration,
    adopted: bool,
    compat: Compat,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO _cctui_schema_migrations (package,version,checksum,installation,breaking) \
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(package)
    .bind(migration.version)
    .bind(Sha256::digest(migration.sql.as_bytes()).to_vec())
    .bind(if adopted { "adopted" } else { "bootstrap" })
    .bind(compat == Compat::Breaking)
    .execute(conn)
    .await?;
    Ok(())
}

fn compat_of(compat: &[(i64, Compat)], version: i64) -> Compat {
    compat.iter().find(|(v, _)| *v == version).map_or(Compat::Additive, |(_, c)| *c)
}

fn newer_history(package: &str, newer: &[(i64, bool)]) -> Result<(), sqlx::Error> {
    let breaking: Vec<i64> = newer.iter().filter(|(_, b)| *b).map(|(v, _)| *v).collect();
    if !breaking.is_empty() {
        return Err(incompatible(format!(
            "the database recorded breaking {package} migrations {breaking:?} from a newer \
             release; this older binary cannot run on that schema: deploy the newer release, or \
             restore the database backup taken before the upgrade"
        )));
    }
    let newer: Vec<i64> = newer.iter().map(|(v, _)| *v).collect();
    tracing::warn!(
        package,
        ?newer,
        "the database recorded {package} migrations {newer:?} from a newer release; this \
         older binary runs on that schema without them"
    );
    Ok(())
}

/// Validate immutable history and apply each missing migration transactionally.
///
/// A history longer than `migrations` is a newer release's: tolerated when the
/// known prefix matches and none of the newer rows is breaking, so a rollback
/// boots. Records every migration as additive: see [`install_package_accepting`].
///
/// Only the baseline can be adopted from legacy storage. Forward migrations
/// always execute their SQL and never alter the historical sqlx ledger.
pub async fn install_package(
    conn: &mut MigrationConnection,
    package: &str,
    migrations: &[Migration],
    adopted: bool,
) -> Result<(), sqlx::Error> {
    install_package_accepting(conn, package, migrations, adopted, &[], &[]).await
}

/// [`install_package`], also accepting the `superseded` checksums and recording
/// each migration's `compat` verdict with it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "install_package", package = %package))]
pub async fn install_package_accepting(
    conn: &mut MigrationConnection,
    package: &str,
    migrations: &[Migration],
    adopted: bool,
    superseded: &[Superseded],
    compat: &[(i64, Compat)],
) -> Result<(), sqlx::Error> {
    if migrations.is_empty()
        || migrations
            .iter()
            .enumerate()
            .any(|(i, m)| usize::try_from(m.version).ok() != Some(i + 1))
    {
        return Err(incompatible("package migrations must be contiguous from version one"));
    }
    let rows: Vec<(i64, Vec<u8>, bool)> = sqlx::query_as(
        "SELECT version,checksum,breaking FROM _cctui_schema_migrations WHERE package=$1 \
         ORDER BY version",
    )
    .bind(package)
    .fetch_all(&mut **conn)
    .await?;
    if rows.iter().zip(migrations).any(|((version, checksum, _), migration)| {
        *version != migration.version || !applied_as(migration, checksum, superseded)
    }) {
        return Err(incompatible(format!("unsupported or altered {package} schema migration")));
    }
    if rows.len() > migrations.len() {
        let newer: Vec<(i64, bool)> =
            rows[migrations.len()..].iter().map(|(v, _, b)| (*v, *b)).collect();
        return newer_history(package, &newer);
    }
    let pending = &migrations[rows.len()..];
    if pending.is_empty() {
        return Ok(());
    }
    let started = Instant::now();
    for migration in pending {
        let (version, name) = (migration.version, migration.name);
        let adopting = adopted && version == 1;
        if adopting {
            tracing::info!(package, version, name, "adopting existing migration {version} {name}");
        } else {
            tracing::info!(
                package,
                version,
                name,
                "applying migration {version} {name}; this can take a while on large tables"
            );
        }
        let applying = Instant::now();
        let mut tx = conn.begin().await?;
        if !adopting {
            sqlx::raw_sql(migration.sql).execute(&mut *tx).await?;
        }
        record_compat(&mut tx, package, *migration, adopting, compat_of(compat, version)).await?;
        tx.commit().await?;
        if !adopting {
            let elapsed = applying.elapsed();
            tracing::info!(
                package,
                version,
                name,
                ?elapsed,
                "applied migration {version} {name} in {elapsed:?}"
            );
        }
    }
    let elapsed = started.elapsed();
    tracing::info!(
        package,
        count = pending.len(),
        ?elapsed,
        "applied {} {package} migrations in {elapsed:?}",
        pending.len()
    );
    Ok(())
}

/// Record a package migration whose objects already exist, without running it.
pub async fn adopt(
    conn: &mut MigrationConnection,
    package: &str,
    migration: Migration,
) -> Result<(), sqlx::Error> {
    record(conn, package, migration, true).await
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod db_tests;

#[cfg(test)]
mod tests {
    use super::{Migration, Sha256, Superseded, applied_as, hex};
    use sha2::Digest;

    #[test]
    fn a_superseded_checksum_counts_only_for_its_version() {
        let migration = Migration { version: 2, name: "m", sql: "SELECT 2;" };
        let earlier = Sha256::digest(b"SELECT 1;");
        let hex_earlier = hex(&earlier);
        let superseded =
            [Superseded { version: 2, checksum: Box::leak(hex_earlier.into_boxed_str()) }];
        assert!(applied_as(&migration, &Sha256::digest(b"SELECT 2;"), &[]));
        assert!(!applied_as(&migration, &earlier, &[]));
        assert!(applied_as(&migration, &earlier, &superseded));
        let other = Migration { version: 3, ..migration };
        assert!(!applied_as(&other, &earlier, &superseded), "another version's text");
    }
}
