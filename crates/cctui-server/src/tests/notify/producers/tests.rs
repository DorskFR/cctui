use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use cctui_proto::api::outcome::{OutcomeSource, OutcomeStatus, SessionOutcome};
use cctui_proto::api::{
    AddUserActionRequest, UserActionKind, UserActionResolver, UserActionStatus,
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::outcome_declared;
use crate::state::AppState;
use cctui_server_accounts::routes::device_auth::PeerAddr;
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::test_support::seed_session;
use cctui_server_notify::notify::store::{self, Edge, NotificationRecord, Routing};
use cctui_server_notify::routes::user_actions::{self, Ticked};

async fn state(name: &str) -> Option<AppState> {
    let url = crate::routes::gateway::test_db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(6)
        .connect(&url)
        .await
        .expect("connect test db");
    Some(AppState::for_test(pool))
}

fn request(title: &str, blocking: bool) -> AddUserActionRequest {
    AddUserActionRequest {
        title: title.to_owned(),
        detail: Some("plug it in".to_owned()),
        kind: UserActionKind::Action,
        blocking,
        ..Default::default()
    }
}

async fn add(state: &AppState, sid: &str, title: &str, blocking: bool) -> Uuid {
    let result = user_actions::add(state, sid, &request(title, blocking)).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    result.added.unwrap()
}

async fn notices_for(pool: &PgPool, action_id: Uuid) -> Vec<NotificationRecord> {
    sqlx::query_as(
        "SELECT * FROM notifications WHERE subject_kind = 'user_action' AND subject_id = $1",
    )
    .bind(action_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn notice_for(pool: &PgPool, action_id: Uuid) -> NotificationRecord {
    let mut all = notices_for(pool, action_id).await;
    assert_eq!(all.len(), 1, "one notification per user action");
    all.remove(0)
}

async fn action_row(pool: &PgPool, id: Uuid) -> (String, Option<String>, Option<String>) {
    sqlx::query_as("SELECT status, resolved_by, note FROM session_user_actions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[allow(dead_code)]
struct DecisionEvent {
    source: String,
    lane: String,
    parent: Option<String>,
    payload: Value,
}

async fn decision_events(pool: &PgPool, notification_id: Uuid) -> Vec<DecisionEvent> {
    let rows: Vec<(String, String, Option<String>, Value)> = sqlx::query_as(
        "SELECT e.source, l.key, e.parent_session_id, e.payload FROM inbox_events e \
         JOIN inbox_lanes l ON l.id = e.lane_id WHERE e.source_id = $1",
    )
    .bind(notification_id.to_string())
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(source, lane, parent, payload)| DecisionEvent { source, lane, parent, payload })
        .collect()
}

fn needs_input(sid: &str) -> SessionOutcome {
    SessionOutcome {
        id: Uuid::new_v4(),
        session_id: sid.to_owned(),
        dispatch_id: None,
        turn_seq: None,
        status: OutcomeStatus::NeedsInput,
        headline: "Ship release 1.2?".to_owned(),
        body: Some("All checks green.".to_owned()),
        evidence: Vec::new(),
        source: OutcomeSource::Tool,
        created_at: Utc::now(),
    }
}

async fn approval_for(pool: &PgPool, sid: &str) -> NotificationRecord {
    outcome_declared(pool, Routing::default(), &needs_input(sid)).await.unwrap().unwrap()
}

#[tokio::test]
async fn ticking_a_user_action_resolves_its_notification() {
    let Some(state) = state("producer_user_action_agent_tick").await else { return };
    let (_, sid) = seed_session(&state.pool, "producer-ua-agent").await;
    let id = add(&state, &sid, "Plug the yubikey", true).await;
    let by = UserActionResolver::Agent;
    let ticked =
        user_actions::tick(&state, &sid, id, UserActionStatus::Done, None, by).await.unwrap();
    assert!(matches!(ticked, Ticked::Applied(_)));

    let n = notice_for(&state.pool, id).await;
    assert_eq!(n.state, "resolved");
    assert_eq!(n.resolved_reason.as_deref(), Some("subject_closed"));
    assert!(decision_events(&state.pool, n.id).await.is_empty(), "the agent already knows");
}

#[tokio::test]
async fn a_user_tick_on_a_blocking_action_answers_its_notification_in_the_same_transaction() {
    let Some(state) = state("producer_user_action_user_tick").await else { return };
    let (_, sid) = seed_session(&state.pool, "producer-ua-user").await;
    let id = add(&state, &sid, "Plug the yubikey", true).await;
    user_actions::tick(
        &state,
        &sid,
        id,
        UserActionStatus::Done,
        Some("plugged"),
        UserActionResolver::User,
    )
    .await
    .unwrap();

    let n = notice_for(&state.pool, id).await;
    assert_eq!((n.state.as_str(), n.decision.as_deref()), ("acted", Some("done")));
    let events = decision_events(&state.pool, n.id).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["subject"], json!({ "kind": "user_action", "id": id }));
    assert_eq!(events[0].payload["note"], "plugged");
}

#[tokio::test]
async fn acting_on_the_notification_ticks_the_user_action() {
    let Some(state) = state("producer_act_ticks_user_action").await else { return };
    let (u, sid) = seed_session(&state.pool, "producer-act-tick").await;
    let id = add(&state, &sid, "Plug the yubikey", true).await;
    let n = notice_for(&state.pool, id).await;

    let edge = Edge::Act { action: "dropped", note: Some("no key"), channel: "web", by: Some(u) };
    let acted = store::act(&state.pool, n.id, edge).await.unwrap().unwrap();
    assert!(acted.transition.applied);
    assert_eq!(acted.ticked_session.as_deref(), Some(sid.as_str()));
    assert!(acted.decision_lane.is_some());
    assert_eq!(
        action_row(&state.pool, id).await,
        ("dropped".to_owned(), Some("user".to_owned()), Some("no key".to_owned()))
    );

    let by = UserActionResolver::Agent;
    let late =
        user_actions::tick(&state, &sid, id, UserActionStatus::Done, None, by).await.unwrap();
    assert!(matches!(late, Ticked::AlreadyResolved(..)));
    assert_eq!(notice_for(&state.pool, id).await.state, "acted");
    assert_eq!(decision_events(&state.pool, n.id).await.len(), 1);
}

#[tokio::test]
async fn an_answer_after_the_notice_expired_still_reaches_the_agent() {
    let Some(state) = state("producer_user_action_late").await else { return };
    let (_, sid) = seed_session(&state.pool, "producer-ua-late").await;
    let tick = async |id, by| {
        user_actions::tick(&state, &sid, id, UserActionStatus::Done, Some("plugged"), by)
            .await
            .unwrap()
    };
    for (title, blocking, by, events) in [
        ("Plug the yubikey", true, UserActionResolver::User, 1),
        ("Look at the colours", false, UserActionResolver::User, 0),
        ("Never mind", true, UserActionResolver::Agent, 0),
    ] {
        let id = add(&state, &sid, title, blocking).await;
        let first = notice_for(&state.pool, id).await;
        store::act(&state.pool, first.id, Edge::Expire).await.unwrap().unwrap();
        assert_eq!(decision_events(&state.pool, first.id).await.len(), usize::from(blocking));

        assert!(matches!(tick(id, by).await, Ticked::Applied(_)));
        let mut told = Vec::new();
        for n in notices_for(&state.pool, id).await.iter().filter(|n| n.id != first.id) {
            assert_eq!((n.state.as_str(), n.decision.as_deref()), ("acted", Some("done")));
            told.extend(decision_events(&state.pool, n.id).await);
        }
        assert_eq!(told.len(), events, "{title}");
        assert!(told.iter().all(|e| e.payload["note"] == "plugged"));
        assert_eq!(decision_events(&state.pool, first.id).await.len(), usize::from(blocking));
    }
}

#[tokio::test]
async fn a_message_of_the_user_closes_the_approval_it_answers() {
    let Some(state) = state("producer_approval_answered").await else { return };
    let (_, sid) = seed_session(&state.pool, "producer-answered").await;
    let n = approval_for(&state.pool, &sid).await;
    let still_open = async || store::get(&state.pool, n.id).await.unwrap().unwrap().state;

    let (_, taken) = cctui_server_sessions::cold_hold::fold(&state, &sid, "/compact".into()).await;
    cctui_server_sessions::cold_hold::folded(&state, taken, true).await;
    assert_eq!(still_open().await, "pending", "a slash command answers nothing");
    for (sent, after) in [(false, "pending"), (true, "resolved")] {
        let (text, taken) =
            cctui_server_sessions::cold_hold::fold(&state, &sid, "yes, ship it".into()).await;
        assert_eq!(text, "yes, ship it");
        cctui_server_sessions::cold_hold::folded(&state, taken, sent).await;
        assert_eq!(still_open().await, after);
    }
    let edge = Edge::Act { action: "approve", note: None, channel: "web", by: None };
    assert!(!store::act(&state.pool, n.id, edge).await.unwrap().unwrap().transition.applied);
    assert!(decision_events(&state.pool, n.id).await.is_empty(), "no second answer");
}

fn caller(user_id: Uuid) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: std::iter::once(Scope::Read).collect(),
        expires_at: None,
    }
}

#[tokio::test]
async fn the_bearer_and_token_act_routes_write_the_decision_event() {
    use cctui_server_notify::routes::notifications::{NotificationActRequest, act, act_with_token};
    let Some(state) = state("producer_act_routes").await else { return };
    let (u, sid) = seed_session(&state.pool, "producer-routes").await;

    let n = approval_for(&state.pool, &sid).await;
    let req = NotificationActRequest { action: "approve".into(), note: None, channel: None };
    let Json(done) =
        act(State(state.clone()), Extension(caller(u)), Path(n.id), Json(req)).await.unwrap();
    assert!(done.applied);
    assert_eq!(decision_events(&state.pool, n.id).await.len(), 1);

    let id = add(&state, &sid, "Plug the yubikey", true).await;
    let notice = notice_for(&state.pool, id).await;
    let expires = Utc::now() + chrono::Duration::hours(1);
    let token = cctui_server_notify::notify::tokens::mint(
        &state.pool,
        notice.id,
        None,
        "done",
        "ntfy",
        expires,
    )
    .await
    .unwrap()
    .unwrap();
    let response =
        act_with_token(State(state.clone()), PeerAddr(None), HeaderMap::new(), Path(token))
            .await
            .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(action_row(&state.pool, id).await.0, "done", "the token act ticks the item");
    let events = decision_events(&state.pool, notice.id).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["actor"]["channel"], "ntfy");
}
