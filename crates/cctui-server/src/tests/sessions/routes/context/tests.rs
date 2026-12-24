use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::waiting::WaitingKind;
use cctui_server_kernel::auth::{AuthContext, Scope};
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::state::AppState;

async fn state(name: &str) -> Option<AppState> {
    let url = crate::routes::gateway::test_db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(3)
        .connect(&url)
        .await
        .expect("connect test db");
    Some(AppState::for_test(pool))
}

async fn user(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("ctx-{id}"))
        .bind(format!("h-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

fn caller(user_id: Uuid, admin: bool) -> Extension<AuthContext> {
    let mut scopes: std::collections::BTreeSet<Scope> = [Scope::Read, Scope::Spawn].into();
    if admin {
        scopes.insert(Scope::Admin);
    }
    Extension(AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes,
        expires_at: None,
    })
}

fn rule(name: &str, body: &str) -> ContextItemSpec {
    clean_spec(ContextItemSpec {
        kind: "rule".into(),
        name: name.into(),
        body: body.into(),
        ..ContextItemSpec::default()
    })
    .unwrap()
}

async fn proposal(pool: &PgPool, owner: Uuid, name: &str) -> ContextItem {
    let next = rule(name, "proposed");
    let live = ContextItemSpec { body: String::new(), enabled: false, ..next.clone() };
    insert(pool, owner, &live, Some(&next), Some("agent-1")).await.unwrap()
}

async fn list(
    state: &AppState,
    who: &Extension<AuthContext>,
    owners: Option<&str>,
) -> Result<Vec<ContextItem>, AppError> {
    let q = Query(ListQuery { owners: owners.map(str::to_owned) });
    list_items(State(state.clone()), who.clone(), q).await.map(|Json(items)| items)
}

#[tokio::test]
async fn only_an_admin_lists_and_settles_another_users_proposal() {
    let Some(state) = state("context_admin_settles").await else { return };
    let pool = state.pool.clone();
    let (boss, second, third) = (user(&pool).await, user(&pool).await, user(&pool).await);
    let (admin, stranger) = (caller(boss, true), caller(third, false));
    let item = proposal(&pool, second, "theirs").await;
    let st = || State(state.clone());

    let err = list(&state, &stranger, Some("all")).await.expect_err("not an admin");
    assert_eq!(err.status(), StatusCode::FORBIDDEN);
    assert!(list(&state, &stranger, None).await.unwrap().is_empty());
    let err = approve_pending(st(), stranger.clone(), Path(item.id), None).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    let req = || Json(UpdateContextItemRequest { spec: Some(rule("theirs", "edited")) });
    let err = update_item(st(), stranger.clone(), Path(item.id), req()).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);
    let err = delete_item(st(), stranger.clone(), Path(item.id)).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);

    assert!(list(&state, &admin, None).await.unwrap().is_empty(), "their own by default");
    let all = list(&state, &admin, Some("all")).await.unwrap();
    let seen = all.iter().find(|i| i.id == item.id).expect("listed for the admin");
    assert_eq!((seen.user_id, seen.pending.is_some()), (second, true));

    let Json(waiting) =
        cctui_server_sessions::waiting::list(st(), admin.clone()).await.expect("waiting");
    let row = waiting.items.iter().find(|w| w.ref_id == item.id.to_string()).expect("waits");
    assert_eq!(row.kind, WaitingKind::Context);
    assert_eq!(row.session_label, Some(format!("ctx-{second}")));
    let Json(waiting) =
        cctui_server_sessions::waiting::list(st(), stranger.clone()).await.expect("waiting");
    assert!(waiting.items.iter().all(|w| w.ref_id != item.id.to_string()));

    let Json(SavedContextItem { item: live, .. }) =
        approve_pending(st(), admin.clone(), Path(item.id), None).await.unwrap();
    assert_eq!((live.user_id, live.body.as_str(), live.enabled), (second, "proposed", true));
    let Json(SavedContextItem { item: edited, .. }) =
        update_item(st(), admin.clone(), Path(item.id), req()).await.unwrap();
    assert_eq!((edited.user_id, edited.body.as_str()), (second, "edited"), "the owner stays");

    let Json(revs) = revisions::list_revisions(st(), admin.clone(), Path(item.id)).await.unwrap();
    assert!(revs.iter().all(|r| r.by_user == Some(boss)), "the history names who saved: {revs:?}");
    let err = revisions::list_revisions(st(), stranger.clone(), Path(item.id)).await.unwrap_err();
    assert_eq!(err.status(), StatusCode::NOT_FOUND);

    assert_eq!(
        delete_item(st(), admin.clone(), Path(item.id)).await.unwrap(),
        StatusCode::NO_CONTENT
    );
    drop_users(&pool, vec![boss, second, third]).await;
}

#[tokio::test]
async fn an_admins_edit_resolves_against_the_owners_machines() {
    let Some(state) = state("context_admin_owner_machines").await else { return };
    let pool = state.pool.clone();
    let (boss, second) = (user(&pool).await, user(&pool).await);
    let mut machines = Vec::new();
    for owner in [boss, second] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(owner)
            .bind(format!("m-{id}"))
            .bind(format!("mk-{id}"))
            .execute(&pool)
            .await
            .unwrap();
        machines.push(id.to_string());
    }
    let item = insert(&pool, second, &rule("r", "b"), None, None).await.unwrap();
    let save = |m: ContextMatch| {
        let req = UpdateContextItemRequest {
            spec: Some(ContextItemSpec { match_: m, ..rule("r", "b") }),
        };
        update_item(State(state.clone()), caller(boss, true), Path(item.id), Json(req))
    };
    let on = |id: &str| ContextMatch { machines: vec![id.to_owned()], ..ContextMatch::default() };

    let Json(SavedContextItem { item: saved, .. }) =
        save(on(&machines[1])).await.expect("the owner's machine");
    assert_eq!(saved.match_.machines, [machines[1].clone()]);
    let err = save(on(&machines[0])).await.expect_err("the admin's machine");
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let wide = ContextMatch { reach: ContextReach::AllUsers, ..ContextMatch::default() };
    let err = save(wide).await.expect_err("an owner who is no admin reaches nobody else");
    assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
    drop_users(&pool, vec![boss, second]).await;
}

async fn drop_users(pool: &PgPool, users: Vec<Uuid>) {
    for table in ["context_items", "machines"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id = ANY($1)")))
            .bind(&users)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(&users).execute(pool).await.unwrap();
}
