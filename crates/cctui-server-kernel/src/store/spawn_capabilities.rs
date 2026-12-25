use cctui_proto::api::SpawnCapability;
use sqlx::PgExecutor;

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn upsert(
    exec: impl PgExecutor<'_>,
    session_id: &str,
    capability: &SpawnCapability,
) -> Result<(), sqlx::Error> {
    let json = serde_json::to_value(capability).unwrap_or(serde_json::Value::Null);
    cctui_telemetry::db::traced(
        "INSERT INTO session_spawn_capabilities (session_id, capability) VALUES ($1, $2) \
         ON CONFLICT (session_id) DO UPDATE SET capability = EXCLUDED.capability",
        |sql| sqlx::query(sql).bind(session_id).bind(json).execute(exec),
    )
    .await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn get(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<Option<SpawnCapability>, sqlx::Error> {
    let row: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT capability FROM session_spawn_capabilities WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(exec)
    .await?;
    Ok(row.and_then(|v| serde_json::from_value(v).ok()))
}

/// The dollar budget of the child session behind a live gateway token. `None`
/// for a session that is no child or whose spawn set no budget.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn budget_by_token_hash(
    exec: impl PgExecutor<'_>,
    token_hash: &str,
) -> Result<Option<f64>, sqlx::Error> {
    let budget: Option<Option<f64>> = sqlx::query_scalar(
        "SELECT (c.capability->>'budget_usd')::float8 \
           FROM session_tokens t \
           JOIN session_spawn_capabilities c ON c.session_id = t.session_id \
          WHERE t.token_hash = $1 AND t.revoked_at IS NULL",
    )
    .bind(token_hash)
    .fetch_optional(exec)
    .await?;
    Ok(budget.flatten())
}

/// Re-key a capability from the spawn key onto the id the harness registered
/// under, mirroring the token rebind so a rebound session keeps its capability.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn rebind(
    exec: impl PgExecutor<'_>,
    spawn_key: &str,
    session_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_spawn_capabilities SET session_id = $2 WHERE session_id = $1 \
         AND NOT EXISTS (SELECT 1 FROM session_spawn_capabilities WHERE session_id = $2)",
    )
    .bind(spawn_key)
    .bind(session_id)
    .execute(exec)
    .await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn delete(exec: impl PgExecutor<'_>, session_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM session_spawn_capabilities WHERE session_id = $1")
        .bind(session_id)
        .execute(exec)
        .await?;
    Ok(())
}
