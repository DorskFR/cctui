//! Core provisioning of the base package schema stream.
use sha2::{Digest, Sha384};
use sqlx::{Connection, PgConnection, PgPool};

use crate::migration;

use super::{
    Compat, LEGACY_BASELINE, Migration, MigrationConnection, Origin, TRACKING, incompatible,
    install_package_accepting, installed, migration_connection, origin, record, upgrade_tracking,
};

/// Immutable execution baseline corresponding to legacy schema 191.
pub const BOOTSTRAP: &str = include_str!("../../schema/core/0001_execution.sql");
/// Verdicts for the migrations below that drop, rename or tighten; any other is
/// [`Compat::Additive`]. Declare each new one that does: see [`Compat`].
pub const COMPAT: &[(i64, Compat)] = &[(11, Compat::Additive), (23, Compat::Additive)];
pub const MIGRATIONS: &[Migration] = &[
    Migration { version: 1, name: "execution", sql: BOOTSTRAP },
    migration!(version: 2, include_str!("../../schema/core/0002_machine_launches.sql")),
    migration!(version: 3, include_str!("../../schema/core/0003_execution_stops.sql")),
    migration!(
        version: 4,
        include_str!("../../schema/core/0004_session_name_from_custom_title.sql")
    ),
    migration!(version: 5, include_str!("../../schema/core/0005_dispatch_identities.sql")),
    migration!(version: 6, include_str!("../../schema/core/0006_session_tool_guard_bypass.sql")),
    migration!(version: 7, include_str!("../../schema/core/0007_account_hook_policy.sql")),
    migration!(version: 8, include_str!("../../schema/core/0008_session_hook_policies.sql")),
    migration!(version: 9, include_str!("../../schema/core/0009_dispatch_exposure.sql")),
    migration!(version: 10, include_str!("../../schema/core/0010_archived_claude_jobs_index.sql")),
    migration!(version: 11, include_str!("../../schema/core/0011_provider_usage_totals.sql")),
    migration!(version: 12, include_str!("../../schema/core/0012_dispatch_handle_gone.sql")),
    migration!(version: 13, include_str!("../../schema/core/0013_dispatch_identity_hold.sql")),
    migration!(version: 14, include_str!("../../schema/core/0014_dispatcher_features.sql")),
    migration!(version: 15, include_str!("../../schema/core/0015_oauth_pending_logins.sql")),
    migration!(version: 16, include_str!("../../schema/core/0016_auth_key_signed_in_at.sql")),
    migration!(version: 17, include_str!("../../schema/core/0017_session_token_spawn_cwd.sql")),
    migration!(version: 18, include_str!("../../schema/core/0018_dispatch_policy_identities.sql")),
    migration!(version: 19, include_str!("../../schema/core/0019_dispatch_pending.sql")),
    migration!(version: 20, include_str!("../../schema/core/0020_spawn_scope.sql")),
    migration!(version: 21, include_str!("../../schema/core/0021_worker_key_dispatcher.sql")),
    migration!(version: 22, include_str!("../../schema/core/0022_worker_key_issuer.sql")),
    migration!(version: 23, include_str!("../../schema/core/0023_end_bound_worker_keys.sql")),
    migration!(version: 24, include_str!("../../schema/core/0024_gateway_rate_budget.sql")),
    migration!(version: 25, include_str!("../../schema/core/0025_session_archived_at.sql")),
    migration!(version: 26, include_str!("../../schema/core/0026_usage_provider.sql")),
    migration!(version: 27, include_str!("../../schema/core/0027_purged_usage.sql")),
    migration!(version: 28, include_str!("../../schema/core/0028_machine_isolated.sql")),
];

const LEGACY_LAST: &str = include_str!("../../../../migrations/191_file_blobs.up.sql");

async fn verify_legacy(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    let dirty: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM _sqlx_migrations WHERE NOT success)")
            .fetch_one(&mut *conn)
            .await?;
    if dirty {
        return Err(incompatible("legacy schema has an unfinished migration"));
    }
    let row: Option<(i64, Vec<u8>, bool)> =
        sqlx::query_as("SELECT version,checksum,success FROM _sqlx_migrations WHERE version=$1")
            .bind(LEGACY_BASELINE)
            .fetch_optional(&mut *conn)
            .await?;
    let expected = Sha384::digest(LEGACY_LAST.as_bytes()).to_vec();
    if !matches!(row, Some((LEGACY_BASELINE, checksum, true)) if checksum == expected) {
        return Err(incompatible("core requires the supported legacy schema baseline"));
    }
    let names: Vec<&str> = BOOTSTRAP
        .lines()
        .filter_map(|line| line.strip_prefix("CREATE TABLE public."))
        .filter_map(|line| line.strip_suffix(" ("))
        .collect();
    let missing: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM unnest($1::text[]) AS name WHERE to_regclass(name) IS NULL",
    )
    .bind(names)
    .fetch_all(conn)
    .await?;
    if !missing.is_empty() {
        return Err(incompatible(format!("legacy core schema is missing tables: {missing:?}")));
    }
    Ok(())
}

/// Provision an empty core database or adopt a supported legacy full database.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn provision(conn: &mut MigrationConnection) -> Result<(), sqlx::Error> {
    if let Some(origin) = origin(conn).await? {
        upgrade_tracking(conn).await?;
        if origin == Origin::LegacyFull {
            verify_legacy(conn).await?;
        }
        if !installed(conn, "core", BOOTSTRAP).await? {
            return Err(incompatible("core schema tracking is incomplete"));
        }
        return install_package_accepting(conn, "core", MIGRATIONS, false, &[], COMPAT).await;
    }
    let legacy: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut **conn)
        .await?;
    if legacy {
        verify_legacy(conn).await?;
    } else {
        let empty: bool = sqlx::query_scalar(
            "SELECT current_schema()='public' AND NOT EXISTS ( \
                SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace \
                WHERE n.nspname='public' AND c.relkind IN ('r','p','v','m','S'))",
        )
        .fetch_one(&mut **conn)
        .await?;
        if !empty {
            return Err(incompatible("fresh core provisioning requires an empty public schema"));
        }
    }
    let mut tx = conn.begin().await?;
    sqlx::raw_sql(TRACKING).execute(&mut *tx).await?;
    if !legacy {
        sqlx::raw_sql(BOOTSTRAP).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO _cctui_schema_lineage (origin,legacy_baseline) VALUES ($1,$2)")
        .bind(if legacy { "legacy_full" } else { "core" })
        .bind(LEGACY_BASELINE)
        .execute(&mut *tx)
        .await?;
    record(&mut tx, "core", MIGRATIONS[0], legacy).await?;
    tx.commit().await?;
    install_package_accepting(conn, "core", MIGRATIONS, false, &[], COMPAT).await
}

/// Core startup entry point; all changes share the full host's coordination lock.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn bootstrap(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut conn = migration_connection(pool).await?;
    provision(&mut conn).await
}
