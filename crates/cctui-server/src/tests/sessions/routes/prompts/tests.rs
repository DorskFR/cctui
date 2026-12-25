use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_server_kernel::auth::{AuthContext, Scope};
use uuid::Uuid;

use super::{CreatePrompt, ResolveQuery, create_prompt, list_prompts, resolve_prompt};
use crate::state::AppState;

fn person(user_id: Uuid, scopes: &[Scope]) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: scopes.iter().copied().collect(),
        expires_at: None,
    }
}

async fn seed_user(pool: &sqlx::PgPool) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("prompts-{uid}"))
        .bind(format!("hpr-{uid}"))
        .execute(pool)
        .await
        .expect("seed user");
    uid
}

/// Saves a prompt without a repo and answers with the status the page gets.
async fn save(state: &AppState, user: Uuid, name: &str, kind: Option<&str>) -> StatusCode {
    let request = CreatePrompt {
        name: name.to_owned(),
        content: format!("{name} of {user}"),
        description: None,
        kind: kind.map(str::to_owned),
        scope_owner: None,
        scope_repo: None,
    };
    let caller = Extension(person(user, &[Scope::Read]));
    match create_prompt(State(state.clone()), caller, Json(request)).await {
        Ok((status, _)) | Err(status) => status,
    }
}

#[tokio::test]
async fn two_users_keep_prompts_of_the_same_name_and_one_user_several() {
    let Some(url) = cctui_server_kernel::test_support::db_url("prompts_per_user") else { return };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (alice, bob) = (seed_user(&pool).await, seed_user(&pool).await);

    for user in [alice, bob] {
        assert_eq!(save(&state, user, "tidy up", None).await, StatusCode::CREATED);
        assert_eq!(save(&state, user, "write tests", None).await, StatusCode::CREATED);
        assert_eq!(save(&state, user, "look closely", Some("review")).await, StatusCode::CREATED);
    }
    assert_eq!(save(&state, alice, "tidy up", None).await, StatusCode::CONFLICT, "same name");
    assert_eq!(
        save(&state, alice, "look again", Some("review")).await,
        StatusCode::CONFLICT,
        "a review prompt is picked by its scope, so there is one per scope"
    );

    let caller = Extension(person(alice, &[Scope::Read]));
    let Json(mine) = list_prompts(State(state.clone()), caller).await.expect("listed");
    let names: Vec<&str> = mine.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["look closely", "tidy up", "write tests"]);

    let admin = seed_user(&pool).await;
    assert_eq!(save(&state, admin, "the admin's", Some("review")).await, StatusCode::CREATED);
    for (user, scopes, name) in [
        (alice, &[Scope::Read][..], format!("look closely of {alice}")),
        (bob, &[Scope::Read][..], format!("look closely of {bob}")),
        (admin, &Scope::all()[..], format!("the admin's of {admin}")),
    ] {
        let query = ResolveQuery { owner: "acme".into(), repo: "widgets".into(), kind: None };
        let caller = Extension(person(user, scopes));
        let Json(found) =
            resolve_prompt(State(state.clone()), caller, Query(query)).await.expect("resolved");
        assert_eq!(found.content, name, "a caller's own prompt comes first");
    }

    let users = vec![alice, bob, admin];
    for sql in
        ["DELETE FROM prompts WHERE user_id = ANY($1)", "DELETE FROM users WHERE id = ANY($1)"]
    {
        sqlx::query(sql).bind(&users).execute(&pool).await.expect("clean up");
    }
}
