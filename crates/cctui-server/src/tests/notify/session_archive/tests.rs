use axum::Json;
use axum::extract::{Path, State};
use cctui_proto::adapter::RemoveInitiator;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::state_events::Actor;
use cctui_server_notify::notify::store;
use cctui_server_sessions::routes::sessions::{self as routes, ArchiveOutcome, BatchIds};
use cctui_server_sessions::undo_window::PendingTeardowns;
use sqlx::PgPool;
use uuid::Uuid;

use crate::events::tests::{seed_session, seed_user_machine};
use crate::state::AppState;

async fn setup(test: &str) -> Option<(AppState, PgPool)> {
    let url = cctui_server_kernel::test_support::db_url(test)?;
    let pool = PgPool::connect(&url).await.expect("connect test db");
    Some((AppState::for_test(pool.clone()), pool))
}

async fn notice(pool: &PgPool, uid: Uuid, session: Option<&str>, kind: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO notifications (user_id, kind, session_id, title) \
         VALUES ($1, $2, $3, 'notice') RETURNING id",
    )
    .bind(uid)
    .bind(kind)
    .bind(session)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn sent_delivery(pool: &PgPool, notification: Uuid) {
    sqlx::query(
        "INSERT INTO notification_deliveries (notification_id, channel, state, sent_at) \
         VALUES ($1, 'ntfy', 'sent', now())",
    )
    .bind(notification)
    .execute(pool)
    .await
    .unwrap();
}

async fn state_of(pool: &PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, resolved_reason FROM notifications WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn archived() -> (String, Option<String>) {
    ("resolved".to_owned(), Some(store::SESSION_ARCHIVED.to_owned()))
}

fn pending() -> (String, Option<String>) {
    ("pending".to_owned(), None)
}

fn ctx(uid: Uuid) -> AuthContext {
    AuthContext {
        user_id: uid,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: std::collections::BTreeSet::new(),
        expires_at: None,
    }
}

async fn panel(pool: &PgPool, uid: Uuid, open_only: bool) -> Vec<Uuid> {
    let page = store::Page { open_only, limit: 50, before: None };
    store::list(pool, uid, page).await.unwrap().into_iter().map(|n| n.id).collect()
}

async fn archive(state: &AppState, sid: &str, actor: Actor) {
    let outcome = routes::archive_one(state, sid, false, RemoveInitiator::User, actor).await;
    assert_eq!(outcome.unwrap(), ArchiveOutcome::Archived);
}

async fn drop_user(pool: &PgPool, uid: Uuid) {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(uid).execute(pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.unwrap();
}

#[tokio::test]
async fn archiving_a_session_archives_its_notifications() {
    let Some((state, pool)) = setup("archiving_a_session_archives_its_notifications").await else {
        return;
    };
    let (uid, machine) = seed_user_machine(&pool, "notif-archive").await;
    let parent = seed_session(&pool, uid, machine, None).await;
    let child = seed_session(&pool, uid, machine, None).await;
    sqlx::query(
        "UPDATE sessions SET parent_id = $1, tempo = 'idle', agent_state = 'done' WHERE id = $2",
    )
    .bind(&parent)
    .bind(&child)
    .execute(&pool)
    .await
    .unwrap();
    let first = seed_session(&pool, uid, machine, None).await;
    let second = seed_session(&pool, uid, machine, None).await;

    let on_parent = notice(&pool, uid, Some(&parent), "session_stuck").await;
    let on_child = notice(&pool, uid, Some(&child), "inbox_stuck").await;
    let on_first = notice(&pool, uid, Some(&first), "needs_input").await;
    let on_second = notice(&pool, uid, Some(&second), "approval").await;
    sqlx::query("UPDATE notifications SET state = 'read', read_at = now() WHERE id = $1")
        .bind(on_second)
        .execute(&pool)
        .await
        .unwrap();
    sent_delivery(&pool, on_parent).await;
    assert_eq!(store::unread_count(&pool, uid).await.unwrap(), 3);

    archive(&state, &parent, Actor::System).await;
    assert_eq!(state_of(&pool, on_parent).await, archived());
    assert_eq!(
        state_of(&pool, on_child).await,
        archived(),
        "a finished child archived with its parent"
    );
    let op: Option<String> =
        sqlx::query_scalar("SELECT op FROM notification_deliveries WHERE notification_id = $1")
            .bind(on_parent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(op.as_deref(), Some("retract"), "a sent push is retracted");

    let response = routes::archive_sessions(
        State(state.clone()),
        axum::Extension(ctx(uid)),
        Json(BatchIds { ids: vec![first.clone(), second.clone()] }),
    )
    .await
    .unwrap();
    assert_eq!(response.archived, 2);
    assert!(PendingTeardowns::global().cancel(&first), "a human batch archive holds its teardown");
    assert!(PendingTeardowns::global().cancel(&second));
    assert_eq!(state_of(&pool, on_first).await, archived());
    assert_eq!(state_of(&pool, on_second).await, archived(), "a read notice leaves the panel too");

    assert_eq!(store::unread_count(&pool, uid).await.unwrap(), 0, "out of the unread badge");
    assert!(panel(&pool, uid, true).await.is_empty(), "out of the panel");
    let history = panel(&pool, uid, false).await;
    for id in [on_parent, on_child, on_first, on_second] {
        assert!(history.contains(&id), "still in History");
    }
    drop_user(&pool, uid).await;
}

#[tokio::test]
async fn unrelated_notifications_survive_archive() {
    let Some((state, pool)) = setup("unrelated_notifications_survive_archive").await else {
        return;
    };
    let (uid, machine) = seed_user_machine(&pool, "notif-unrelated").await;
    let archived_one = seed_session(&pool, uid, machine, None).await;
    let other = seed_session(&pool, uid, machine, None).await;
    let tied = notice(&pool, uid, Some(&archived_one), "session_stuck").await;
    let sibling = notice(&pool, uid, Some(&other), "session_stuck").await;
    let account = notice(&pool, uid, None, "limit_reset").await;
    let action = notice(&pool, uid, None, "user_action").await;

    archive(&state, &archived_one, Actor::System).await;
    assert_eq!(state_of(&pool, tied).await, archived());
    for id in [sibling, account, action] {
        assert_eq!(state_of(&pool, id).await, pending(), "untouched by the archive");
    }
    assert_eq!(store::unread_count(&pool, uid).await.unwrap(), 3);
    drop_user(&pool, uid).await;
}

#[tokio::test]
async fn unarchive_does_not_restore_notifications() {
    let Some((state, pool)) = setup("unarchive_does_not_restore_notifications").await else {
        return;
    };
    let (uid, machine) = seed_user_machine(&pool, "notif-unarchive").await;
    let sid = seed_session(&pool, uid, machine, None).await;
    let id = notice(&pool, uid, Some(&sid), "session_stuck").await;

    archive(&state, &sid, Actor::User(uid)).await;
    assert_eq!(state_of(&pool, id).await, archived(), "archived inside the undo window too");
    routes::unarchive_session(State(state.clone()), axum::Extension(ctx(uid)), Path(sid.clone()))
        .await
        .unwrap();
    assert_ne!(
        sqlx::query_scalar::<_, String>("SELECT status FROM sessions WHERE id = $1")
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "archived"
    );
    assert_eq!(state_of(&pool, id).await, archived(), "the unarchive leaves it in History");
    assert!(panel(&pool, uid, true).await.is_empty());
    drop_user(&pool, uid).await;
}
