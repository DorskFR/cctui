use chrono::Utc;

use super::{Action, STUCK_SELECT, claim_attempt, plan};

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
    sqlx::query_as(STUCK_SELECT)
        .bind(super::LOOKBACK_SECS.to_string())
        .bind(super::BATCH)
        .bind(cctui_server_sessions::store::sessions::SessionRowStatus::names(
            cctui_server_sessions::store::sessions::SessionRowStatus::NOT_RESUMABLE,
        ))
        .bind(vec![machine])
        .bind(sid)
        .fetch_optional(pool)
        .await
        .unwrap()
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
    let no_capability: Vec<super::StuckRow> = sqlx::query_as(STUCK_SELECT)
        .bind(super::LOOKBACK_SECS.to_string())
        .bind(super::BATCH)
        .bind(cctui_server_sessions::store::sessions::SessionRowStatus::names(
            cctui_server_sessions::store::sessions::SessionRowStatus::NOT_RESUMABLE,
        ))
        .bind(Vec::<uuid::Uuid>::new())
        .bind(&sid)
        .fetch_all(&pool)
        .await
        .unwrap();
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
