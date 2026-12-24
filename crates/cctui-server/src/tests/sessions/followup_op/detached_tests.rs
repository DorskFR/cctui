use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterCommand, PermissionMode};
use cctui_proto::api::{MessageChildRequest, SpawnCapability, SpawnChildRequest};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_dispatch::child_exec;
use cctui_server_kernel::events::Actor;
use cctui_server_kernel::store::sessions::descendants;
use cctui_server_sessions::detach::{claim_intent, detach};
use cctui_server_sessions::routes::spawn_child::live_child_count;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::tests::{Fixture, child_of, cleanup, fixture, parent_of, status};

fn daemon(f: &Fixture) -> Receiver<DaemonFrameDown> {
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    rx
}

async fn relation(f: &Fixture, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT metadata->>'relation' FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

/// What a harness says about a session with a parent, again after each restart
/// of its daemon.
async fn announce(f: &Fixture, id: &str, parent: &str) {
    cctui_server_sessions::lifecycle::upsert_session(
        &f.pool,
        &f.state.bus,
        f.machine,
        f.user,
        "codex",
        id,
        Some("/w".into()),
        Some(parent.to_owned()),
        None,
        Some(serde_json::json!({"relation": "subagent"})),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn a_child_detached_while_it_runs_goes_on_as_the_users_own() {
    let Some(f) = fixture("detach_running").await else { return };
    let child =
        child_of(&f, &f.source, "active", serde_json::json!({"relation": "subagent"})).await;
    let below = child_of(&f, &child, "active", serde_json::json!({})).await;
    let mut frames = daemon(&f);

    detach(&f.state, &child, Actor::User(f.user)).await.unwrap();

    let Ok(DaemonFrameDown::ChildOwner { child: told, parent: None }) = frames.try_recv() else {
        panic!("the daemon must let go of the follow")
    };
    assert_eq!(told, child);
    assert!(descendants(&f.pool, &f.source).await.unwrap().is_empty());
    assert_eq!(descendants(&f.pool, &child).await.unwrap()[0].id, below);
    assert_eq!(live_child_count(&f.pool, &f.source).await, 1, "it keeps its slot");
    announce(&f, &child, &f.source).await;
    assert_eq!(relation(&f, &child).await.as_deref(), Some("detached"));

    let late = child_exec::deliver_completion(&f.state, f.user, &child, "done").await.unwrap_err();
    assert_eq!(late.status(), StatusCode::CONFLICT);
    let prompt = MessageChildRequest {
        session_id: child.clone(),
        prompt: "go on".into(),
        ..Default::default()
    };
    let refused =
        child_exec::message_child(&f.state, f.user, &f.source, &prompt).await.unwrap_err();
    assert!(refused.message().contains("CctuiSend"), "{}", refused.message());
    let kept = child_exec::archive_descendant(&f.state, f.user, &f.source, &child).await;
    assert_eq!(kept.unwrap_err().status(), StatusCode::CONFLICT);
    for (from, to) in [(&f.source, &child), (&child, &f.source)] {
        let addressed =
            cctui_server_extras::peer_policy::authorize(&f.pool, from, to, f.user).await.unwrap();
        assert!(addressed.0.may_send(), "both can still talk with CctuiSend");
    }
    let again = detach(&f.state, &child, Actor::User(f.user)).await.unwrap_err();
    assert!(again.message().contains("already"), "{}", again.message());

    cctui_server_sessions::routes::sessions::archive_one(
        &f.state,
        &f.source,
        false,
        cctui_proto::adapter::RemoveInitiator::User,
        Actor::User(f.user),
    )
    .await
    .unwrap();
    assert_eq!(status(&f.pool, &child).await, "active", "archiving the caller leaves it alone");
    cleanup(&f).await;
}

#[tokio::test]
async fn only_a_child_with_a_session_of_its_own_can_be_detached() {
    let Some(f) = fixture("detach_refused").await else { return };
    let inner = child_of(&f, &f.source, "active", serde_json::json!({"subagent": true})).await;
    let thread = child_of(&f, &f.source, "active", serde_json::json!({"agent_role": null})).await;
    let next = child_of(&f, &f.source, "active", serde_json::json!({"relation": "followup"})).await;
    for id in [&inner, &thread, &next, &f.source] {
        let refused = detach(&f.state, id, Actor::User(f.user)).await.unwrap_err();
        assert_eq!(refused.status(), StatusCode::CONFLICT);
    }
    let own = child_of(&f, &f.source, "active", serde_json::json!({})).await;
    sqlx::query("UPDATE machines SET kind = 'ephemeral' WHERE id = $1")
        .bind(f.machine)
        .execute(&f.pool)
        .await
        .unwrap();
    let refused = detach(&f.state, &own, Actor::User(f.user)).await.unwrap_err();
    assert!(refused.message().contains("dispatched"), "{}", refused.message());
    cleanup(&f).await;
}

#[tokio::test]
async fn a_session_started_detached_stays_within_the_callers_limits() {
    let Some(f) = fixture("detach_at_start").await else { return };
    let cap = SpawnCapability {
        max_children: Some(1),
        max_permission_mode: Some(PermissionMode::Ask),
        ..SpawnCapability::machine_default()
    };
    cctui_server_kernel::store::spawn_capabilities::upsert(&f.pool, &f.source, &cap).await.unwrap();
    let mut frames = daemon(&f);
    let req = |mode| SpawnChildRequest {
        adapter: "codex".into(),
        prompt: "write the newsletter".into(),
        model: Some("gpt-5.6".into()),
        permission_mode: mode,
        detached: true,
        ..SpawnChildRequest::default()
    };
    let bold = req(Some(PermissionMode::Yolo));
    let refused = child_exec::spawn_child(&f.state, f.user, &f.source, &bold).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);

    let started = child_exec::spawn_child(&f.state, f.user, &f.source, &req(None)).await.unwrap();
    assert!(started.detached);
    let Ok(DaemonFrameDown::Command { command, .. }) = frames.try_recv() else {
        panic!("expected a command")
    };
    assert!(matches!(*command, AdapterCommand::Spawn { .. }));
    let own_id = Uuid::new_v4().to_string();
    announce(&f, &own_id, &f.source).await;
    claim_intent(&f.pool, &own_id, Some(&started.session_id)).await;
    announce(&f, &own_id, &f.source).await;
    assert_eq!(relation(&f, &own_id).await.as_deref(), Some("detached"));
    assert_eq!(parent_of(&f.pool, &own_id).await.as_deref(), Some(f.source.as_str()));

    let second = child_exec::spawn_child(&f.state, f.user, &f.source, &req(None)).await;
    assert_eq!(second.unwrap_err().status(), StatusCode::FORBIDDEN, "the slot is taken");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_takes_only_the_link_of_a_detached_session() {
    let Some(f) = fixture("detach_followup").await else { return };
    let own = child_of(&f, &f.source, "idle", serde_json::json!({"relation": "detached"})).await;
    let next = child_of(&f, &f.source, "active", serde_json::json!({"relation": "followup"})).await;
    let left = cctui_server_sessions::handover::archive_superseded(
        &f.state,
        &f.source,
        &next,
        cctui_proto::adapter::RemoveInitiator::User,
        Actor::User(f.user),
    )
    .await;
    assert!(left.archived && left.children.is_none(), "{left:?}");
    assert_eq!(status(&f.pool, &own).await, "active");
    assert_eq!(parent_of(&f.pool, &own).await.as_deref(), Some(next.as_str()));
    cleanup(&f).await;
}

#[tokio::test]
async fn a_repeated_call_is_answered_with_the_child_it_started() {
    let Some(f) = fixture("spawn_repeated").await else { return };
    let cap = SpawnCapability { max_children: Some(1), ..SpawnCapability::machine_default() };
    cctui_server_kernel::store::spawn_capabilities::upsert(&f.pool, &f.source, &cap).await.unwrap();
    let mut frames = daemon(&f);
    let req = |call| SpawnChildRequest {
        adapter: "codex".into(),
        prompt: "count the files".into(),
        model: Some("gpt-5.6".into()),
        budget_usd: Some(2.0),
        call_id: Some(call),
        ..SpawnChildRequest::default()
    };
    let call = Uuid::new_v4();
    let first = child_exec::spawn_child(&f.state, f.user, &f.source, &req(call)).await.unwrap();
    let again = child_exec::spawn_child(&f.state, f.user, &f.source, &req(call)).await.unwrap();
    assert_eq!(again.session_id, first.session_id);
    assert_eq!(again.budget_usd, Some(2.0));
    let Ok(DaemonFrameDown::Command { command, .. }) = frames.try_recv() else {
        panic!("expected a command")
    };
    assert!(matches!(*command, AdapterCommand::Spawn { .. }));
    assert!(frames.try_recv().is_err(), "one launch for one call");
    let other = child_exec::spawn_child(&f.state, f.user, &f.source, &req(Uuid::new_v4())).await;
    assert_eq!(other.unwrap_err().status(), StatusCode::FORBIDDEN, "a new call is a new child");

    let set = async |state: &str| {
        sqlx::query("UPDATE machine_launches SET state = $2, detail = 'why' WHERE session_id = $1")
            .bind(&first.session_id)
            .bind(state)
            .execute(&f.pool)
            .await
            .unwrap();
        child_exec::spawn_child(&f.state, f.user, &f.source, &req(call)).await.unwrap_err()
    };
    assert_eq!(set("prepared").await.status(), StatusCode::TOO_EARLY);
    assert_eq!(set("refused").await.message(), "why");
    assert!(frames.try_recv().is_err());
    cleanup(&f).await;
}

#[tokio::test]
async fn a_call_whose_server_died_before_the_launch_starts_its_child_on_the_repeat() {
    let Some(f) = fixture("spawn_reserved").await else { return };
    let cap = SpawnCapability { max_children: Some(1), ..SpawnCapability::machine_default() };
    cctui_server_kernel::store::spawn_capabilities::upsert(&f.pool, &f.source, &cap).await.unwrap();
    let mut frames = daemon(&f);
    let call = Uuid::new_v4();
    let child = SpawnChildRequest::child_of(&f.source, call).to_string();
    let req = SpawnChildRequest {
        adapter: "codex".into(),
        prompt: "count the files".into(),
        model: Some("gpt-5.6".into()),
        call_id: Some(call),
        ..SpawnChildRequest::default()
    };
    cctui_server_kernel::store::spawn_capabilities::upsert(&f.pool, &child, &cap).await.unwrap();
    sqlx::query(
        "INSERT INTO spawn_tree_grants (root_id, parent_id, child_id, budget_usd) \
         VALUES ($1, $1, $2, 0)",
    )
    .bind(&f.source)
    .bind(&child)
    .execute(&f.pool)
    .await
    .unwrap();
    let running = child_exec::spawn_child(&f.state, f.user, &f.source, &req).await.unwrap_err();
    assert_eq!(running.status(), StatusCode::TOO_EARLY, "its first request may still be at work");

    sqlx::query(
        "UPDATE spawn_tree_grants SET created_at = now() - interval '1 minute' WHERE child_id = $1",
    )
    .bind(&child)
    .execute(&f.pool)
    .await
    .unwrap();
    let started = child_exec::spawn_child(&f.state, f.user, &f.source, &req).await.unwrap();
    assert_eq!(started.session_id, child);
    assert!(matches!(frames.try_recv(), Ok(DaemonFrameDown::Command { .. })));
    cleanup(&f).await;
}

#[tokio::test]
async fn a_prompt_to_an_archived_child_is_answered_at_once() {
    let Some(f) = fixture("prompt_archived_child").await else { return };
    let child = child_of(&f, &f.source, "idle", serde_json::json!({"relation": "subagent"})).await;
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&child)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut frames = daemon(&f);
    let prompt = MessageChildRequest {
        session_id: child.clone(),
        prompt: "go on".into(),
        ..Default::default()
    };
    let refused =
        child_exec::message_child(&f.state, f.user, &f.source, &prompt).await.unwrap_err();
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    for way_on in ["archived", "new child", "CctuiHistory", "follow-up"] {
        assert!(refused.message().contains(way_on), "{}", refused.message());
    }
    assert!(frames.try_recv().is_err(), "nothing goes to the daemon to be lost there");
    cleanup(&f).await;
}
