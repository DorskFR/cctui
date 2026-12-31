//! Whose figures the four stats routes answer with.

use std::collections::BTreeSet;

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri};
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_sessions::routes::{cache_loss, stats};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::state::AppState;

fn ctx(user_id: Uuid, admin: bool) -> AuthContext {
    let mut scopes = BTreeSet::from([Scope::Read]);
    if admin {
        scopes.insert(Scope::Admin);
    }
    AuthContext { user_id, key_id: Uuid::new_v4(), machine_id: None, scopes, expires_at: None }
}

/// A user with `sessions` sessions, each of which used `tokens` input tokens an
/// hour and a half ago.
async fn user_with_usage(pool: &PgPool, sessions: usize, tokens: i64) -> Uuid {
    let (user, machine) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(format!("stats-{user}"))
        .bind(format!("h-{user}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
        .bind(machine)
        .bind(user)
        .bind(format!("mk-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    for _ in 0..sessions {
        let id = format!("stats-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/w', 'active')",
        )
        .bind(&id)
        .bind(machine)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_token_usage (session_id, message_id, model, input_tokens, \
             output_tokens, cache_read_tokens, cache_creation_tokens, created_at) \
             VALUES ($1, 'm1', 'claude-x', $2, 1, 0, 0, now() - interval '90 minutes')",
        )
        .bind(&id)
        .bind(tokens)
        .execute(pool)
        .await
        .unwrap();
    }
    user
}

/// The answers of the four routes to `query`, or the statuses they refuse with.
async fn answers(
    state: &AppState,
    who: &AuthContext,
    query: &str,
) -> [Result<Value, StatusCode>; 4] {
    let uri: Uri = format!("/stats?{query}").parse().unwrap();
    macro_rules! ask {
        ($route:path) => {
            $route(
                State(state.clone()),
                Extension(who.clone()),
                Query::try_from_uri(&uri).expect("a readable query"),
            )
            .await
            .map(|answer| serde_json::to_value(answer.0).unwrap())
            .map_err(|refused| refused.status())
        };
    }
    [
        ask!(stats::session_stats),
        ask!(stats::session_token_stats),
        ask!(stats::session_usage_analytics),
        ask!(cache_loss::cache_loss),
    ]
}

#[tokio::test]
async fn only_an_admin_gets_figures_of_chosen_users_and_everyone_else_keeps_their_own() {
    let Some(url) = cctui_server_kernel::test_support::db_url("stats_of_chosen_users") else {
        return;
    };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let me = user_with_usage(&pool, 2, 100).await;
    let person = ctx(me, false);
    let own = answers(&state, &person, "").await;

    let other = user_with_usage(&pool, 3, 1000).await;
    assert_eq!(answers(&state, &person, "").await, own, "another user's usage changes nothing");
    assert_eq!(answers(&state, &person, "users=").await, own);
    // The predicate the routes had when they took one owner.
    let before: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(DISTINCT s.id), COALESCE(SUM(u.input_tokens), 0)::bigint FROM sessions s \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         LEFT JOIN session_token_usage u ON u.session_id = s.id \
         WHERE ($1::uuid IS NULL OR m.user_id = $1)",
    )
    .bind(me)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, (2, 200));
    let of = |answers: &[Result<Value, StatusCode>; 4]| {
        let [counts, tokens, usage, _] = answers;
        json!([
            counts.as_ref().unwrap()["total"],
            tokens.as_ref().unwrap()["day"]["input"],
            usage.as_ref().unwrap()["models"][0]["input"]
        ])
    };
    assert_eq!(of(&own), json!([before.0, before.1, before.1]));

    for users in [format!("{other}"), format!("{me},{other}"), format!("{me}")] {
        let refused = answers(&state, &person, &format!("users={users}")).await;
        assert_eq!(refused, [const { Err(StatusCode::FORBIDDEN) }; 4], "users={users}");
    }

    let admin = ctx(Uuid::new_v4(), true);
    assert_eq!(answers(&state, &admin, &format!("users={me}")).await, own);
    let both = answers(&state, &admin, &format!("users={me},{other}")).await;
    assert_eq!(of(&both), json!([5, 3200, 3200]));
}
