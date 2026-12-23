use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::settings::RoomLimitRequest;
use cctui_server_extras::routes::rooms::{SetRoomRequest, set_session_room};
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::error::AppError;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::routes::server_settings::{get_room_limit, update_room_limit};

struct Fixture {
    state: AppState,
    pool: PgPool,
    user: Uuid,
    machine: Uuid,
    ctx: AuthContext,
}

async fn fixture(name: &str) -> Option<Fixture> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect test db");
    let owner = cctui_server_sessions::presets::test_support::seed_owner(&pool, name).await;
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

async fn session(f: &Fixture) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2, $3, $4, '/w', 'active', 'claude-code')",
    )
    .bind(&id)
    .bind(f.machine.to_string())
    .bind(f.machine)
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();
    id
}

async fn join(f: &Fixture, id: &str) -> Result<Uuid, AppError> {
    let req = SetRoomRequest { room_id: None, name: Some("wave".into()) };
    let Json(out) = set_session_room(
        State(f.state.clone()),
        Extension(f.ctx.clone()),
        Path(id.to_owned()),
        Json(req),
    )
    .await?;
    Ok(out["room_id"].as_str().unwrap().parse().unwrap())
}

async fn archive(f: &Fixture, id: &str) {
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn limit(f: &Fixture, max_members: Option<u32>) -> Result<u32, AppError> {
    let mut admin = f.ctx.clone();
    admin.scopes.insert(Scope::Admin);
    update_room_limit(
        State(f.state.clone()),
        Extension(admin),
        Json(RoomLimitRequest { max_members }),
    )
    .await
    .map(|Json(info)| info.max_members)
}

async fn cleanup(f: &Fixture) {
    for sql in [
        "DELETE FROM session_followup_intents WHERE parent_session_id IN \
         (SELECT id FROM sessions WHERE user_id = $1)",
        "DELETE FROM rooms WHERE user_id = $1",
        "DELETE FROM sessions WHERE user_id = $1",
        "DELETE FROM machines WHERE user_id = $1",
        "DELETE FROM users WHERE id = $1",
    ] {
        sqlx::query(sql).bind(f.user).execute(&f.pool).await.unwrap();
    }
}

/// One test, because the limit is one row for the whole server.
#[tokio::test]
async fn a_room_holds_twenty_frees_archived_places_and_follows_the_setting() {
    let Some(f) = fixture("room_limit").await else { return };
    let mut ids = Vec::new();
    let mut room = Uuid::nil();
    for _ in 0..20 {
        let id = session(&f).await;
        room = join(&f, &id).await.expect("20 sessions fit the default limit");
        ids.push(id);
    }

    assert!(get_room_limit(State(f.state.clone()), Extension(f.ctx.clone())).await.is_err());
    assert_eq!(limit(&f, Some(1)).await.unwrap_err().status(), StatusCode::BAD_REQUEST);
    assert_eq!(limit(&f, Some(20)).await.unwrap(), 20);
    let late = session(&f).await;
    let full = join(&f, &late).await.unwrap_err();
    assert_eq!(full.status(), StatusCode::CONFLICT);
    assert!(full.to_string().contains("20 of 20"), "{full}");
    assert!(join(&f, &ids[3]).await.is_ok(), "a member may join its own full room again");

    archive(&f, &ids[0]).await;
    let held = load(&f.pool, room, f.user).await.unwrap().unwrap();
    assert_eq!((held.members.len(), held.max_members), (19, 20));
    assert!(join(&f, &late).await.is_ok(), "an archived session frees its place");

    assert_eq!(limit(&f, None).await.unwrap(), DEFAULT_MEMBER_LIMIT);
    let one_more = session(&f).await;
    assert!(join(&f, &one_more).await.is_ok(), "a raised limit applies at once");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_followup_takes_its_parents_place_and_may_post() {
    let Some(f) = fixture("room_followup").await else { return };
    let parent = session(&f).await;
    let room = join(&f, &parent).await.unwrap();
    let next = session(&f).await;
    sqlx::query(
        "INSERT INTO session_followup_intents (spawn_key, parent_session_id) VALUES ($1, $2)",
    )
    .bind(&next)
    .bind(&parent)
    .execute(&f.pool)
    .await
    .unwrap();
    cctui_server_sessions::followup::claim_intent(&f.pool, &next, None).await;
    archive(&f, &parent).await;

    let held = load(&f.pool, room, f.user).await.unwrap().unwrap();
    let members: Vec<&str> = held.members.iter().map(|m| m.session_id.as_str()).collect();
    assert_eq!(members, [next.as_str()]);
    assert!(check_sender(&held, Some(&next)).is_ok());
    cleanup(&f).await;
}
