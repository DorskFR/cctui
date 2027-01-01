//! Machine harness reports and launch refusal reasons.
use cctui_proto::harness::{AdapterBinary, HarnessReport};
use cctui_server_kernel::error::AppError;
use uuid::Uuid;
type Binaries = std::collections::BTreeMap<String, AdapterBinary>;
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn machine_report(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
) -> Result<(String, Option<HarnessReport>), AppError> {
    let row: Option<(String, Option<serde_json::Value>)> = cctui_telemetry::db::traced(
        "SELECT COALESCE(display_name, name), harness_report FROM machines WHERE id = $1",
        |sql| sqlx::query_as(sql).bind(machine_id).fetch_optional(pool),
    )
    .await?;
    let (name, report) = row.unwrap_or_default();
    Ok((name, report.and_then(|v| serde_json::from_value::<HarnessReport>(v).ok())))
}

/// What the machine's daemon last reported for its enabled harnesses' binaries.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine_id))]
pub async fn reported_binaries(
    pool: &sqlx::PgPool,
    machine_id: Uuid,
) -> Result<Binaries, AppError> {
    Ok(machine_report(pool, machine_id).await?.1.map(|r| r.binaries).unwrap_or_default())
}

/// The refusal for a spawn whose harness binary the daemon reports missing.
/// A harness the daemon has not probed is let through.
#[must_use]
pub fn missing_binary(binaries: &Binaries, adapter_id: &str) -> Option<String> {
    binaries.get(adapter_id).and_then(|b| b.refusal(adapter_id))
}

/// The refusal for a spawn in `working_dir` on a machine whose daemon reports a
/// dropped privacy grant. A daemon that does not probe refuses nothing.
#[must_use]
pub fn denied_health(
    report: Option<&HarnessReport>,
    machine: &str,
    working_dir: &str,
) -> Option<String> {
    report?.health.as_ref()?.refusal(machine, working_dir)
}

/// Every spawn refusal the stored report implies, missing binary first.
#[must_use]
pub fn spawn_refusal(
    report: Option<&HarnessReport>,
    machine: &str,
    adapter_id: &str,
    working_dir: &str,
) -> Option<String> {
    let binaries = report.map(|r| &r.binaries);
    binaries
        .and_then(|b| missing_binary(b, adapter_id))
        .or_else(|| denied_health(report, machine, working_dir))
}

/// Harness enablement/configuration and live reconciliation shared by both hosts.
pub mod configuration;
