use serde_json::json;
use sqlx::PgPool;

use super::*;
use cctui_server_kernel::test_support::seed_session;

const OFF: Routing = Routing { ntfy: false, env_owner: None };

async fn db(name: &str) -> Option<PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    Some(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .connect(&url)
            .await
            .expect("connect test db"),
    )
}

async fn raise(pool: &PgPool, sid: &str, kind: &str, request: &str, event: Value) {
    sqlx::query(
        "INSERT INTO open_prompts (session_id, kind, request_id, event) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (session_id, kind, request_id) \
         DO UPDATE SET event = EXCLUDED.event, raised_at = now()",
    )
    .bind(sid)
    .bind(kind)
    .bind(request)
    .bind(event)
    .execute(pool)
    .await
    .unwrap();
    sync(pool, OFF, sid).await.unwrap();
}

async fn answered(pool: &PgPool, sid: &str, request: &str) {
    sqlx::query("DELETE FROM open_prompts WHERE session_id = $1 AND request_id = $2")
        .bind(sid)
        .bind(request)
        .execute(pool)
        .await
        .unwrap();
    sync(pool, OFF, sid).await.unwrap();
}

/// `(subject, state)` of the session's notices, oldest first.
async fn notices(pool: &PgPool, sid: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT subject_id, state FROM notifications WHERE session_id = $1 AND kind = 'needs_input' \
         ORDER BY created_at",
    )
    .bind(sid)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_owned(), b.to_owned())
}

fn bash() -> Value {
    json!({ "tool_name": "Bash", "input_preview": "{\"command\":\"cat secret-plan\"}" })
}

#[tokio::test]
async fn a_session_has_one_notice_at_a_time_and_it_goes_with_its_prompt() {
    let Some(pool) = db("notify_prompt_episode").await else { return };
    let (_, sid) = seed_session(&pool, "prompt-episode").await;
    raise(&pool, &sid, "permission", "r1", bash()).await;
    raise(&pool, &sid, "permission", "r2", bash()).await;
    sync(&pool, OFF, &sid).await.unwrap();
    assert_eq!(notices(&pool, &sid).await, [pair("r1", "pending")], "one, however often it runs");

    answered(&pool, &sid, "r1").await;
    assert_eq!(
        notices(&pool, &sid).await,
        [pair("r1", "resolved"), pair("r2", "pending")],
        "the prompt still open is spoken for next"
    );
    answered(&pool, &sid, "r2").await;
    assert_eq!(notices(&pool, &sid).await[1], pair("r2", "resolved"));
}

#[tokio::test]
async fn a_dismissed_notice_stays_away_and_a_reused_id_is_a_new_prompt() {
    let Some(pool) = db("notify_prompt_dismissed").await else { return };
    let (_, sid) = seed_session(&pool, "prompt-dismissed").await;
    raise(&pool, &sid, "permission", "w#perm1", bash()).await;
    sqlx::query("UPDATE notifications SET state = 'resolved' WHERE session_id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    sync(&pool, OFF, &sid).await.unwrap();
    assert_eq!(notices(&pool, &sid).await.len(), 1, "not raised a second time");

    raise(&pool, &sid, "permission", "w#perm1", json!({ "tool_name": "Write" })).await;
    let all = notices(&pool, &sid).await;
    assert_eq!(all[1], pair("w#perm1", "pending"), "{all:?}");
}

#[tokio::test]
async fn the_notice_holds_nothing_the_agent_wrote() {
    let Some(pool) = db("notify_prompt_text").await else { return };
    let (_, sid) = seed_session(&pool, "prompt-text").await;
    raise(&pool, &sid, "permission", "r1", bash()).await;
    raise(&pool, &sid, "question", "", json!({ "question": "secret-plan?" })).await;
    answered(&pool, &sid, "r1").await;
    let rows: Vec<NotificationRecord> =
        sqlx::query_as("SELECT * FROM notifications WHERE session_id = $1 ORDER BY created_at")
            .bind(&sid)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    for n in &rows {
        let wire = serde_json::to_string(n).unwrap();
        assert!(!wire.contains("secret-plan"), "{wire}");
        assert!(n.body.is_none());
    }
    assert!(rows[0].title.starts_with("Approval needed: "), "{}", rows[0].title);
    assert_eq!(store::action_ids(&rows[0]), [ALLOW, DENY]);
    assert!(rows[1].title.starts_with("Question waiting: "), "{}", rows[1].title);
    assert!(store::action_ids(&rows[1]).is_empty());
}

#[test]
fn only_a_plain_yes_and_no_can_be_pressed() {
    let choice = |kind: &str| PermissionChoice {
        option_id: kind.to_owned(),
        name: kind.to_owned(),
        kind: kind.to_owned(),
    };
    assert!(answerable(&[]));
    assert!(answerable(&[choice("allow_once"), choice("allow_always"), choice("reject_once")]));
    assert!(!answerable(&[choice("allow_always"), choice("reject_always")]));
}
