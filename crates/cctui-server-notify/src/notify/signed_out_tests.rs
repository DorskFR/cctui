use sqlx::PgPool;
use uuid::Uuid;

use super::{SUBJECT, notify_once, path, settle};
use crate::notify::store::{self, Edge, Routing};

const ROUTING: Routing = Routing { ntfy: false, env_owner: None };

async fn seed(pool: &PgPool, scheme: &str) -> (Uuid, Uuid) {
    let (user, account, provider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $2)")
        .bind(user)
        .bind(format!("signed-out-{user}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'home')")
        .bind(account)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO account_providers \
           (id, user_id, account_id, provider, auth_scheme, encrypted_refresh_token) \
         VALUES ($1, $2, $3, 'anthropic', $4, 'first')",
    )
    .bind(provider)
    .bind(user)
    .bind(account)
    .bind(scheme)
    .execute(pool)
    .await
    .unwrap();
    (account, provider)
}

async fn pool(name: &str) -> Option<PgPool> {
    Some(PgPool::connect(&cctui_server_kernel::test_support::db_url(name)?).await.unwrap())
}

#[tokio::test]
async fn a_break_is_told_once_whoever_meets_it() {
    let Some(pool) = pool("signed_out_once").await else { return };
    let (account, provider) = seed(&pool, "oauth").await;
    let (a, b) =
        tokio::join!(notify_once(&pool, ROUTING, provider), notify_once(&pool, ROUTING, provider));
    let told: Vec<_> = [a.unwrap(), b.unwrap()].into_iter().flatten().collect();
    let [n] = &told[..] else { panic!("told {} times", told.len()) };
    assert_eq!(n.title, "Claude account home was signed out");
    assert_eq!(n.repeat_count, 1);
    assert_eq!(n.subject_kind.as_deref(), Some(SUBJECT));
    assert_eq!(path(n.subject_id.as_deref().unwrap()), Some(format!("/accounts/{account}")));
    store::transition(&pool, n.id, Edge::Dismiss).await.unwrap().unwrap();
    assert!(notify_once(&pool, ROUTING, provider).await.unwrap().is_none(), "dismissed stays so");
}

#[tokio::test]
async fn the_sign_in_settles_it_and_the_next_break_is_told() {
    let Some(pool) = pool("signed_out_settled").await else { return };
    let (_, provider) = seed(&pool, "oauth").await;
    let n = notify_once(&pool, ROUTING, provider).await.unwrap().unwrap();
    sqlx::query("UPDATE account_providers SET encrypted_refresh_token = 'second' WHERE id = $1")
        .bind(provider)
        .execute(&pool)
        .await
        .unwrap();
    settle(&pool, provider).await.unwrap();
    assert!(!store::is_open(&store::get(&pool, n.id).await.unwrap().unwrap()));
    let again = notify_once(&pool, ROUTING, provider).await.unwrap().unwrap();
    assert_ne!(again.id, n.id);
}

#[tokio::test]
async fn an_account_with_an_api_key_was_never_signed_in() {
    let Some(pool) = pool("signed_out_key").await else { return };
    let (_, provider) = seed(&pool, "api_key").await;
    assert!(notify_once(&pool, ROUTING, provider).await.unwrap().is_none());
}
