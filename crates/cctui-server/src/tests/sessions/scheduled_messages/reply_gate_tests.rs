use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use axum::{Extension, Json};
use cctui_proto::adapter::AdapterCommand;
use cctui_proto::ws::DaemonFrameDown;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::{ClaimedRow, claim_one, deliver_due, settle};
use crate::host_tests::key_management_tx::{call, key};
use crate::state::AppState;
use cctui_server_kernel::auth::{AuthContext, Scope};

const READ_ONLY: &[Scope] = &[Scope::Read];
const SPAWN: &[Scope] = &[Scope::Read, Scope::Spawn];
const WRITE_NO_WAKE: &[Scope] = &[Scope::Read, Scope::Dispatch];
const ADMIN: &[Scope] = &[Scope::Read, Scope::Spawn, Scope::Admin];

fn caller(user_id: Uuid, scopes: &[Scope]) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: scopes.iter().copied().collect(),
        expires_at: None,
    }
}

async fn state(name: &str) -> Option<AppState> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some(AppState::for_test(pool))
}

async fn seed_owner(pool: &sqlx::PgPool, ceiling: &[Scope]) -> (Uuid, Uuid) {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("reply-gate-{uid}"))
        .bind(format!("hrg-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    set_ceiling(pool, uid, ceiling).await;
    let machine = Uuid::new_v4();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(machine)
        .bind(uid)
        .bind(format!("mkrg-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    (uid, machine)
}

async fn set_ceiling(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) {
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, scopes).await.unwrap();
}

async fn seed_session(pool: &sqlx::PgPool, owner: Uuid, machine: Uuid, tempo: &str) -> String {
    let sid = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id, tempo) VALUES ($1, $2, $3, $4, '/w', 'inactive', 'claude-code', $5)",
    )
    .bind(&sid)
    .bind(machine.to_string())
    .bind(machine)
    .bind(owner)
    .bind(tempo)
    .execute(pool)
    .await
    .unwrap();
    sid
}

fn daemon(state: &AppState, machine: Uuid) -> Receiver<DaemonFrameDown> {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    state.bus.register_daemon(machine, Uuid::new_v4(), tx);
    rx
}

fn replied(rx: &mut Receiver<DaemonFrameDown>) -> bool {
    matches!(
        rx.try_recv(),
        Ok(DaemonFrameDown::Command { command, .. })
            if matches!(*command, AdapterCommand::Reply { .. })
    )
}

async fn reply(state: &AppState, ctx: AuthContext, sid: &str) -> Result<(), StatusCode> {
    cctui_server_sessions::routes::sessions::send_message(
        State(state.clone()),
        Extension(ctx),
        None,
        Path(sid.to_owned()),
        Json(serde_json::from_value(serde_json::json!({ "content": "hi" })).unwrap()),
    )
    .await
    .map(|_| ())
    .map_err(|e| e.into_parts().0)
}

async fn say(
    state: &AppState,
    user: Uuid,
    sid: &str,
    turn: Uuid,
) -> Result<cctui_proto::api::SpawnResponse, StatusCode> {
    let body = serde_json::json!({ "content": "hi", "turn_id": turn });
    cctui_server_sessions::routes::sessions::send_message(
        State(state.clone()),
        Extension(caller(user, SPAWN)),
        None,
        Path(sid.to_owned()),
        Json(serde_json::from_value(body).unwrap()),
    )
    .await
    .map(|(_, Json(sent))| sent)
    .map_err(|e| e.into_parts().0)
}

#[tokio::test]
async fn a_message_sent_again_under_its_turn_reaches_the_agent_once() {
    let name = "a_message_sent_again_under_its_turn_reaches_the_agent_once";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let live = seed_session(&pool, owner, machine, "idle").await;
    let turn = Uuid::new_v4();

    let away = say(&state, owner, &live, turn).await.map(|sent| sent.command_id);
    assert_eq!(away, Err(StatusCode::SERVICE_UNAVAILABLE), "no daemon took it");

    let mut rx = daemon(&state, machine);
    let first = say(&state, owner, &live, turn).await.unwrap();
    assert!(replied(&mut rx), "the try that reached nobody does not count");
    let again = say(&state, owner, &live, turn).await.unwrap();
    assert_eq!((again.command_id, again.status), (first.command_id, first.status));
    assert!(rx.try_recv().is_err(), "the agent has it already");

    say(&state, owner, &live, Uuid::new_v4()).await.unwrap();
    assert!(replied(&mut rx), "the same words in another turn are another message");

    cctui_server_sessions::turn_dedupe::release_command(&pool, Uuid::new_v4(), first.command_id)
        .await
        .unwrap();
    say(&state, owner, &live, turn).await.unwrap();
    assert!(rx.try_recv().is_err(), "another machine has no say in it");
    cctui_server_sessions::turn_dedupe::release_command(&pool, machine, first.command_id)
        .await
        .unwrap();
    say(&state, owner, &live, turn).await.unwrap();
    assert!(replied(&mut rx), "the daemon refused it, so it may be sent again");
}

/// The daemon's refusal can be back before the server has noted the message as
/// sent.
#[tokio::test]
async fn a_message_refused_at_once_is_not_noted_as_delivered() {
    use cctui_server_sessions::turn_dedupe::{Claim, claim_for, confirm, release_command};
    let name = "a_message_refused_at_once_is_not_noted_as_delivered";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let live = seed_session(&pool, owner, machine, "idle").await;
    let (turn, command) = (Uuid::new_v4(), Uuid::new_v4());
    let claimed = claim_for(&pool, &live, turn, command).await.unwrap();
    assert!(matches!(claimed, Claim::Granted { token } if token == command));

    release_command(&pool, Uuid::new_v4(), command).await.unwrap();
    let held = claim_for(&pool, &live, turn, Uuid::new_v4()).await.unwrap();
    assert!(matches!(held, Claim::InFlight), "another machine has no say in it");
    release_command(&pool, machine, command).await.unwrap();
    assert_eq!(confirm(&pool, &live, turn, command, command).await.unwrap(), 0);

    let mut rx = daemon(&state, machine);
    let sent = say(&state, owner, &live, turn).await.unwrap();
    assert!(replied(&mut rx), "sent again, it reaches the daemon");
    let in_time = say(&state, owner, &live, turn).await.unwrap();
    assert_eq!(in_time.command_id, sent.command_id);
    assert!(rx.try_recv().is_err());
}

async fn queue(state: &AppState, sid: &str, user: Uuid) -> Uuid {
    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let (_, Json(resp)) = cctui_server_sessions::routes::scheduled_messages::schedule(
        state,
        &caller(user, SPAWN),
        sid,
        "later",
        &at,
    )
    .await
    .unwrap();
    resp.command_id
}

pub(super) async fn queue_state(pool: &sqlx::PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT CASE status WHEN 'pending' THEN 'scheduled' WHEN 'claimed' THEN 'sending' \
                WHEN 'delivered' THEN 'sent' ELSE status END, last_error \
         FROM inbox_events WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn due(state: &AppState, row: ClaimedRow) {
    let held = row.held();
    let outcome = deliver_due(state, row).await;
    let _ = settle(&state.pool, held, outcome).await.unwrap();
}

#[tokio::test]
async fn a_reply_that_wakes_the_worker_needs_spawn_a_live_one_does_not() {
    let name = "a_reply_that_wakes_the_worker_needs_spawn_a_live_one_does_not";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    let asleep = seed_session(&pool, owner, machine, "hibernated").await;
    let live = seed_session(&pool, owner, machine, "idle").await;

    let refused = reply(&state, caller(owner, READ_ONLY), &asleep).await;
    assert_eq!(refused, Err(StatusCode::FORBIDDEN));
    assert!(rx.try_recv().is_err(), "a refused reply never reaches the daemon");

    let scheduled = queue(&state, &asleep, owner).await;
    let send_now = cctui_server_sessions::routes::scheduled_messages::send_now(
        State(state.clone()),
        Extension(caller(owner, READ_ONLY)),
        Path((asleep.clone(), scheduled)),
    )
    .await
    .map_err(|e| e.into_parts().0);
    assert_eq!(send_now, Err(StatusCode::FORBIDDEN));
    assert!(rx.try_recv().is_err());
    assert_eq!(queue_state(&pool, scheduled).await.0, "scheduled", "left for its owner");

    assert_eq!(reply(&state, caller(owner, SPAWN), &asleep).await, Ok(()));
    assert!(replied(&mut rx), "a spawn key wakes the worker");

    assert_eq!(reply(&state, caller(owner, READ_ONLY), &live).await, Ok(()));
    assert!(replied(&mut rx), "typing into a live session is unchanged");
}

fn lazy_state(features: cctui_proto::features::FeatureSet) -> AppState {
    let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
    let mut state = AppState::for_test(pool);
    state.config.features = features;
    state
}

async fn send_at(state: &AppState, sid: &str, at: &str) -> cctui_server_kernel::error::AppError {
    let body = serde_json::json!({ "content": "later", "deliver_at": at });
    let sent = cctui_server_sessions::routes::sessions::send_message(
        State(state.clone()),
        Extension(caller(Uuid::new_v4(), SPAWN)),
        None,
        Path(sid.to_owned()),
        Json(serde_json::from_value(body).unwrap()),
    )
    .await;
    let Err(err) = sent else { panic!("a scheduled send must be refused here") };
    err
}

#[tokio::test]
async fn a_scheduled_send_is_rejected_when_scheduling_is_off() {
    use cctui_proto::features::{Feature, FeatureSet};
    let state = lazy_state(FeatureSet::all().without(Feature::Scheduling));
    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let err = send_at(&state, "s1", &at).await;
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert_eq!(err.message(), cctui_server_sessions::routes::sessions::SCHEDULING_OFF);
}

#[tokio::test]
async fn a_scheduled_send_takes_the_queue_path_when_scheduling_is_on() {
    let state = lazy_state(cctui_proto::features::FeatureSet::all());
    let err = send_at(&state, "s1", "tomorrow").await;
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert_ne!(err.message(), cctui_server_sessions::routes::sessions::SCHEDULING_OFF);
}

#[tokio::test]
async fn with_scheduling_off_a_send_goes_out_now_and_queues_nothing() {
    use cctui_proto::features::{Feature, FeatureSet};
    let name = "with_scheduling_off_a_send_goes_out_now_and_queues_nothing";
    let Some(mut state) = state(name).await else { return };
    state.config.features = FeatureSet::all().without(Feature::Scheduling);
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    let live = seed_session(&pool, owner, machine, "idle").await;

    assert_eq!(reply(&state, caller(owner, SPAWN), &live).await, Ok(()));
    assert!(replied(&mut rx), "a plain send is dispatched immediately");

    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let err = send_at(&state, &live, &at).await;
    assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    assert!(rx.try_recv().is_err(), "a rejected schedule is not sent now either");
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         WHERE l.key = 'session:' || $1::text",
    )
    .bind(&live)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn a_scheduled_redacted_span_is_stored_sealed_and_delivered_real() {
    let name = "a_scheduled_redacted_span_is_stored_sealed_and_delivered_real";
    let Some(state) = state(name).await else { return };
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    let live = seed_session(&pool, owner, machine, "idle").await;
    let content = "log in with <redacted>hunter2-xyz</redacted> please";
    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();

    let (_, Json(resp)) = cctui_server_sessions::routes::scheduled_messages::schedule(
        &state,
        &caller(owner, SPAWN),
        &live,
        content,
        &at,
    )
    .await
    .unwrap();
    let id = resp.command_id;
    let row: String =
        sqlx::query_scalar("SELECT row_to_json(e)::text FROM inbox_events e WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!row.contains("hunter2-xyz"), "plaintext stored: {row}");
    assert!(row.contains("log in with [REDACTED:user] please"), "{row}");

    let Json(listed) = cctui_server_sessions::routes::scheduled_messages::list(
        State(state.clone()),
        Path(live.clone()),
    )
    .await
    .unwrap();
    let shown = listed.iter().find(|m| m.id == id).expect("listed");
    assert_eq!(shown.body, "log in with [REDACTED:user] please");

    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, id).await.0, "sent");
    match rx.try_recv() {
        Ok(DaemonFrameDown::Command { command, .. }) => match *command {
            AdapterCommand::Reply { text, .. } => assert_eq!(text, content),
            other => panic!("expected a reply, got {other:?}"),
        },
        other => panic!("nothing delivered: {other:?}"),
    }
}

#[tokio::test]
async fn a_message_put_off_keeps_the_text_its_mask_hides() {
    let name = "a_message_put_off_keeps_the_text_its_mask_hides";
    let Some(state) = state(name).await else { return };
    cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let token = key(&pool, owner, SPAWN).await.token;
    let mut rx = daemon(&state, machine);
    let live = seed_session(&pool, owner, machine, "idle").await;
    let content = "log in with <redacted>hunter2-xyz</redacted> please";
    let shown = "log in with [REDACTED:user] please";
    let at = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let (_, Json(resp)) = cctui_server_sessions::routes::scheduled_messages::schedule(
        &state,
        &caller(owner, SPAWN),
        &live,
        content,
        &at,
    )
    .await
    .unwrap();
    let id = resp.command_id;
    let edit = async |body: serde_json::Value| {
        let uri = format!("/sessions/{live}/messages/scheduled/{id}");
        call(state.clone(), token.clone(), Method::PATCH, uri, Some(body)).await.0
    };

    let later = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
    let moved = edit(serde_json::json!({ "body": shown, "deliver_at": later })).await;
    assert_eq!(moved, StatusCode::NO_CONTENT);
    let reworded = edit(serde_json::json!({ "body": format!("{shown} now") })).await;
    assert_eq!(reworded, StatusCode::BAD_REQUEST, "the mask would be sent as it is");

    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    let Ok(DaemonFrameDown::Command { command, .. }) = rx.try_recv() else {
        panic!("nothing delivered")
    };
    let AdapterCommand::Reply { text, .. } = *command else { panic!("expected a reply") };
    assert_eq!(text, content);

    let again = "log in with <redacted>hunter3</redacted> please";
    let (_, Json(resp)) = cctui_server_sessions::routes::scheduled_messages::schedule(
        &state,
        &caller(owner, SPAWN),
        &live,
        content,
        &at,
    )
    .await
    .unwrap();
    let uri = format!("/sessions/{live}/messages/scheduled/{}", resp.command_id);
    let retyped = serde_json::json!({ "body": again });
    let (code, _) = call(state.clone(), token.clone(), Method::PATCH, uri, Some(retyped)).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let row = claim_one(&pool, &live, resp.command_id).await.unwrap().expect("claimed");
    due(&state, row).await;
    let Ok(DaemonFrameDown::Command { command, .. }) = rx.try_recv() else {
        panic!("nothing delivered")
    };
    let AdapterCommand::Reply { text, .. } = *command else { panic!("expected a reply") };
    assert_eq!(text, again, "a part written anew replaces the old one");
}

#[tokio::test]
async fn a_due_wake_is_refused_once_its_scheduler_lost_spawn() {
    let name = "a_due_wake_is_refused_once_its_scheduler_lost_spawn";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    let asleep = seed_session(&pool, owner, machine, "hibernated").await;
    let live = seed_session(&pool, owner, machine, "idle").await;
    let to_asleep = queue(&state, &asleep, owner).await;
    let to_live = queue(&state, &live, owner).await;
    let from_reader = queue(&state, &live, owner).await;
    set_ceiling(&pool, owner, WRITE_NO_WAKE).await;

    let row = claim_one(&pool, &asleep, to_asleep).await.unwrap().expect("claimed");
    due(&state, row).await;
    let (st, err) = queue_state(&pool, to_asleep).await;
    assert_eq!(st, "dead");
    assert!(err.is_some_and(|e| e.contains("spawn scope")), "the refusal is recorded");
    assert!(rx.try_recv().is_err(), "the worker is not woken");

    let row = claim_one(&pool, &live, to_live).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, to_live).await.0, "sent", "a live worker still gets it");
    assert!(replied(&mut rx));

    set_ceiling(&pool, owner, READ_ONLY).await;
    let row = claim_one(&pool, &live, from_reader).await.unwrap().expect("claimed");
    due(&state, row).await;
    let (st, err) = queue_state(&pool, from_reader).await;
    assert_eq!(st, "dead", "who may only read writes to no session");
    assert!(err.is_some_and(|e| e.contains("may not write")));
    assert!(rx.try_recv().is_err());

    set_ceiling(&pool, owner, SPAWN).await;
    let again = queue(&state, &asleep, owner).await;
    let row = claim_one(&pool, &asleep, again).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, again).await.0, "sent");
    assert!(replied(&mut rx), "with spawn the due message wakes the worker");
}

async fn set_disabled(pool: &sqlx::PgPool, uid: Uuid, disabled: bool) {
    sqlx::query("UPDATE users SET disabled_at = CASE WHEN $2 THEN now() END WHERE id = $1")
        .bind(uid)
        .bind(disabled)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_disabled_authors_due_message_stays_out_of_a_live_session() {
    let name = "a_disabled_authors_due_message_stays_out_of_a_live_session";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    let live = seed_session(&pool, owner, machine, "idle").await;
    let id = queue(&state, &live, owner).await;

    set_disabled(&pool, owner, true).await;
    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    let (st, err) = queue_state(&pool, id).await;
    assert_eq!(st, "dead");
    assert_eq!(err.as_deref(), Some(cctui_server_sessions::inbox::queued::OWNER_GONE));
    assert!(rx.try_recv().is_err(), "nothing reaches the session");

    set_disabled(&pool, owner, false).await;
    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, id).await.0, "sent");
    assert!(replied(&mut rx));
}

async fn author(pool: &sqlx::PgPool, id: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT user_id FROM inbox_events WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_reworded_message_goes_out_under_the_rights_of_whoever_reworded_it() {
    let name = "a_reworded_message_goes_out_under_the_rights_of_whoever_reworded_it";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, WRITE_NO_WAKE).await;
    let (admin, _) = seed_owner(&pool, ADMIN).await;
    let owner_key = key(&pool, owner, WRITE_NO_WAKE).await.token;
    let admin_key = key(&pool, admin, ADMIN).await.token;
    let mut rx = daemon(&state, machine);
    let asleep = seed_session(&pool, owner, machine, "hibernated").await;
    let at = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let edit = async |token: &str, method: Method, id: Uuid, body: Option<serde_json::Value>| {
        let uri = format!("/sessions/{asleep}/messages/scheduled/{id}");
        call(state.clone(), token.to_owned(), method, uri, body).await.0
    };

    let id = queue(&state, &asleep, admin).await;
    let words = serde_json::json!({ "body": "other words", "deliver_at": at });
    let edited = edit(&owner_key, Method::PATCH, id, Some(words)).await;
    assert_eq!(edited, StatusCode::NO_CONTENT, "the session's owner may reword it");
    let row = claim_one(&pool, &asleep, id).await.unwrap().expect("claimed");
    assert_eq!(row.body, "other words");
    due(&state, row).await;
    let (st, err) = queue_state(&pool, id).await;
    assert_eq!(st, "dead", "the owner may not wake the worker, so not in the admin's name either");
    assert!(err.is_some_and(|e| e.contains("spawn scope")));
    assert!(rx.try_recv().is_err());

    let moved = queue(&state, &asleep, admin).await;
    let time = serde_json::json!({ "body": "later", "deliver_at": at });
    let edited = edit(&owner_key, Method::PATCH, moved, Some(time)).await;
    assert_eq!(edited, StatusCode::NO_CONTENT);
    assert_eq!(author(&pool, moved).await, admin, "the same words keep their author");
    let row = claim_one(&pool, &asleep, moved).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, moved).await.0, "sent");
    assert!(replied(&mut rx));

    let cancelled = queue(&state, &asleep, admin).await;
    let gone = edit(&owner_key, Method::DELETE, cancelled, None).await;
    assert_eq!(gone, StatusCode::NO_CONTENT, "the owner cancels anybody's message");
    assert_eq!(queue_state(&pool, cancelled).await.0, "cancelled");

    let helped = queue(&state, &asleep, owner).await;
    let words = serde_json::json!({ "body": "an admin's words" });
    let edited = edit(&admin_key, Method::PATCH, helped, Some(words)).await;
    assert_eq!(edited, StatusCode::NO_CONTENT);
    assert_eq!(author(&pool, helped).await, admin);
}

#[tokio::test]
async fn a_former_admins_message_stays_out_of_another_users_live_session() {
    let name = "a_former_admins_message_stays_out_of_another_users_live_session";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let (admin, _) = seed_owner(&pool, ADMIN).await;
    let mut rx = daemon(&state, machine);
    let live = seed_session(&pool, owner, machine, "idle").await;
    let id = queue(&state, &live, admin).await;

    set_ceiling(&pool, admin, SPAWN).await;
    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, id).await.0, "dead");
    assert!(rx.try_recv().is_err());

    set_ceiling(&pool, admin, ADMIN).await;
    let row = claim_one(&pool, &live, id).await.unwrap().expect("claimed");
    due(&state, row).await;
    assert_eq!(queue_state(&pool, id).await.0, "sent");
    assert!(replied(&mut rx));
}

async fn archive_ago(pool: &sqlx::PgPool, sid: &str, secs: i32) {
    sqlx::query(
        "UPDATE sessions SET status = 'archived', archived_by = 'user', \
                archived_at = now() - make_interval(secs => $2) WHERE id = $1",
    )
    .bind(sid)
    .bind(f64::from(secs))
    .execute(pool)
    .await
    .unwrap();
}

/// Status, who archived it, and whether the next heartbeat names it for removal.
async fn shelf(pool: &sqlx::PgPool, machine: Uuid, sid: &str) -> (String, Option<String>, bool) {
    let (status, by) = sqlx::query_as("SELECT status, archived_by FROM sessions WHERE id = $1")
        .bind(sid)
        .fetch_one(pool)
        .await
        .unwrap();
    let job = [sid[..8].to_owned()];
    let named =
        cctui_server_sessions::targets::daemon::reconcile::archived_jobs(pool, machine, &job)
            .await
            .unwrap();
    (status, by, named.iter().any(|id| id == sid))
}

fn archived(named: bool) -> (String, Option<String>, bool) {
    ("archived".into(), Some("user".into()), named)
}

#[tokio::test]
async fn a_message_takes_its_session_out_of_the_archive_before_it_goes_out() {
    let name = "a_message_takes_its_session_out_of_the_archive_before_it_goes_out";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let sid = seed_session(&pool, owner, machine, "idle").await;
    archive_ago(&pool, &sid, 3600).await;
    assert_eq!(shelf(&pool, machine, &sid).await, archived(true));

    let away = reply(&state, caller(owner, SPAWN), &sid).await;
    assert_eq!(away, Err(StatusCode::SERVICE_UNAVAILABLE), "no daemon took it");
    assert_eq!(shelf(&pool, machine, &sid).await, archived(true), "archived as before");

    let mut rx = daemon(&state, machine);
    assert_eq!(reply(&state, caller(owner, SPAWN), &sid).await, Ok(()));
    assert!(replied(&mut rx));
    assert_eq!(shelf(&pool, machine, &sid).await, ("inactive".into(), None, false));
}

#[tokio::test]
async fn a_message_to_a_session_archived_a_moment_ago_is_refused() {
    let name = "a_message_to_a_session_archived_a_moment_ago_is_refused";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let mut rx = daemon(&state, machine);
    for secs in [1, 12, 35] {
        let sid = seed_session(&pool, owner, machine, "idle").await;
        archive_ago(&pool, &sid, secs).await;
        let refused = reply(&state, caller(owner, SPAWN), &sid).await;
        assert_eq!(refused, Err(StatusCode::CONFLICT), "{secs} s");
        assert_eq!(shelf(&pool, machine, &sid).await.0, "archived", "{secs} s");
        assert!(rx.try_recv().is_err(), "{secs} s: nothing reaches the daemon");
    }
}

#[tokio::test]
async fn a_key_that_may_not_archive_takes_nothing_out_of_the_archive() {
    use cctui_server_sessions::revival::{MAY_NOT_REVIVE, take_back};
    let name = "a_key_that_may_not_archive_takes_nothing_out_of_the_archive";
    let Some(state) = state(name).await else { return };
    let pool = state.pool.clone();
    let (owner, machine) = seed_owner(&pool, SPAWN).await;
    let sid = seed_session(&pool, owner, machine, "idle").await;
    assert!(take_back(&state, &sid, false).await.unwrap().is_none(), "it is not archived");
    archive_ago(&pool, &sid, 3600).await;
    let refused = take_back(&state, &sid, false).await.unwrap_err();
    assert_eq!((refused.status(), refused.message()), (StatusCode::CONFLICT, MAY_NOT_REVIVE));
    assert_eq!(shelf(&pool, machine, &sid).await, archived(true));
}
