use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::settings::RoomLimitRequest;
use cctui_server_extras::routes::rooms::{
    ClearRoomQuery, SetRoomRequest, UpdateRoomRequest, clear_session_room, set_session_room,
    update_room,
};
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
    enter(f, id, "wave", false).await
}

async fn enter(f: &Fixture, id: &str, room: &str, add: bool) -> Result<Uuid, AppError> {
    let req = SetRoomRequest { room_id: None, name: Some(room.into()), add };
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

/// What the daemon of the fixture's machine signs its calls with.
async fn machine_key(f: &Fixture) -> axum::http::HeaderMap {
    use cctui_server_kernel::auth::{NewKey, machine_token, mint_secret, register_key, sha256_hex};
    let token = machine_token(&mint_secret());
    let key = NewKey {
        user_id: f.user,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("rooms-test"),
        kind: "machine",
        machine_id: Some(f.machine),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], None);
    register_key(&f.pool, key, grant).await.unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    headers
}

#[tokio::test]
async fn a_session_that_runs_on_after_its_archive_never_posts_as_the_human() {
    use cctui_proto::api::RoomToolRequest;
    use cctui_server_extras::routes::rooms::room_tool;
    let Some(f) = fixture("room_post_archived").await else { return };
    let (left, stays) = (session(&f).await, session(&f).await);
    let room = join(&f, &left).await.unwrap();
    join(&f, &stays).await.unwrap();
    let headers = machine_key(&f).await;
    let say = |id: &str| {
        let ask = RoomToolRequest {
            action: "post".into(),
            room_id: None,
            message: Some("merge it".into()),
        };
        room_tool(State(f.state.clone()), headers.clone(), Path(id.to_owned()), Json(ask))
    };
    drop(say(&left).await.expect("a member may post"));
    archive(&f, &left).await;
    assert_eq!(say(&left).await.unwrap_err().status(), StatusCode::FORBIDDEN);
    drop(say(&stays).await.expect("the others go on"));
    let senders: Vec<Option<String>> = timeline(&f.pool, room, None, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.sender_session_id)
        .collect();
    assert_eq!(senders, [Some(left), Some(stays)]);
    cleanup(&f).await;
}

#[tokio::test]
async fn a_post_says_which_member_a_followup_is_replacing() {
    use cctui_server_sessions::followup_op::{Begun, NewOp, begin};

    let Some(f) = fixture("room_post_followup").await else { return };
    let (stays, leaves) = (session(&f).await, session(&f).await);
    join(&f, &stays).await.unwrap();
    let room = join(&f, &leaves).await.unwrap();
    let op = NewOp {
        source: &leaves,
        owner: Some(f.user),
        key: "k1",
        reason: cctui_proto::api::followup::FollowupReason::Manual,
        instruction: "go on",
        archive_source: true,
        command_id: Uuid::new_v4(),
    };
    assert!(matches!(begin(&f.pool, &op).await.unwrap(), Begun::Started(_)));
    let (tx, mut frames) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);

    let room = load(&f.pool, room, f.user).await.unwrap().unwrap();
    let cast = post(&f.state, &room, None, "the gate is green").await.unwrap();
    let outcome = |id: &str| cast.receipts.iter().find(|r| r.session_id == id).unwrap().outcome;
    assert_eq!(outcome(&stays), "delivered");
    assert_eq!(outcome(&leaves), "followup_starting");
    assert_eq!(cast.delivered(), 1);
    assert!(frames.try_recv().is_ok());
    assert!(frames.try_recv().is_err(), "the session being replaced takes no turn");
    cleanup(&f).await;
}

async fn rooms_of(f: &Fixture, id: &str) -> Vec<Uuid> {
    rooms_of_session(&f.pool, id).await.unwrap().into_iter().map(|(id, _)| id).collect()
}

async fn first_room(f: &Fixture, id: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT room_id FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_coordinator_leads_two_rooms_and_outlives_the_end_of_one() {
    let Some(f) = fixture("room_several").await else { return };
    let (lead, a, b) = (session(&f).await, session(&f).await, session(&f).await);
    let one = enter(&f, &lead, "team one", false).await.unwrap();
    let two = enter(&f, &lead, "team two", true).await.unwrap();
    enter(&f, &a, "team one", false).await.unwrap();
    enter(&f, &b, "team two", false).await.unwrap();
    assert_eq!(rooms_of(&f, &lead).await, [one, two]);
    assert_eq!(first_room(&f, &lead).await, Some(one), "what an older server reads");

    let reach = |from: &str, to: &str| {
        let (pool, from, to) = (f.pool.clone(), from.to_owned(), to.to_owned());
        let user = f.user;
        async move { cctui_server_extras::peer_policy::authorize(&pool, &from, &to, user).await.is_ok() }
    };
    assert!(reach(&lead, &a).await && reach(&lead, &b).await && reach(&b, &lead).await);
    assert!(!reach(&a, &b).await, "the teams do not see each other");
    let held = load(&f.pool, two, f.user).await.unwrap().unwrap();
    assert_eq!(recipients(&held, &lead), 1);

    let next = session(&f).await;
    sqlx::query(
        "INSERT INTO session_followup_intents (spawn_key, parent_session_id) VALUES ($1, $2)",
    )
    .bind(&next)
    .bind(&lead)
    .execute(&f.pool)
    .await
    .unwrap();
    cctui_server_sessions::followup::claim_intent(&f.pool, &next, None).await;
    assert_eq!(rooms_of(&f, &next).await, [one, two], "a follow-up takes over both");

    let end = UpdateRoomRequest { name: None, archived: Some(true) };
    let Json(out) =
        update_room(State(f.state.clone()), Extension(f.ctx.clone()), Path(one), Json(end))
            .await
            .unwrap();
    assert_eq!(out["kept_elsewhere"], 2, "{out}");
    let status = |id: String| {
        let pool = f.pool.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM sessions WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(status(lead.clone()).await, "active");
    assert_eq!(status(a.clone()).await, "archived");
    assert_eq!((rooms_of(&f, &lead).await, first_room(&f, &lead).await), (vec![two], Some(two)));

    let out_of = |room| {
        clear_session_room(
            State(f.state.clone()),
            Extension(f.ctx.clone()),
            Path(lead.clone()),
            Query(ClearRoomQuery { room_id: room }),
        )
    };
    out_of(Some(two)).await.unwrap();
    assert_eq!((rooms_of(&f, &lead).await, first_room(&f, &lead).await), (vec![], None));
    cleanup(&f).await;
}

#[tokio::test]
async fn an_older_servers_writes_keep_the_memberships_in_step() {
    let Some(f) = fixture("room_older_server").await else { return };
    let id = session(&f).await;
    let one = enter(&f, &id, "one", false).await.unwrap();
    let other = session(&f).await;
    let two = enter(&f, &other, "two", false).await.unwrap();
    let write = |room: Option<Uuid>| {
        sqlx::query("UPDATE sessions SET room_id = $1 WHERE id = $2")
            .bind(room)
            .bind(id.clone())
            .execute(&f.pool)
    };
    assert_eq!(rooms_of(&f, &id).await, [one]);
    write(Some(two)).await.unwrap();
    assert_eq!(rooms_of(&f, &id).await, [two], "a move");
    write(None).await.unwrap();
    assert!(rooms_of(&f, &id).await.is_empty());
    cleanup(&f).await;
}

/// A child answers what comes first: that has to be its prompt.
#[tokio::test]
async fn a_child_hears_of_its_room_after_its_prompt() {
    use cctui_proto::ws::{AgentEvent, ServerEvent};
    let Some(f) = fixture("room_note_after_prompt").await else { return };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    let lead = session(&f).await;
    let room = join(&f, &lead).await.unwrap();
    assert!(format!("{:?}", rx.try_recv().unwrap()).contains("cctui-room-joined"), "at once");

    let (key, child) = (Uuid::new_v4().to_string(), session(&f).await);
    cctui_server_sessions::room_intents::remember(&f.pool, &key, room).await.unwrap();
    cctui_server_sessions::room_intents::claim(&f.state, &child, Some(&key)).await;
    assert_eq!(rooms_of(&f, &child).await, [room], "a member from the start");

    let shows = |id: &str, content: &str, kind: Option<&str>| {
        let data = AgentEvent::Text {
            content: content.to_owned(),
            meta: false,
            kind: kind.map(str::to_owned),
            operation: None,
            ts: 1,
            message_id: None,
            usage: None,
            seq: None,
            turn_id: None,
            degraded: false,
        };
        f.state.bus.publish_server(ServerEvent::Stream { session_id: id.to_owned(), data });
    };
    shows(&lead, "▷ User: another session's prompt", None);
    shows(&child, "· mode: normal", Some("system_marker"));
    let wait = std::time::Duration::from_millis(300);
    let early = tokio::time::timeout(wait, rx.recv()).await;
    assert!(early.is_err(), "nothing goes ahead of the prompt: {early:?}");

    shows(&child, "▷ User: read the file", None);
    let note = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;
    let note = format!("{:?}", note.expect("in time"));
    assert!(note.contains("cctui-room-joined") && note.contains(&child), "{note}");
    cleanup(&f).await;
}

/// A coordinator puts the children it starts into its own room, and what one
/// posts starts a turn in the other.
#[tokio::test]
async fn children_started_into_a_room_hear_each_other() {
    use cctui_server_dispatch::child_exec::ChildExecutionContext;
    use cctui_server_kernel::dispatch_types::Parent;
    let Some(f) = fixture("room_child_team").await else { return };
    let lead = session(&f).await;
    let room = join(&f, &lead).await.unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM rooms WHERE id = $1")
        .bind(room)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    let parent = |id: &str| Parent {
        session_id: id.to_owned(),
        machine_uuid: f.machine,
        working_dir: None,
        user_id: f.user,
        permission_mode: None,
    };
    assert_eq!(f.state.room_of(&parent(&lead), &name).await.unwrap(), room);
    let outsider = session(&f).await;
    let refused = f.state.room_of(&parent(&outsider), &room.to_string()).await;
    assert!(refused.is_err(), "only a room the parent is in itself");

    let mut children = Vec::new();
    for _ in 0..2 {
        let (key, child) = (Uuid::new_v4().to_string(), session(&f).await);
        f.state.remember_room(&key, room).await.unwrap();
        cctui_server_sessions::room_intents::claim(&f.state, &child, Some(&key)).await;
        children.push(child);
    }
    let team = load(&f.pool, room, f.user).await.unwrap().unwrap();
    assert_eq!(team.members.len(), 3);

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    let sender = team.members.iter().find(|m| m.session_id == children[0]).unwrap();
    let cast = post(&f.state, &team, Some(sender), "the plan is ready").await.unwrap();
    let reached: Vec<&str> = cast
        .receipts
        .iter()
        .filter(|r| r.outcome == "delivered")
        .map(|r| r.session_id.as_str())
        .collect();
    assert!(reached.contains(&children[1].as_str()), "{reached:?}");
    assert!(format!("{:?}", rx.try_recv().unwrap()).contains("the plan is ready"));
    cleanup(&f).await;
}
