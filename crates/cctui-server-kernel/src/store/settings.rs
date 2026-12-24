//! Saved settings, as the raw JSON their owners parse.
use serde_json::Value;
use uuid::Uuid;

/// The value saved under `key` in `instance_settings`.
pub async fn instance_setting(
    exec: impl sqlx::PgExecutor<'_>,
    key: &str,
) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = $1")
        .bind(key)
        .fetch_optional(exec)
        .await
}

/// The settings blob a user saved.
pub async fn user_settings(
    exec: impl sqlx::PgExecutor<'_>,
    user_id: Uuid,
) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT data FROM user_settings WHERE user_id = $1")
        .bind(user_id)
        .fetch_optional(exec)
        .await
}
