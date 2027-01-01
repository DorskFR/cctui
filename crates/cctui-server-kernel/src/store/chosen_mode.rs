//! The permission mode chosen for a session in cctui, beside the one it reports.

use cctui_proto::adapter::PermissionMode;
use sqlx::PgPool;

/// SQL: the mode chosen for session `s`, `NULL` when none was recorded.
#[macro_export]
macro_rules! chosen_mode_sql {
    ($s:literal) => {
        concat!("(SELECT o.chosen_mode FROM session_overrides o WHERE o.session_key = ", $s, ".id)")
    };
}

/// `key`: the session, or the launch key it has until it registers.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %key))]
pub async fn keep(pool: &PgPool, key: &str, mode: PermissionMode) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO session_overrides (session_key, chosen_mode) VALUES ($1, $2) \
         ON CONFLICT (session_key) DO UPDATE SET \
             chosen_mode = EXCLUDED.chosen_mode, updated_at = now()",
    )
    .bind(key)
    .bind(label(mode))
    .execute(pool)
    .await
    .map(drop)
}

#[must_use]
pub const fn label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => "ask",
        PermissionMode::Auto => "auto",
        PermissionMode::Yolo => "yolo",
        PermissionMode::Whip => "whip",
    }
}

/// The mode `session_id` gives on.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn given(pool: &PgPool, session_id: &str) -> sqlx::Result<Option<PermissionMode>> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(concat!(
        "SELECT ",
        chosen_mode_sql!("s"),
        ", s.permission_mode FROM sessions s WHERE s.id = $1",
    ))
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|(chosen, ran)| PermissionMode::to_give(chosen.as_deref(), ran.as_deref())))
}

/// The person approved a plan with a freer mode on a card of cctui. Never a stricter one, and
/// nothing where no mode was recorded.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn raise(pool: &PgPool, session_id: &str, mode: PermissionMode) -> sqlx::Result<bool> {
    let below: Vec<&str> =
        PermissionMode::ALL.into_iter().filter(|m| m.rank() < mode.rank()).map(label).collect();
    sqlx::query(
        "UPDATE session_overrides SET chosen_mode = $2, updated_at = now() \
          WHERE session_key = $1 AND chosen_mode = ANY($3)",
    )
    .bind(session_id)
    .bind(label(mode))
    .bind(below)
    .execute(pool)
    .await
    .map(|done| done.rows_affected() > 0)
}

/// The mode a session gives on, where it is another one than it runs in.
#[must_use]
pub fn to_give_elsewhere(chosen: Option<&str>, reported: Option<&str>) -> Option<String> {
    let given = PermissionMode::to_give(chosen, reported)?;
    let runs = reported.and_then(PermissionMode::from_session_label)?;
    (given.rank() < runs.rank()).then(|| label(given).to_owned())
}

/// Says in a follow-up that asks more than the session before it did why it does. Once.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn explain_stricter_followup(pool: &PgPool, session_id: &str) -> sqlx::Result<()> {
    type Row = (Option<String>, Option<String>, Option<String>);
    let row: Option<Row> = sqlx::query_as(concat!(
        "SELECT ",
        chosen_mode_sql!("s"),
        ", ",
        chosen_mode_sql!("p"),
        ", p.permission_mode FROM sessions s JOIN sessions p ON p.id = s.parent_id \
          WHERE s.id = $1 AND s.metadata->>'relation' = 'followup'",
    ))
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    let Some((own, chosen, reported)) = row else { return Ok(()) };
    let Some(given) = to_give_elsewhere(chosen.as_deref(), reported.as_deref()) else {
        return Ok(());
    };
    if own.as_deref() != Some(given.as_str()) {
        return Ok(());
    }
    let ran = reported.as_deref().and_then(PermissionMode::from_session_label).map_or("", label);
    let payload = serde_json::json!({
        "role": "system_marker",
        "text": format!(
            "This follow-up runs in {given}: that is the mode chosen in cctui for the session \
             before it, which had last run in {ran}. To go on in another mode, start a follow-up \
             yourself and pick it there."
        ),
        "audit_id": format!("mode-{session_id}"),
    });
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) \
         SELECT $1, 'message', $2 WHERE NOT EXISTS (SELECT 1 FROM stream_events \
              WHERE session_id = $1 AND payload->>'audit_id' = $2::jsonb->>'audit_id')",
    )
    .bind(session_id)
    .bind(payload)
    .execute(pool)
    .await
    .map(drop)
}
