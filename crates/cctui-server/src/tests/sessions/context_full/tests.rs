use cctui_proto::api::auto_followup::SendFollowup;
use sqlx::PgPool;
use uuid::Uuid;

use super::{NOTICE, instruction, missed, sweep};
use crate::state::AppState;

type Down = tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>;

struct Fixture {
    state: AppState,
    pool: PgPool,
    user: Uuid,
    session: String,
    /// A sweep of another test leaves fresh notices alone.
    age_secs: f64,
    /// Holds the connection the follow-up is launched over.
    _daemon: tokio::task::JoinHandle<Down>,
}

async fn fixture(name: &str, age_secs: f64) -> Option<Fixture> {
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
         adapter_id, pinned, last_heartbeat) \
         VALUES ($1, $2::uuid::text, $2, $3, '/w', 'active', 'claude-code', true, now())",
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
    Some(Fixture { state, pool, user: owner.user, session, age_secs, _daemon: daemon })
}

impl Fixture {
    async fn said(&self, role: &str, text: &str) {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, turn_id, created_at) \
             VALUES ($1, 'message', $2, gen_random_uuid(), now() - make_interval(secs => $3))",
        )
        .bind(&self.session)
        .bind(serde_json::json!({ "role": role, "text": text }))
        .bind(self.age_secs)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// The end of a real full session: a reply, then only notices.
    async fn fill(&self) {
        self.said("user", "answered long ago").await;
        self.said("assistant", "Done.").await;
        self.said("user", "first lost").await;
        self.said("assistant", NOTICE).await;
        self.said("user", "<task-notification>\n<status>completed</status>").await;
        self.said("assistant", NOTICE).await;
        self.said("user", "second lost").await;
        self.said("user", "second lost").await;
        self.said("assistant", NOTICE).await;
    }

    async fn started(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT instruction FROM session_followup_ops WHERE source_session_id = $1",
        )
        .bind(&self.session)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn cleanup(self) {
        for sql in ["DELETE FROM sessions WHERE user_id = $1", "DELETE FROM users WHERE id = $1"] {
            sqlx::query(sql).bind(self.user).execute(&self.pool).await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_full_session_is_followed_up_once_with_what_it_never_answered() {
    let Some(f) = fixture("context_full_sweep", 60.0).await else { return };
    f.fill().await;

    tokio::join!(sweep(&f.state), sweep(&f.state));
    sweep(&f.state).await;

    assert_eq!(f.started().await, ["first lost\n\nsecond lost"], "pinned, and only once");
    f.cleanup().await;
}

#[tokio::test]
async fn a_message_to_a_full_session_starts_the_followup() {
    let Some(f) = fixture("context_full_message", 0.0).await else { return };
    f.fill().await;

    let auto = SendFollowup::Auto;
    let routed = cctui_server_sessions::auto_followup::route(
        &f.state,
        None,
        &f.session,
        auto,
        "are you there?",
        None,
    )
    .await
    .unwrap();

    assert!(routed.is_some());
    assert_eq!(f.started().await, ["first lost\n\nsecond lost\n\nare you there?"]);
    f.cleanup().await;
}

#[tokio::test]
async fn a_session_that_goes_on_or_was_compacted_is_not_full() {
    let Some(f) = fixture("context_full_not", 0.0).await else { return };
    f.fill().await;
    assert!(missed(&f.pool, &f.session).await.is_some());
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

#[test]
fn the_new_message_comes_last_and_once() {
    let missed = ["a".to_owned(), "b".to_owned()];
    assert_eq!(instruction(&missed, Some("c")), "a\n\nb\n\nc");
    assert_eq!(instruction(&missed, Some("b")), "a\n\nb");
    assert_eq!(instruction(&[], None), "");
}
