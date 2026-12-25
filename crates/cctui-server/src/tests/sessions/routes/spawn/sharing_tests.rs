use axum::http::StatusCode;
use uuid::Uuid;

use super::spawn_share_tests::{SPAWNER, caller, seed_machine, seed_user, share};
use crate::state::AppState;
use cctui_server_sessions::routes::spawn::sharing::{self, ENTITLEMENT_TERMS};

fn request(machine: Uuid, adapter: &str) -> cctui_proto::api::SpawnRequest {
    serde_json::from_value(serde_json::json!({
        "machine_id": machine.to_string(),
        "working_dir": "/w",
        "adapter_id": adapter,
        "permission_mode": "yolo",
    }))
    .unwrap()
}

async fn count(pool: &sqlx::PgPool, sql: &'static str, machine: Uuid) -> i64 {
    sqlx::query_scalar(sql).bind(machine).fetch_one(pool).await.unwrap()
}

const CONFIRMATIONS_ON: &str =
    "SELECT count(*) FROM harness_sharing_confirmations WHERE machine_id = $1";
const SESSIONS_ON: &str = "SELECT count(*) FROM sessions WHERE machine_uuid = $1";
const LAUNCHES_ON: &str = "SELECT count(*) FROM machine_launches WHERE machine_id = $1";
const INTENTS_OF: &str = "SELECT count(*) FROM session_spawner_intents WHERE user_id = $1";

async fn validate(
    state: &AppState,
    user: Uuid,
    req: &cctui_proto::api::SpawnRequest,
) -> Result<(), (StatusCode, String)> {
    super::validate_spawn(state, &caller(user, SPAWNER), req, Uuid::new_v4())
        .await
        .map(|_| ())
        .map_err(|(code, body)| (code, body.0.error))
}

async fn cleanup(pool: &sqlx::PgPool, machines: &[Uuid]) {
    for machine in machines {
        sqlx::query("DELETE FROM machines WHERE id = $1").bind(machine).execute(pool).await.ok();
    }
}

#[tokio::test]
async fn a_cross_owner_antigravity_spawn_without_confirmation_is_refused() {
    let name = "a_cross_owner_antigravity_spawn_without_confirmation_is_refused";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());

    let (code, error) =
        validate(&state, grantee, &request(machine, "antigravity")).await.unwrap_err();
    assert_eq!(code, StatusCode::PRECONDITION_REQUIRED);
    assert!(error.contains(ENTITLEMENT_TERMS), "{error}");
    assert!(error.contains(sharing::SHARING_CONFIRM_HEADER), "{error}");

    validate(&state, owner, &request(machine, "antigravity")).await.expect("the owner's own login");
    validate(&state, grantee, &request(machine, "gemini")).await.expect("not a personal login");
    cleanup(&pool, &[machine]).await;
}

#[tokio::test]
async fn a_confirmed_cross_owner_spawn_proceeds_and_the_confirmation_is_recorded() {
    let name = "a_confirmed_cross_owner_spawn_proceeds_and_the_confirmation_is_recorded";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let req = request(machine, "antigravity");
    let id = machine.to_string();

    sharing::confirm(&state, &caller(grantee, SPAWNER), &req, Some(&id)).await.unwrap();
    let (user_id, machine_owner, harness, fresh): (Uuid, Uuid, String, bool) = sqlx::query_as(
        "SELECT user_id, machine_owner, harness, confirmed_at > now() - interval '1 minute' \
         FROM harness_sharing_confirmations WHERE machine_id = $1",
    )
    .bind(machine)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (user_id, machine_owner, harness.as_str(), fresh),
        (grantee, owner, "antigravity", true)
    );

    validate(&state, grantee, &req).await.expect("a confirmed spawn proceeds");
    sharing::confirm(&state, &caller(grantee, SPAWNER), &req, Some(&id)).await.unwrap();
    assert_eq!(count(&pool, CONFIRMATIONS_ON, machine).await, 1, "re-confirming refreshes");
    cleanup(&pool, &[machine]).await;
}

#[tokio::test]
async fn a_changed_machine_or_owner_asks_for_confirmation_again() {
    let name = "a_changed_machine_or_owner_asks_for_confirmation_again";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let new_owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let first = seed_machine(&pool, owner).await;
    let second = seed_machine(&pool, owner).await;
    share(&pool, first, grantee, "spawn").await;
    share(&pool, second, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let on_first = request(first, "antigravity");
    let id = first.to_string();
    sharing::confirm(&state, &caller(grantee, SPAWNER), &on_first, Some(&id)).await.unwrap();
    validate(&state, grantee, &on_first).await.expect("confirmed");

    let (code, _) = validate(&state, grantee, &request(second, "antigravity")).await.unwrap_err();
    assert_eq!(code, StatusCode::PRECONDITION_REQUIRED, "another machine asks again");

    sqlx::query("UPDATE machines SET user_id = $2 WHERE id = $1")
        .bind(first)
        .bind(new_owner)
        .execute(&pool)
        .await
        .unwrap();
    let (code, _) = validate(&state, grantee, &on_first).await.unwrap_err();
    assert_eq!(code, StatusCode::PRECONDITION_REQUIRED, "a new owner asks again");
    cleanup(&pool, &[first, second]).await;
}

/// Cancelling the warning means the spawn is never resent: the refused
/// request left no session, launch, intent or confirmation behind, and a
/// confirmation naming another machine records nothing.
#[tokio::test]
async fn a_cancelled_confirmation_leaves_nothing_spawned_or_recorded() {
    let name = "a_cancelled_confirmation_leaves_nothing_spawned_or_recorded";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let req = request(machine, "antigravity");

    let refused = super::dispatch_spawn(
        &state,
        &caller(grantee, SPAWNER),
        req.clone(),
        Vec::new(),
        Vec::new(),
    )
    .await;
    assert_eq!(refused.err().map(|(code, _)| code), Some(StatusCode::PRECONDITION_REQUIRED));

    let elsewhere = Uuid::new_v4().to_string();
    let (code, _) = sharing::confirm(&state, &caller(grantee, SPAWNER), &req, Some(&elsewhere))
        .await
        .unwrap_err();
    assert_eq!(code, StatusCode::BAD_REQUEST);

    for (what, sql) in
        [("sessions", SESSIONS_ON), ("launches", LAUNCHES_ON), ("confirmations", CONFIRMATIONS_ON)]
    {
        assert_eq!(count(&pool, sql, machine).await, 0, "{what}");
    }
    assert_eq!(count(&pool, INTENTS_OF, grantee).await, 0, "no spawn intent was written");
    cleanup(&pool, &[machine]).await;
}

#[tokio::test]
async fn a_launch_carrying_the_confirmation_records_it_and_proceeds() {
    let name = "a_launch_carrying_the_confirmation_records_it_and_proceeds";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let me = caller(grantee, SPAWNER);
    let id = machine.to_string();
    let agy = Some("antigravity");

    let (code, _) = sharing::require_confirmed(&state, &me, &id, agy, None).await.unwrap_err();
    assert_eq!(code, StatusCode::PRECONDITION_REQUIRED);
    let elsewhere = Uuid::new_v4().to_string();
    let (code, _) =
        sharing::require_confirmed(&state, &me, &id, agy, Some(&elsewhere)).await.unwrap_err();
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(count(&pool, CONFIRMATIONS_ON, machine).await, 0);

    sharing::require_confirmed(&state, &me, &id, agy, Some(&id)).await.expect("confirmed");
    assert_eq!(count(&pool, CONFIRMATIONS_ON, machine).await, 1);
    sharing::require_confirmed(&state, &me, &id, agy, None).await.expect("already confirmed");
    sharing::require_confirmed(&state, &me, &id, None, None).await.expect("default harness");
    cleanup(&pool, &[machine]).await;
}

/// The daemon's own call: a session the grantee started asks for a child.
async fn child_of(
    state: &AppState,
    machine: Uuid,
    parent: &str,
    adapter: &str,
) -> cctui_server_kernel::error::AppError {
    let token = format!("cctui_{}", Uuid::new_v4().simple());
    sqlx::query("UPDATE machines SET key_hash = $2 WHERE id = $1")
        .bind(machine)
        .bind(cctui_server_kernel::auth::sha256_hex(&token))
        .execute(&state.pool)
        .await
        .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    cctui_server_sessions::routes::spawn_child::spawn_child(
        axum::extract::State(state.clone()),
        headers,
        axum::extract::Path(parent.to_owned()),
        axum::Json(cctui_proto::api::SpawnChildRequest {
            adapter: adapter.to_owned(),
            prompt: "review this".to_owned(),
            ..cctui_proto::api::SpawnChildRequest::default()
        }),
    )
    .await
    .map(|_| ())
    .expect_err("no capability lets this parent start one")
}

#[tokio::test]
async fn a_child_on_another_users_personal_login_needs_the_spawners_confirmation() {
    let name = "a_child_on_another_users_personal_login_needs_the_spawners_confirmation";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let mut parents = Vec::new();
    for spawner in [grantee, owner] {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, spawned_by, \
             working_dir, status) VALUES ($1, $2, $2, $3, $4, '/w', 'active')",
        )
        .bind(&id)
        .bind(machine)
        .bind(owner)
        .bind(spawner)
        .execute(&pool)
        .await
        .unwrap();
        // The child is refused either way: only what asks for the confirmation counts.
        let none = cctui_proto::api::SpawnCapability::default();
        cctui_server_kernel::store::spawn_capabilities::upsert(&pool, &id, &none).await.unwrap();
        parents.push(id);
    }
    let (theirs, owners) = (&parents[0], &parents[1]);

    let refused = child_of(&state, machine, theirs, "antigravity").await;
    assert_eq!(refused.status(), StatusCode::PRECONDITION_REQUIRED, "{refused}");
    let gemini = child_of(&state, machine, theirs, "gemini").await;
    assert_ne!(gemini.status(), StatusCode::PRECONDITION_REQUIRED, "not a personal login");
    let own = child_of(&state, machine, owners, "antigravity").await;
    assert_ne!(own.status(), StatusCode::PRECONDITION_REQUIRED, "the owner's own login");

    let req = request(machine, "antigravity");
    let id = machine.to_string();
    sharing::confirm(&state, &caller(grantee, SPAWNER), &req, Some(&id)).await.unwrap();
    let confirmed = child_of(&state, machine, theirs, "antigravity").await;
    assert_ne!(confirmed.status(), StatusCode::PRECONDITION_REQUIRED, "{confirmed}");

    sqlx::query("DELETE FROM sessions WHERE id = ANY($1)").bind(&parents).execute(&pool).await.ok();
    cleanup(&pool, &[machine]).await;
}

async fn agy_preset(pool: &sqlx::PgPool, user: Uuid, machine: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO presets (user_id, name, prompt, machine_id, working_dir, adapter_id) \
         VALUES ($1, $2, 'triage', $3, '/w', 'antigravity') RETURNING id",
    )
    .bind(user)
    .bind(format!("agy-{}", Uuid::new_v4()))
    .bind(machine)
    .fetch_one(pool)
    .await
    .unwrap()
}

const RUNS_OF: &str = "SELECT count(*) FROM inbox_events WHERE user_id = $1";

#[tokio::test]
async fn a_preset_run_on_another_users_personal_login_asks_before_queueing() {
    let name = "a_preset_run_on_another_users_personal_login_asks_before_queueing";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner = seed_user(&pool).await;
    let grantee = seed_user(&pool).await;
    let machine = seed_machine(&pool, owner).await;
    share(&pool, machine, grantee, "spawn").await;
    let state = AppState::for_test(pool.clone());
    let me = caller(grantee, SPAWNER);
    let preset = agy_preset(&pool, grantee, machine).await;
    let run = cctui_server_sessions::routes::presets::run_confirmed;

    let refused = run(&state, &me, preset, None).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::PRECONDITION_REQUIRED);
    assert_eq!(count(&pool, RUNS_OF, grantee).await, 0, "a refused run queues nothing");

    let id = machine.to_string();
    let (code, _) = run(&state, &me, preset, Some(&id)).await.expect("confirmed run");
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(count(&pool, CONFIRMATIONS_ON, machine).await, 1);
    assert_eq!(count(&pool, RUNS_OF, grantee).await, 1);

    sqlx::query("DELETE FROM presets WHERE id = $1").bind(preset).execute(&pool).await.ok();
    cleanup(&pool, &[machine]).await;
}
