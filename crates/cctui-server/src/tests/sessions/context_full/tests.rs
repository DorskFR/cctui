use cctui_proto::api::auto_followup::SendFollowup;
use sqlx::PgPool;
use uuid::Uuid;

use super::missed;
use crate::state::AppState;

const NOTICE: &str = "Prompt is too long";

type Down = tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>;

struct Fixture {
    state: AppState,
    pool: PgPool,
    user: Uuid,
    session: String,
    /// Holds the connection the follow-up is launched over.
    _daemon: tokio::task::JoinHandle<Down>,
}

/// A pinned session that counts as working and has no known context size.
async fn fixture(name: &str) -> Option<Fixture> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = PgPool::connect(&url).await.unwrap();
    let owner = cctui_server_sessions::presets::test_support::seed_owner(&pool, name).await;
    sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read'), ($1, 'spawn'), ($1, 'dispatch')")
        .bind(owner.user)
        .execute(&pool)
        .await
        .unwrap();
    let session = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id, pinned, tempo, agent_state, last_heartbeat) \
         VALUES ($1, $2::uuid::text, $2, $3, '/w', 'active', 'claude-code', true, 'idle', \
                 'working', now())",
    )
    .bind(&session)
    .bind(owner.machine)
    .bind(owner.user)
    .execute(&pool)
    .await
    .unwrap();
    let state = AppState::for_test(pool.clone());
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&state, owner.machine, Ok(Vec::new()));
    let f = Fixture { state, pool, user: owner.user, session, _daemon: daemon };
    f.auto(true).await;
    f.said("user", "answered long ago").await;
    f.said("assistant", "Done.").await;
    f.said("user", "first lost").await;
    f.said("assistant", NOTICE).await;
    f.said("user", "<task-notification>\n<status>completed</status>").await;
    f.said("assistant", NOTICE).await;
    f.said("user", "second lost").await;
    f.said("user", "second lost").await;
    f.said("assistant", NOTICE).await;
    Some(f)
}

impl Fixture {
    async fn auto(&self, enabled: bool) {
        sqlx::query(
            "INSERT INTO user_settings (user_id, data) VALUES ($1, $2) \
             ON CONFLICT (user_id) DO UPDATE SET data = EXCLUDED.data",
        )
        .bind(self.user)
        .bind(serde_json::json!({ "autoFollowup": {
            "enabled": enabled, "threshold": { "unit": "percent", "value": 90 } } }))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn said(&self, role: &str, text: &str) {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, turn_id) \
             VALUES ($1, 'message', $2, gen_random_uuid())",
        )
        .bind(&self.session)
        .bind(serde_json::json!({ "role": role, "text": text }))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// Makes it a follow-up that started `mins` ago.
    async fn followup_since(&self, mins: i32) {
        sqlx::query(
            "UPDATE sessions SET metadata = '{\"relation\": \"followup\"}'::jsonb, \
             registered_at = now() - make_interval(mins => $2) WHERE id = $1",
        )
        .bind(&self.session)
        .bind(mins)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn send(&self, text: &str) -> bool {
        let auto = SendFollowup::Auto;
        cctui_server_sessions::auto_followup::route(
            &self.state,
            None,
            &self.session,
            auto,
            text,
            None,
        )
        .await
        .unwrap()
        .is_some()
    }

    async fn cleanup(self) {
        for sql in ["DELETE FROM sessions WHERE user_id = $1", "DELETE FROM users WHERE id = $1"] {
            sqlx::query(sql).bind(self.user).execute(&self.pool).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_message_to_a_full_session_starts_the_followup() {
    let Some(f) = fixture("context_full_message").await else { return };
    f.auto(false).await;
    assert!(!f.send("are you there?").await, "switched off");
    f.auto(true).await;
    assert!(!f.send("/compact").await, "the way to rescue it in place");
    assert!(f.send("are you there?").await);

    let started: Vec<String> = sqlx::query_scalar(
        "SELECT instruction FROM session_followup_ops WHERE source_session_id = $1",
    )
    .bind(&f.session)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(started, ["first lost\n\nsecond lost\n\nare you there?"]);
    f.cleanup().await;
}

#[tokio::test]
async fn a_followup_that_is_full_at_once_is_not_followed_by_another() {
    let Some(f) = fixture("context_full_chain").await else { return };
    f.followup_since(5).await;
    assert!(!f.send("are you there?").await);
    f.followup_since(40).await;
    assert!(f.send("are you there?").await, "it worked for a while");
    f.cleanup().await;
}

#[tokio::test]
async fn a_session_that_goes_on_or_was_compacted_is_not_full() {
    let Some(f) = fixture("context_full_not").await else { return };
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) \
         VALUES ($1, 'compact_summary', '{}'::jsonb)",
    )
    .bind(&f.session)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(missed(&f.pool, &f.session).await, None, "compacted");
    f.said("assistant", NOTICE).await;
    assert!(missed(&f.pool, &f.session).await.is_some());
    f.said("assistant", "Prompt is too long was the error I looked for.").await;
    assert_eq!(missed(&f.pool, &f.session).await, None, "it only talks about it");
    f.cleanup().await;
}
