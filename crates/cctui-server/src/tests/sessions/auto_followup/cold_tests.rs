use cctui_proto::adapter::AdapterCommand;
use cctui_proto::api::auto_followup::SendFollowup;
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_sessions::inbox::deliver::Outcome;
use cctui_server_sessions::routes::permissions::PendingAsk;
use cctui_server_sessions::scheduled_messages::{ClaimedRow, claim_one, deliver};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::cold::{Message, route, route_live};
use crate::state::AppState;

const QUESTION: &str = "Which database?";

struct Fixture {
    state: AppState,
    pool: PgPool,
    user: Uuid,
    machine: Uuid,
    ctx: AuthContext,
}

async fn fixture(name: &str, cold_followup: &str) -> Option<Fixture> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect test db");
    let owner = cctui_server_sessions::presets::test_support::seed_owner(&pool, name).await;
    sqlx::query(
        "INSERT INTO user_acls (user_id, scope) VALUES ($1, 'read'), ($1, 'spawn'), ($1, 'dispatch')",
    )
    .bind(owner.user)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(owner.user)
        .bind(json!({ "display": { "coldFollowup": cold_followup } }))
        .execute(&pool)
        .await
        .unwrap();
    let ctx =
        cctui_server_sessions::inbox::queued::acting_as(&pool, owner.user).await.unwrap().unwrap();
    Some(Fixture {
        state: AppState::for_test(pool.clone()),
        pool,
        user: owner.user,
        machine: owner.machine,
        ctx,
    })
}

/// A claude session (60-minute cache) whose last billed turn was `minutes_ago`.
async fn session_last_turn(f: &Fixture, minutes_ago: i64) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id, agent_state, activity) \
         VALUES ($1, $2, $3, $4, '/w', 'active', 'claude-code', 'idle', 'success')",
    )
    .bind(&id)
    .bind(f.machine.to_string())
    .bind(f.machine)
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_token_usage (session_id, message_id, input_tokens, output_tokens, \
         cache_read_tokens, cache_creation_tokens, created_at) \
         VALUES ($1, $2, 1000, 10, 9000, 0, now() - $3::bigint * interval '1 minute')",
    )
    .bind(&id)
    .bind(format!("{id}-m1"))
    .bind(minutes_ago)
    .execute(&f.pool)
    .await
    .unwrap();
    id
}

const COLD: i64 = 90;
const WARM: i64 = 10;

async fn scheduled(f: &Fixture, sid: &str, ask_picks: Option<serde_json::Value>) -> ClaimedRow {
    let body =
        if ask_picks.is_some() { format!("{QUESTION}\n→ SQLite") } else { "nightly".into() };
    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let (_, axum::Json(response)) = cctui_server_sessions::routes::scheduled_messages::schedule(
        &f.state, &f.ctx, sid, &body, &at,
    )
    .await
    .unwrap();
    if let Some(picks) = ask_picks {
        sqlx::query("UPDATE inbox_events SET payload = payload || $2 WHERE id = $1")
            .bind(response.command_id)
            .bind(json!({ "ask_picks": picks }))
            .execute(&f.pool)
            .await
            .unwrap();
    }
    claim_one(&f.pool, sid, response.command_id).await.unwrap().expect("claimed")
}

async fn park_ask(f: &Fixture, sid: &str) {
    f.state.permission_store.write().await.insert_ask(PendingAsk {
        session_id: sid.to_owned(),
        question: QUESTION.into(),
        questions: Some(json!([{
            "question": QUESTION,
            "header": "DB",
            "options": [{"label": "Postgres"}, {"label": "SQLite"}],
        }])),
        preamble: None,
        received_at: chrono::Utc::now(),
    });
}

type OpRow = (Uuid, String, String, bool, String);

async fn ops_of(pool: &PgPool, source: &str) -> Vec<OpRow> {
    sqlx::query_as(
        "SELECT id, reason, instruction, archive_source, idempotency_key \
         FROM session_followup_ops WHERE source_session_id = $1",
    )
    .bind(source)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn status(pool: &PgPool, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The daemon's frames: a follow-up shows as one `Spawn` and never a `Reply`
/// into the source, so the source pays no cache re-write.
async fn only_a_spawn(
    daemon: tokio::task::JoinHandle<Receiver<DaemonFrameDown>>,
) -> cctui_proto::adapter::SessionSpec {
    let mut rx = daemon.await.unwrap();
    let Some(DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let AdapterCommand::Spawn { spec, .. } = *command else { panic!("expected a spawn") };
    while let Ok(frame) = rx.try_recv() {
        if let DaemonFrameDown::Command { command, .. } = frame {
            assert!(
                !matches!(*command, AdapterCommand::Reply { .. }),
                "no reply lands in the cold source"
            );
        }
    }
    spec
}

fn plain_daemon(f: &Fixture) -> Receiver<DaemonFrameDown> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    rx
}

async fn replied_in_place(
    rx: &mut Receiver<DaemonFrameDown>,
    sid: &str,
) -> Option<Vec<Vec<usize>>> {
    let Some(DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected a command frame")
    };
    let AdapterCommand::Reply { local_id, ask_picks, .. } = *command else {
        panic!("expected an in-place reply")
    };
    assert_eq!(local_id, sid);
    ask_picks
}

async fn cleanup(f: &Fixture) {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(f.user).execute(&f.pool).await.ok();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(f.user).execute(&f.pool).await.ok();
}

#[tokio::test]
async fn a_scheduled_message_on_an_expired_cache_follows_up_and_archives_the_source() {
    let Some(f) = fixture("cold_followup_scheduled_cold", "auto").await else { return };
    let sid = session_last_turn(&f, COLD).await;
    let row = scheduled(&f, &sid, None).await;
    let turn = row.turn_id;
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let sent = deliver(&f.state, row, None).await;

    let Outcome::Delivered { session_id: to, delivered_as: "followup" } = sent else {
        panic!("expected a follow-up delivery, got {sent:?}")
    };
    assert_ne!(to, sid, "delivered to the new session");
    let ops = ops_of(&f.pool, &sid).await;
    assert_eq!(ops.len(), 1);
    let (op, reason, instruction, archive, key) = &ops[0];
    assert_eq!((reason.as_str(), instruction.as_str(), *archive), ("cold", "nightly", true));
    assert_eq!(key, &format!("auto:{turn}"), "keyed on the scheduled turn");
    let spec = only_a_spawn(daemon).await;
    assert!(spec.prompt.unwrap_or_default().contains("nightly"));

    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
         VALUES ($1, $2, $3, $4, '/w', 'active')",
    )
    .bind(&to)
    .bind(f.machine.to_string())
    .bind(f.machine)
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(cctui_server_sessions::followup_op::settle(&f.state, *op).await.unwrap());
    assert_eq!(status(&f.pool, &sid).await, "archived");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_scheduled_message_on_a_warm_cache_is_sent_in_place() {
    let Some(f) = fixture("cold_followup_scheduled_warm", "auto").await else { return };
    let sid = session_last_turn(&f, WARM).await;
    let mut rx = plain_daemon(&f);

    let sent = deliver(&f.state, scheduled(&f, &sid, None).await, None).await;

    assert!(matches!(&sent, Outcome::Sent { session_id, .. } if *session_id == sid), "{sent:?}");
    assert_eq!(replied_in_place(&mut rx, &sid).await, None);
    assert!(ops_of(&f.pool, &sid).await.is_empty());
    cleanup(&f).await;
}

#[tokio::test]
async fn a_message_sent_now_never_stops_a_turn_that_outlasts_the_cache() {
    let Some(f) = fixture("cold_followup_working", "auto").await else { return };
    let sid = session_last_turn(&f, COLD).await;
    sqlx::query(
        "UPDATE sessions SET tempo = 'active', agent_state = 'working', activity = NULL \
          WHERE id = $1",
    )
    .bind(&sid)
    .execute(&f.pool)
    .await
    .unwrap();
    let mut rx = plain_daemon(&f);

    let sent = deliver(&f.state, scheduled(&f, &sid, None).await, None).await;

    assert!(matches!(&sent, Outcome::Sent { session_id, .. } if *session_id == sid), "{sent:?}");
    replied_in_place(&mut rx, &sid).await;
    assert!(ops_of(&f.pool, &sid).await.is_empty());
    assert_eq!(status(&f.pool, &sid).await, "active");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_scheduled_ask_reply_on_an_expired_cache_follows_up_with_the_question_and_pick() {
    let Some(f) = fixture("cold_followup_scheduled_ask", "auto").await else { return };
    let sid = session_last_turn(&f, COLD).await;
    park_ask(&f, &sid).await;
    let mut events = f.state.bus.subscribe_server();
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let sent = deliver(&f.state, scheduled(&f, &sid, Some(json!([[1]]))).await, None).await;

    assert!(matches!(sent, Outcome::Delivered { delivered_as: "followup", .. }), "{sent:?}");
    let ops = ops_of(&f.pool, &sid).await;
    assert_eq!(ops.len(), 1);
    let instruction = &ops[0].2;
    assert_eq!(ops[0].1, "cold");
    assert!(instruction.contains("AskUserQuestion"), "{instruction}");
    assert!(instruction.contains(&format!("**DB** — {QUESTION}\n→ SQLite")), "{instruction}");
    let prompt = only_a_spawn(daemon).await.prompt.unwrap_or_default();
    assert!(prompt.contains(QUESTION) && prompt.contains("→ SQLite"), "{prompt}");
    assert!(f.state.permission_store.read().await.pending_ask(&sid).is_none(), "ask resolved");
    let mut resolved = false;
    while let Ok(frame) = events.try_recv() {
        resolved |= matches!(
            &*frame.event,
            cctui_proto::ws::ServerEvent::AskResolved { session_id } if *session_id == sid
        );
    }
    assert!(resolved, "clients drop the open ask card");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_live_ask_answer_on_a_cold_session_follows_up_and_on_a_warm_one_does_not() {
    let Some(f) = fixture("cold_followup_live_ask", "auto").await else { return };
    let cold = session_last_turn(&f, COLD).await;
    let warm = session_last_turn(&f, WARM).await;
    park_ask(&f, &cold).await;
    park_ask(&f, &warm).await;
    let picks = vec![vec![0]];
    let text = format!("**DB** — {QUESTION}\n→ Postgres");
    let msg = Message { text: &text, ask_picks: Some(&picks), key: Some("live-1") };
    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));

    let followed = route_live(&f.state, &f.ctx, &cold, SendFollowup::Auto, msg).await.unwrap();

    assert!(followed.is_some_and(|fu| fu.to.is_some()), "a cold ask answer follows up");
    let ops = ops_of(&f.pool, &cold).await;
    assert_eq!((ops.len(), ops[0].1.as_str(), ops[0].4.as_str()), (1, "cold", "auto:live-1"));
    assert!(ops[0].2.contains(&format!("{QUESTION}\n→ Postgres")), "{}", ops[0].2);
    only_a_spawn(daemon).await;

    let warm_msg = Message { key: Some("live-2"), ..msg };
    let routed = route_live(&f.state, &f.ctx, &warm, SendFollowup::Auto, warm_msg).await.unwrap();
    assert_eq!(routed, None, "a warm cache answers in place");
    assert!(ops_of(&f.pool, &warm).await.is_empty());
    assert!(f.state.permission_store.read().await.pending_ask(&warm).is_some());
    cleanup(&f).await;
}

#[tokio::test]
async fn a_retried_cold_delivery_starts_one_followup() {
    let Some(f) = fixture("cold_followup_idempotent", "auto").await else { return };
    let sid = session_last_turn(&f, COLD).await;
    let _daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));
    let msg = Message { text: "again", ask_picks: None, key: Some("turn-1") };

    let first = route(&f.state, None, f.user, &sid, msg).await.unwrap().unwrap();
    let again = route(&f.state, None, f.user, &sid, msg).await.unwrap().unwrap();

    assert_eq!(again.followup_id, first.followup_id);
    assert_eq!(ops_of(&f.pool, &sid).await.len(), 1);
    cleanup(&f).await;
}

#[tokio::test]
async fn with_the_preference_off_every_path_sends_in_place() {
    for pref in ["off", "offer"] {
        let Some(f) = fixture(&format!("cold_followup_pref_{pref}"), pref).await else { return };
        let plain = session_last_turn(&f, COLD).await;
        let asked = session_last_turn(&f, COLD).await;
        let live = session_last_turn(&f, COLD).await;
        park_ask(&f, &asked).await;
        park_ask(&f, &live).await;
        let mut rx = plain_daemon(&f);

        let sent = deliver(&f.state, scheduled(&f, &plain, None).await, None).await;
        assert!(matches!(sent, Outcome::Sent { .. }), "{pref} scheduled: {sent:?}");
        assert_eq!(replied_in_place(&mut rx, &plain).await, None);

        let row = scheduled(&f, &asked, Some(json!([[1]]))).await;
        let sent = deliver(&f.state, row, None).await;
        assert!(matches!(sent, Outcome::Sent { .. }), "{pref} scheduled ask: {sent:?}");
        assert_eq!(replied_in_place(&mut rx, &asked).await, Some(vec![vec![1]]));

        let picks = vec![vec![1]];
        let msg = Message { text: "SQLite", ask_picks: Some(&picks), key: None };
        let routed = route_live(&f.state, &f.ctx, &live, SendFollowup::Auto, msg).await.unwrap();
        assert_eq!(routed, None, "{pref} live ask");

        for sid in [&plain, &asked, &live] {
            assert!(ops_of(&f.pool, sid).await.is_empty(), "{pref}: no follow-up of {sid}");
        }
        cleanup(&f).await;
    }
}
