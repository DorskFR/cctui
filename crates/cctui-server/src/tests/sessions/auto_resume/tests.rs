use chrono::Utc;

use cctui_server_kernel::test_support::with_isolated_database;

use super::{Action, claim_attempt, plan};

async fn seed_session(pool: &sqlx::PgPool, name: &str) -> String {
    let uid = uuid::Uuid::new_v4();
    let machine = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("{name}-{uid}"))
        .bind(format!("h-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(machine)
        .bind(uid)
        .bind(format!("mk-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2, $2, $3, '/w', 'active', 'claude-code')",
    )
    .bind(&sid)
    .bind(machine)
    .bind(uid)
    .execute(pool)
    .await
    .unwrap();
    sid
}

async fn message(pool: &sqlx::PgPool, sid: &str, role: &str, text: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2) RETURNING id")
        .bind(sid).bind(serde_json::json!({"role":role,"text":text}))
        .fetch_one(pool).await.unwrap()
}

async fn selected(pool: &sqlx::PgPool, sid: &str) -> Option<super::StuckRow> {
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id=$1")
        .bind(sid)
        .fetch_one(pool)
        .await
        .unwrap();
    super::stuck(pool, vec![machine], Some(sid)).await.unwrap().pop()
}

async fn opt_in(pool: &sqlx::PgPool, sid: &str) {
    sqlx::query("INSERT INTO user_settings(user_id, data) SELECT user_id, '{\"autoResumeOnConnectionLoss\":true}'::jsonb FROM sessions WHERE id=$1")
        .bind(sid).execute(pool).await.unwrap();
}

async fn bind_gateway(pool: &sqlx::PgPool, sid: &str, uid: uuid::Uuid) {
    let account = uuid::Uuid::new_v4();
    let provider = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO accounts(id,user_id,name) VALUES($1,$2,'auth-test')")
        .bind(account)
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO account_providers(id,user_id,provider,encrypted_refresh_token,account_id) VALUES($1,$2,'anthropic','test',$3)").bind(provider).bind(uid).bind(account).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO session_tokens(token_hash,session_id,account_id,revoked_at) VALUES($1,$2,$3,now())").bind(uuid::Uuid::new_v4().to_string()).bind(sid).bind(provider).execute(pool).await.unwrap();
}

#[tokio::test]
async fn login_error_requires_opt_in_and_stays_bounded_until_real_progress() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_resume_login") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let sid = seed_session(&pool, "login").await;
    let first = message(
        &pool,
        &sid,
        "assistant",
        "Please run /login · API Error: 401 Invalid bearer token",
    )
    .await;
    assert!(selected(&pool, &sid).await.is_none(), "default is opt-out");
    opt_in(&pool, &sid).await;
    assert!(selected(&pool, &sid).await.is_none(), "an unrelated local account is not recoverable");
    // A revoked gateway credential still proves the family binding needed
    // to mint a replacement; it is never reused as a credential.
    let uid: uuid::Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id=$1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    bind_gateway(&pool, &sid, uid).await;
    assert!(selected(&pool, &sid).await.unwrap().gateway_bound);
    let state = crate::state::AppState::for_test(pool.clone());
    assert!(
        !super::should_recover_gateway_auth(&state, &sid).await,
        "manual retry requires a capable daemon"
    );
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id=$1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    state.auth_recovery_daemons.insert(machine, ());
    sqlx::query("UPDATE user_settings SET data='{}'::jsonb WHERE user_id=$1")
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        super::should_recover_gateway_auth(&state, &sid).await,
        "an explicit retry does not need auto-resume opt-in"
    );
    sqlx::query("UPDATE user_settings SET data='{\"autoResumeOnConnectionLoss\":true}'::jsonb WHERE user_id=$1").bind(uid).execute(&pool).await.unwrap();
    let no_capability = super::stuck(&pool, Vec::new(), Some(&sid)).await.unwrap();
    assert!(no_capability.is_empty(), "old daemons must not receive a blind auth retry");
    assert!(claim_attempt(&pool, &sid, first, 1, None).await.unwrap());
    message(&pool, &sid, "user", "[cctui auto-resume attempt 1] continue").await;
    assert!(
        !super::should_recover_gateway_auth(&state, &sid).await,
        "a newer human message blocks manual stale error recovery"
    );
    assert!(selected(&pool, &sid).await.is_none(), "never replay past a later user message");
    let second = message(
        &pool,
        &sid,
        "assistant",
        "Please run /login · API Error: 401 Invalid bearer token again",
    )
    .await;
    let row = selected(&pool, &sid).await.unwrap();
    assert!(!row.made_progress, "an auto reply then another 401 is not success");
    let tracked =
        Some((row.tracked_event_id.unwrap(), row.tracked_attempts.unwrap(), Utc::now(), false));
    assert_eq!(plan(tracked, second, row.error_at, Utc::now()), Action::Fire { attempt: 2 });
    assert!(claim_attempt(&pool, &sid, second, 2, Some((first, 1))).await.unwrap());
    assert!(
        !claim_attempt(&pool, &sid, first, 1, Some((first, 1))).await.unwrap(),
        "a stale sweep cannot rewind the budget"
    );
    message(
        &pool,
        &sid,
        "assistant",
        "This session was automatically restarted after its process exited unexpectedly.",
    )
    .await;
    message(&pool, &sid, "assistant", "API Error: 401 Invalid bearer token after restart").await;
    assert!(!selected(&pool, &sid).await.unwrap().made_progress);
    message(&pool, &sid, "assistant", "The build completed successfully.").await;
    message(&pool, &sid, "assistant", "API Error: 401 Invalid bearer token").await;
    assert!(selected(&pool, &sid).await.unwrap().made_progress);
}

async fn seed_anthropic_account(pool: &sqlx::PgPool, user: uuid::Uuid) -> String {
    let account = uuid::Uuid::new_v4();
    let name = format!("acct-{account}");
    sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
        .bind(account)
        .bind(user)
        .bind(&name)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO account_providers \
           (id, user_id, account_id, provider, auth_scheme, encrypted_access_token) \
         VALUES ($1, $2, $3, 'anthropic', 'api_key', 'x')",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(user)
    .bind(account)
    .execute(pool)
    .await
    .unwrap();
    name
}

async fn token_valid(pool: &sqlx::PgPool, user: uuid::Uuid, sid: &str, token: &str) -> bool {
    let hash = cctui_server_kernel::auth::sha256_hex(token);
    cctui_server_dispatch::launch_credentials::token_valid(pool, user, sid, &hash)
        .await
        .unwrap()
        .expect("the session is the user's")
}

/// The daemon ends the session `completed` and its tokens are revoked, but the
/// worker lives on: it hits the gateway 401 and is seen two minutes later.
async fn end_while_live(state: &crate::state::AppState, sid: &str, machine: uuid::Uuid) {
    use cctui_proto::adapter::EndReason;
    use cctui_server_sessions::lifecycle::{NoopSessionEndJournal, persist_session_end};
    let pool = &state.pool;
    let uid: uuid::Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
        .bind(sid)
        .fetch_one(pool)
        .await
        .unwrap();
    let journal = NoopSessionEndJournal;
    let completed = EndReason::Completed;
    assert!(persist_session_end(pool, &journal, machine, uid, sid, &completed).await.unwrap());
    cctui_server_accounts::routes::gateway::revoke_session_tokens(state, sid).await;
    message(
        pool,
        sid,
        "assistant",
        "Please run /login · API Error: 401 cctui gateway rejected the session token: the \
         cctui_s_ credential is unknown, revoked, or not bound to an account.",
    )
    .await;
    sqlx::query(
        "UPDATE sessions SET ended_at = now() - interval '2 minutes', last_heartbeat = now() \
         WHERE id = $1",
    )
    .bind(sid)
    .execute(pool)
    .await
    .unwrap();
}

/// Send a user turn and return the `(recover_auth, env)` of the Reply the
/// daemon receives.
async fn next_turn(
    state: &crate::state::AppState,
    sid: &str,
    uid: uuid::Uuid,
    rx: &mut tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>,
) -> (bool, std::collections::BTreeMap<String, String>) {
    use axum::extract::{Path, State};
    use axum::{Extension, Json};
    use cctui_proto::adapter::AdapterCommand;
    use cctui_proto::ws::DaemonFrameDown;
    use cctui_server_kernel::auth::{AuthContext, Scope};
    let ctx = AuthContext {
        user_id: uid,
        key_id: uuid::Uuid::new_v4(),
        machine_id: None,
        scopes: [Scope::Read, Scope::Spawn, Scope::Dispatch].into_iter().collect(),
        expires_at: None,
    };
    let body = serde_json::json!({ "content": "logged in ?" });
    let _accepted = cctui_server_sessions::routes::sessions::send_message(
        State(state.clone()),
        Extension(ctx),
        None,
        Path(sid.to_owned()),
        Json(serde_json::from_value(body).unwrap()),
    )
    .await
    .unwrap();
    let Ok(DaemonFrameDown::Command { command, .. }) = rx.try_recv() else {
        panic!("the turn reaches the daemon")
    };
    let AdapterCommand::Reply { recover_auth, env, text, .. } = *command else {
        panic!("expected a reply")
    };
    assert_eq!(text, "logged in ?");
    (recover_auth, env)
}

#[tokio::test]
async fn live_worker_after_end_gets_fresh_token() {
    let name = "live_worker_after_end_gets_fresh_token";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let sid = seed_session(&pool, "live-after-end").await;
    let (uid, machine): (uuid::Uuid, uuid::Uuid) =
        sqlx::query_as("SELECT user_id, machine_uuid FROM sessions WHERE id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let account = seed_anthropic_account(&pool, uid).await;
    let state = crate::state::AppState::for_test(pool.clone());
    state.auth_recovery_daemons.insert(machine, ());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);

    let launched = cctui_server_accounts::routes::gateway::mint_session_env(
        &state,
        uid,
        &account,
        cctui_server_kernel::accounts_types::Family::Anthropic,
        &sid,
    )
    .await
    .unwrap();
    let held = launched["ANTHROPIC_AUTH_TOKEN"].clone();
    assert!(token_valid(&pool, uid, &sid, &held).await);
    end_while_live(&state, &sid, machine).await;
    assert!(!token_valid(&pool, uid, &sid, &held).await, "the end revoked the worker's token");
    assert!(
        super::should_recover_gateway_auth(&state, &sid).await,
        "a turn to an ended session whose worker is alive recovers its credential"
    );
    opt_in(&pool, &sid).await;
    assert!(selected(&pool, &sid).await.is_some(), "auto-resume sees the live ended session");

    let mut frames = state.bus.subscribe_server();
    let ids = std::slice::from_ref(&sid);
    let revived = cctui_server_sessions::lifecycle::revive_live_after_end(&pool, &state.bus, ids)
        .await
        .unwrap();
    assert_eq!(revived, ids);
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "active");
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), frames.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(event.json.contains("session.resumed"), "{}", event.json);
    let origin = cctui_server_sessions::lifecycle::LIVE_AFTER_END;
    assert!(event.json.contains(origin), "{}", event.json);

    let (recover_auth, env) = next_turn(&state, &sid, uid, &mut rx).await;
    assert!(recover_auth, "the daemon re-keys the live worker before delivering the turn");
    let fresh = &env["ANTHROPIC_AUTH_TOKEN"];
    assert_ne!(fresh, &held);
    assert!(token_valid(&pool, uid, &sid, fresh).await, "the turn carries a live credential");
    assert!(!token_valid(&pool, uid, &sid, &held).await, "a revoked token is never resurrected");
}

const REFUSED: &str = "Please run /login · API Error: 401 cctui accepted the session token, but the \
                       upstream LLM provider returned 401 for the bound account's OAuth credentials.";

async fn owner(pool: &sqlx::PgPool, sid: &str) -> (uuid::Uuid, uuid::Uuid) {
    sqlx::query_as("SELECT user_id, machine_uuid FROM sessions WHERE id = $1")
        .bind(sid)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn set_refused(pool: &sqlx::PgPool, sid: &str, refused: bool) {
    sqlx::query(
        "UPDATE account_providers SET needs_reauth = $2 \
         WHERE id IN (SELECT account_id FROM session_tokens WHERE session_id = $1)",
    )
    .bind(sid)
    .bind(refused)
    .execute(pool)
    .await
    .unwrap();
}

/// A session that stopped on a refused account whose sign-in is back.
async fn seed_refused(pool: &sqlx::PgPool, name: &str) -> String {
    let sid = seed_session(pool, name).await;
    bind_gateway(pool, &sid, owner(pool, &sid).await.0).await;
    message(pool, &sid, "user", "Build it").await;
    message(pool, &sid, "assistant", REFUSED).await;
    sid
}

async fn make_due(pool: &sqlx::PgPool, sid: &str) {
    sqlx::query("UPDATE session_auto_resume SET next_attempt_at = now() WHERE session_id = $1")
        .bind(sid)
        .execute(pool)
        .await
        .unwrap();
}

async fn attempts(pool: &sqlx::PgPool, sid: &str) -> Option<i32> {
    sqlx::query_scalar("SELECT attempts FROM session_auto_resume WHERE session_id = $1")
        .bind(sid)
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_refused_session_waits_for_the_sign_in_and_needs_no_setting() {
    let Some(url) = cctui_server_kernel::test_support::db_url("refused_waits") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let sid = seed_refused(&pool, "refused").await;
    set_refused(&pool, &sid, true).await;
    assert!(selected(&pool, &sid).await.is_none(), "the account is still refused");
    set_refused(&pool, &sid, false).await;
    assert!(selected(&pool, &sid).await.unwrap().refused);

    sqlx::query(
        "UPDATE stream_events SET created_at = now() - interval '23 hours' WHERE session_id = $1",
    )
    .bind(&sid)
    .execute(&pool)
    .await
    .unwrap();
    assert!(selected(&pool, &sid).await.is_some(), "a night without a sign-in");
    sqlx::query(
        "UPDATE stream_events SET created_at = now() - interval '25 hours' WHERE session_id = $1",
    )
    .bind(&sid)
    .execute(&pool)
    .await
    .unwrap();
    assert!(selected(&pool, &sid).await.is_none(), "too old");

    let talks = seed_session(&pool, "talks").await;
    bind_gateway(&pool, &talks, owner(&pool, &talks).await.0).await;
    message(&pool, &talks, "assistant", &format!("The log says: {REFUSED}")).await;
    assert!(selected(&pool, &talks).await.is_none(), "an answer about the error is no stop");
}

#[tokio::test]
async fn a_refused_session_its_person_went_on_with_is_left_alone() {
    let Some(url) = cctui_server_kernel::test_support::db_url("refused_went_on") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    for (role, text) in [("user", "never mind"), ("assistant", "Done.")] {
        let sid = seed_refused(&pool, role).await;
        assert!(selected(&pool, &sid).await.is_some());
        message(&pool, &sid, role, text).await;
        assert!(selected(&pool, &sid).await.is_none(), "{role}");
    }
    for kind in ["session.killed", "session.interrupted"] {
        let sid = seed_refused(&pool, kind).await;
        sqlx::query(
            "INSERT INTO events(session_id,kind,actor,summary) VALUES($1,$2,'user','stop')",
        )
        .bind(&sid)
        .bind(kind)
        .execute(&pool)
        .await
        .unwrap();
        assert!(selected(&pool, &sid).await.is_none(), "{kind}");
    }
    let sid = seed_refused(&pool, "archived").await;
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
    assert!(selected(&pool, &sid).await.is_none(), "archived");
}

#[tokio::test]
async fn a_scheduled_run_goes_on_only_while_no_later_run_began() {
    let Some(url) = cctui_server_kernel::test_support::db_url("refused_schedule") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let (old, new) = (seed_refused(&pool, "old").await, seed_refused(&pool, "new").await);
    let uid = owner(&pool, &old).await.0;
    let lane: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO inbox_lanes (user_id, key) VALUES ($1, 'hourly') RETURNING id",
    )
    .bind(uid)
    .fetch_one(&pool)
    .await
    .unwrap();
    let run = |id: &'static str, status: &'static str, session: Option<String>| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO inbox_events \
                   (lane_id, user_id, source, source_id, body, status, delivered_session_id) \
                 VALUES ($1, $2, 'schedule', $3, 'run', $4, $5)",
            )
            .bind(lane)
            .bind(uid)
            .bind(id)
            .bind(status)
            .bind(session)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    run("15:00", "delivered", Some(old.clone())).await;
    run("16:00", "cancelled", None).await;
    assert!(selected(&pool, &old).await.is_some(), "a skipped run did not begin");
    run("17:00", "delivered", Some(new.clone())).await;
    assert!(selected(&pool, &old).await.is_none(), "the later run does the work");
    assert!(selected(&pool, &new).await.is_some(), "the last run goes on");
}

#[tokio::test]
async fn a_renewed_sign_in_wakes_each_session_once_at_its_own_moment() {
    use cctui_proto::adapter::AdapterCommand;
    use cctui_proto::ws::DaemonFrameDown;
    // A sweep takes every session: not in the database the other tests use.
    with_isolated_database("refused_once", |pool| async move {
        crate::db::migrate(&pool, true).await.unwrap();
        let sid = seed_refused(&pool, "once").await;
        let (_, machine) = owner(&pool, &sid).await;
        let state = crate::state::AppState::for_test(pool.clone());

        super::sweep(&state).await;
        assert_eq!(attempts(&pool, &sid).await, Some(0), "the first look only picks a moment");
        let wait: f64 = sqlx::query_scalar(
            "SELECT extract(epoch FROM next_attempt_at - updated_at)::float8 \
         FROM session_auto_resume WHERE session_id = $1",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!((0.0..=f64::from(super::SPREAD_SECS)).contains(&wait), "{wait}");

        make_due(&pool, &sid).await;
        super::sweep(&state).await;
        assert_eq!(attempts(&pool, &sid).await, Some(0), "a machine that is away keeps the try");

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);
        make_due(&pool, &sid).await;
        super::sweep(&state).await;
        let Ok(DaemonFrameDown::Command { command, .. }) = rx.try_recv() else {
            panic!("the session is woken")
        };
        let AdapterCommand::Reply { text, recover_auth, .. } = *command else { panic!("a reply") };
        assert!(text.contains("is signed in again"), "{text}");
        assert!(!recover_auth, "the worker's own credential was never the fault");
        assert_eq!(attempts(&pool, &sid).await, Some(1));

        message(&pool, &sid, "user", &text).await;
        message(&pool, &sid, "assistant", &format!("{REFUSED} Again.")).await;
        assert!(selected(&pool, &sid).await.is_none(), "refused again at once: no second try");
        message(&pool, &sid, "user", "go on").await;
        message(&pool, &sid, "assistant", "Built.").await;
        message(&pool, &sid, "assistant", &format!("{REFUSED} Later.")).await;
        assert!(selected(&pool, &sid).await.is_some(), "a later stop has its own try");
    })
    .await;
}

#[tokio::test]
async fn a_start_held_up_by_a_second_refusal_is_spread_anew() {
    // A sweep takes every session: not in the database the other tests use.
    with_isolated_database("refused_stale", |pool| async move {
    crate::db::migrate(&pool, true).await.unwrap();
    let sid = seed_refused(&pool, "stale").await;
    let (_, machine) = owner(&pool, &sid).await;
    let state = crate::state::AppState::for_test(pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);
    super::sweep(&state).await;
    sqlx::query("UPDATE session_auto_resume SET next_attempt_at = now() - interval '10 minutes' WHERE session_id = $1")
        .bind(&sid).execute(&pool).await.unwrap();
    super::sweep(&state).await;
    assert!(rx.try_recv().is_err(), "not at once with all the others");
    let ahead: bool = sqlx::query_scalar(
        "SELECT next_attempt_at >= updated_at FROM session_auto_resume WHERE session_id = $1",
    )
    .bind(&sid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(ahead);
    })
    .await;
}

#[tokio::test]
async fn the_owner_hears_of_a_signed_out_account_until_it_is_signed_in() {
    use cctui_server_kernel::accounts_types::CredentialContext;
    let Some(url) = cctui_server_kernel::test_support::db_url("signed_out_wiring") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let sid = seed_session(&pool, "signed-out").await;
    let (uid, _) = owner(&pool, &sid).await;
    bind_gateway(&pool, &sid, uid).await;
    let provider: uuid::Uuid =
        sqlx::query_scalar("SELECT account_id FROM session_tokens WHERE session_id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
    let state = crate::state::AppState::for_test(pool.clone());
    let reaches = async |settled: bool| {
        for _ in 0..200 {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM notifications WHERE user_id = $1 \
                   AND subject_kind = 'signed_out' AND (state = 'resolved') = $2)",
            )
            .bind(uid)
            .bind(settled)
            .fetch_one(&pool)
            .await
            .unwrap();
            if found {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    };
    state.account_signed_out(provider);
    assert!(reaches(false).await, "told");
    state.account_signed_in(provider);
    assert!(reaches(true).await, "settled");
}
