//! Sessions whose latest calls auto mode refused.

use std::collections::HashMap;

use sqlx::PgPool;

/// The key of the count in a listed session's `metadata`.
pub const METADATA_KEY: &str = "auto_blocks";
/// Claude Code stops and asks after this many refusals in a row, so more are
/// not looked for.
const IN_A_ROW: i64 = 3;

/// How many of the newest results are refusals, before any that is not.
fn in_a_row(newest_first: &[bool]) -> usize {
    newest_first.iter().take_while(|blocked| **blocked).count()
}

/// The running sessions in auto mode whose last call was refused, with the
/// refusals in a row up to [`IN_A_ROW`].
#[tracing::instrument(target = "otel", skip_all)]
pub async fn of_sessions(
    pool: &PgPool,
    session_ids: &[String],
) -> sqlx::Result<HashMap<String, usize>> {
    let rows: Vec<(String, Vec<bool>)> = sqlx::query_as(
        "SELECT s.id, ARRAY( \
             SELECT COALESCE(e.payload ->> 'denial' = 'auto_mode', false) FROM stream_events e \
              WHERE e.session_id = s.id AND e.event_type = 'tool_use' \
                AND e.payload ->> 'kind' = 'tool_result' \
              ORDER BY e.id DESC LIMIT $2) \
           FROM sessions s \
          WHERE s.id = ANY($1) AND s.permission_mode = 'auto' \
            AND s.status NOT IN ('archived', 'ended', 'failed')",
    )
    .bind(session_ids)
    .bind(IN_A_ROW)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, results)| (id, in_a_row(&results)))
        .filter(|(_, blocks)| *blocks > 0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_that_went_through_ends_the_row() {
        assert_eq!(in_a_row(&[true, true, false]), 2);
        assert_eq!(in_a_row(&[false, true, true]), 0);
        assert_eq!(in_a_row(&[]), 0);
    }

    #[tokio::test]
    async fn only_a_running_auto_session_counts() {
        let Some(url) = cctui_server_kernel::test_support::db_url("auto_blocks") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut ids = Vec::new();
        for (tag, mode) in [("auto", "auto"), ("ask", "ask")] {
            let (_, sid) = cctui_server_kernel::test_support::seed_session(&pool, tag).await;
            sqlx::query(
                "UPDATE sessions SET permission_mode = $2, status = 'active' WHERE id = $1",
            )
            .bind(&sid)
            .bind(mode)
            .execute(&pool)
            .await
            .expect("set the mode");
            for (n, denial) in [None, Some("auto_mode"), Some("auto_mode")].iter().enumerate() {
                let payload = serde_json::json!({
                    "kind": "tool_result", "tool_use_id": format!("t{n}"), "denial": denial,
                });
                sqlx::query(
                    "INSERT INTO stream_events (session_id, event_type, payload) \
                     VALUES ($1, 'tool_use', $2)",
                )
                .bind(&sid)
                .bind(payload)
                .execute(&pool)
                .await
                .expect("seed a result");
            }
            ids.push(sid);
        }
        let found = of_sessions(&pool, &ids).await.expect("counts");
        assert_eq!(found, HashMap::from([(ids[0].clone(), 2)]));
    }
}
