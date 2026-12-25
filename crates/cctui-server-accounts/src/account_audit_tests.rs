use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::{Extension, Json};
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::events::kind::SESSION_ACCOUNT_SWITCHED;
use cctui_server_kernel::schema::core::bootstrap;
use cctui_server_kernel::test_support::{db_url, with_isolated_database};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::accounts::{MoveProvider, move_provider};
use crate::gateway::mint::mint_env_for_account;
use crate::routes::account_pools::{create_pool, delete_pool, update_pool};
use crate::routes::account_redirects::{PutRedirectRequest, delete_redirect, put_redirect};
use crate::test_host::{Host, VAULT_KEY};
use cctui_proto::api::account_pools::{CreatePoolRequest, UpdatePoolRequest};

const POOL_CREATED: &str = "account_pool.created";
const POOL_UPDATED: &str = "account_pool.updated";
const POOL_DELETED: &str = "account_pool.deleted";
const REDIRECT_SET: &str = "account_redirect.set";
const REDIRECT_DELETED: &str = "account_redirect.deleted";
const PROVIDER_MOVED: &str = "account.provider_moved";

async fn shared_pool(test: &str) -> Option<PgPool> {
    let url = db_url(test)?;
    Some(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db"),
    )
}

async fn mk_user(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO users (id, name, key_hash) \
         VALUES (gen_random_uuid(), 'audit-' || gen_random_uuid(), gen_random_uuid()::text) \
         RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("seed user")
}

async fn mk_account(pool: &PgPool, user: Uuid, name: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
        .bind(user)
        .bind(format!("{name}-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .expect("seed account")
}

async fn mk_provider(pool: &PgPool, user: Uuid, account: Uuid, provider: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO account_providers (user_id, account_id, provider) \
         VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(user)
    .bind(account)
    .bind(provider)
    .fetch_one(pool)
    .await
    .expect("seed provider")
}

async fn mk_session(pool: &PgPool, user: Uuid) -> String {
    let sid = format!("audit-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, user_id, working_dir, status) \
         VALUES ($1, 'm', $2, '/w', 'active')",
    )
    .bind(&sid)
    .bind(user)
    .execute(pool)
    .await
    .expect("seed session");
    sid
}

fn ctx(user_id: Uuid) -> AuthContext {
    AuthContext {
        user_id,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: BTreeSet::new(),
        expires_at: None,
    }
}

async fn events_for_user(pool: &PgPool, kind: &str, user: Uuid) -> Vec<(String, Value)> {
    sqlx::query_as("SELECT actor, detail FROM events WHERE kind = $1 AND user_id = $2 ORDER BY id")
        .bind(kind)
        .bind(user)
        .fetch_all(pool)
        .await
        .expect("read events")
}

async fn events_for_session(pool: &PgPool, kind: &str, session: &str) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT actor, detail FROM events WHERE kind = $1 AND session_id = $2 ORDER BY id",
    )
    .bind(kind)
    .bind(session)
    .fetch_all(pool)
    .await
    .expect("read events")
}

async fn refuse_audit_events(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'audit refused'; END $$; \
         CREATE TRIGGER refuse_audit BEFORE INSERT ON events \
           FOR EACH ROW EXECUTE FUNCTION refuse_audit();",
    )
    .execute(pool)
    .await
    .expect("install refusing trigger");
}

async fn allow_audit_events(pool: &PgPool) {
    sqlx::raw_sql("DROP TRIGGER refuse_audit ON events; DROP FUNCTION refuse_audit();")
        .execute(pool)
        .await
        .expect("drop refusing trigger");
}

fn ids(list: &[Uuid]) -> Value {
    Value::Array(list.iter().map(|id| Value::String(id.to_string())).collect())
}

async fn pool_row(pool: &PgPool, id: Uuid) -> Option<(String, bool)> {
    sqlx::query_as("SELECT name, failover FROM account_pools WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read pool")
}

async fn pool_members(pool: &PgPool, id: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT account_id FROM account_pool_members WHERE pool_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .expect("read members")
}

fn create_request(name: &str, accounts: Vec<Uuid>) -> CreatePoolRequest {
    CreatePoolRequest {
        name: name.to_owned(),
        strategy: Some("ordered".to_owned()),
        failover: Some(false),
        accounts,
        user_id: None,
    }
}

fn rename_request(name: &str, accounts: Vec<Uuid>) -> UpdatePoolRequest {
    UpdatePoolRequest {
        name: Some(name.to_owned()),
        strategy: None,
        failover: Some(true),
        accounts: Some(accounts),
    }
}

#[tokio::test]
async fn pool_create_update_and_delete_each_record_who_changed_what_from_and_to() {
    let Some(pool) =
        shared_pool("pool_create_update_and_delete_each_record_who_changed_what_from_and_to").await
    else {
        return;
    };
    let host = Host::new(pool.clone());
    let owner = mk_user(&pool).await;
    let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
    let name = format!("pool-{owner}");

    let (_, Json(view)) = create_pool(
        State(host.clone()),
        Extension(ctx(owner)),
        Json(create_request(&name, vec![a])),
    )
    .await
    .expect("create pool");
    let pool_id = view.pool.id;
    let created = events_for_user(&pool, POOL_CREATED, owner).await;
    assert_eq!(created.len(), 1, "a created pool leaves one audit event: {created:?}");
    let (actor, detail) = &created[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["pool_id"], json!(pool_id));
    assert_eq!(detail["from"], Value::Null);
    assert_eq!(detail["to"]["name"], json!(name));
    assert_eq!(detail["to"]["members"], ids(&[a]));

    let _ = update_pool(
        State(host.clone()),
        Extension(ctx(owner)),
        Path(pool_id),
        Json(rename_request("renamed", vec![b, a])),
    )
    .await
    .expect("update pool");
    let updated = events_for_user(&pool, POOL_UPDATED, owner).await;
    assert_eq!(updated.len(), 1, "one edit, one audit event: {updated:?}");
    let (actor, detail) = &updated[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["pool_id"], json!(pool_id));
    assert_eq!(detail["from"]["name"], json!(name));
    assert_eq!(detail["to"]["name"], json!("renamed"));
    assert_eq!(detail["from"]["failover"], json!(false));
    assert_eq!(detail["to"]["failover"], json!(true));
    assert_eq!(detail["from"]["members"], ids(&[a]));
    assert_eq!(detail["to"]["members"], ids(&[b, a]));

    delete_pool(State(host.clone()), Extension(ctx(owner)), Path(pool_id))
        .await
        .expect("delete pool");
    let deleted = events_for_user(&pool, POOL_DELETED, owner).await;
    assert_eq!(deleted.len(), 1, "a deleted pool leaves one audit event: {deleted:?}");
    let (actor, detail) = &deleted[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["pool_id"], json!(pool_id));
    assert_eq!(detail["from"]["name"], json!("renamed"));
    assert_eq!(detail["from"]["members"], ids(&[b, a]));
    assert_eq!(detail["to"], Value::Null);
}

#[tokio::test]
async fn a_pool_change_whose_audit_event_fails_is_rolled_back() {
    with_isolated_database(
        "a_pool_change_whose_audit_event_fails_is_rolled_back",
        |pool| async move {
            bootstrap(&pool).await.expect("bootstrap core schema");
            let host = Host::new(pool.clone());
            let owner = mk_user(&pool).await;
            let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);

            refuse_audit_events(&pool).await;
            let refused = create_pool(
                State(host.clone()),
                Extension(ctx(owner)),
                Json(create_request("p", vec![a])),
            )
            .await;
            assert!(refused.is_err(), "a pool whose audit event fails must not be created");
            let pools: i64 =
                sqlx::query_scalar("SELECT count(*) FROM account_pools WHERE user_id = $1")
                    .bind(owner)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(pools, 0, "the refused create must leave no pool behind");

            allow_audit_events(&pool).await;
            let (_, Json(view)) = create_pool(
                State(host.clone()),
                Extension(ctx(owner)),
                Json(create_request("p", vec![a])),
            )
            .await
            .expect("create pool");
            let pool_id = view.pool.id;

            refuse_audit_events(&pool).await;
            let refused = update_pool(
                State(host.clone()),
                Extension(ctx(owner)),
                Path(pool_id),
                Json(rename_request("renamed", vec![b])),
            )
            .await;
            assert!(refused.is_err(), "an edit whose audit event fails must be refused");
            assert_eq!(pool_row(&pool, pool_id).await, Some(("p".to_owned(), false)));
            assert_eq!(pool_members(&pool, pool_id).await, vec![a], "membership must not change");

            let refused =
                delete_pool(State(host.clone()), Extension(ctx(owner)), Path(pool_id)).await;
            assert!(refused.is_err(), "a delete whose audit event fails must be refused");
            assert!(pool_row(&pool, pool_id).await.is_some(), "the pool must survive");
        },
    )
    .await;
}

fn redirect_request(to: Uuid) -> PutRedirectRequest {
    PutRedirectRequest {
        to_account: Some(to),
        to_model: None,
        family: "anthropic".to_owned(),
        match_model: None,
        until: None,
        reason: Some("weekly cap".to_owned()),
        user_id: None,
    }
}

#[tokio::test]
async fn a_redirect_set_and_delete_each_record_who_changed_what_from_and_to() {
    let Some(pool) =
        shared_pool("a_redirect_set_and_delete_each_record_who_changed_what_from_and_to").await
    else {
        return;
    };
    let host = Host::new(pool.clone());
    let owner = mk_user(&pool).await;
    let (a, b, c) = (
        mk_account(&pool, owner, "a").await,
        mk_account(&pool, owner, "b").await,
        mk_account(&pool, owner, "c").await,
    );
    mk_provider(&pool, owner, b, "anthropic").await;
    mk_provider(&pool, owner, c, "anthropic").await;

    let Json(rule) = put_redirect(
        State(host.clone()),
        Extension(ctx(owner)),
        Path(a),
        Json(redirect_request(b)),
    )
    .await
    .expect("set redirect");
    let _ = put_redirect(
        State(host.clone()),
        Extension(ctx(owner)),
        Path(a),
        Json(redirect_request(c)),
    )
    .await
    .expect("overwrite redirect");
    let set = events_for_user(&pool, REDIRECT_SET, owner).await;
    assert_eq!(set.len(), 2, "every write of a redirect leaves an audit event: {set:?}");
    let (actor, first) = &set[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(first["redirect_id"], json!(rule.id));
    assert_eq!(first["from"], Value::Null);
    assert_eq!(first["to"]["from_account"], json!(a));
    assert_eq!(first["to"]["to_account"], json!(b));
    assert_eq!(first["to"]["family"], json!("anthropic"));
    let (_, second) = &set[1];
    assert_eq!(second["from"]["to_account"], json!(b), "an overwrite names the target it replaced");
    assert_eq!(second["to"]["to_account"], json!(c));

    delete_redirect(State(host.clone()), Extension(ctx(owner)), Path(rule.id))
        .await
        .expect("delete redirect");
    let deleted = events_for_user(&pool, REDIRECT_DELETED, owner).await;
    assert_eq!(deleted.len(), 1, "a deleted redirect leaves one audit event: {deleted:?}");
    let (actor, detail) = &deleted[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["redirect_id"], json!(rule.id));
    assert_eq!(detail["from"]["to_account"], json!(c));
    assert_eq!(detail["to"], Value::Null);
}

#[tokio::test]
async fn a_redirect_change_whose_audit_event_fails_is_rolled_back() {
    with_isolated_database(
        "a_redirect_change_whose_audit_event_fails_is_rolled_back",
        |pool| async move {
            bootstrap(&pool).await.expect("bootstrap core schema");
            let host = Host::new(pool.clone());
            let owner = mk_user(&pool).await;
            let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
            mk_provider(&pool, owner, b, "anthropic").await;
            let rules = || async {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM account_redirects WHERE user_id = $1",
                )
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap()
            };

            refuse_audit_events(&pool).await;
            let refused = put_redirect(
                State(host.clone()),
                Extension(ctx(owner)),
                Path(a),
                Json(redirect_request(b)),
            )
            .await;
            assert!(refused.is_err(), "a redirect whose audit event fails must not be saved");
            assert_eq!(rules().await, 0);

            allow_audit_events(&pool).await;
            let Json(rule) = put_redirect(
                State(host.clone()),
                Extension(ctx(owner)),
                Path(a),
                Json(redirect_request(b)),
            )
            .await
            .expect("set redirect");
            refuse_audit_events(&pool).await;
            let refused =
                delete_redirect(State(host.clone()), Extension(ctx(owner)), Path(rule.id)).await;
            assert!(refused.is_err(), "a delete whose audit event fails must be refused");
            assert_eq!(rules().await, 1, "the rule must survive");
        },
    )
    .await;
}

async fn provider_account(pool: &PgPool, provider: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT account_id FROM account_providers WHERE id = $1")
        .bind(provider)
        .fetch_one(pool)
        .await
        .expect("read provider")
}

#[tokio::test]
async fn a_provider_move_records_who_moved_which_credential_from_and_to() {
    let Some(pool) =
        shared_pool("a_provider_move_records_who_moved_which_credential_from_and_to").await
    else {
        return;
    };
    let host = Host::new(pool.clone());
    let owner = mk_user(&pool).await;
    let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
    let provider = mk_provider(&pool, owner, a, "openai").await;

    let _ = move_provider(&host, &ctx(owner), (a, provider), MoveProvider { target_account_id: b })
        .await
        .expect("move provider");
    assert_eq!(provider_account(&pool, provider).await, b);
    let moved = events_for_user(&pool, PROVIDER_MOVED, owner).await;
    assert_eq!(moved.len(), 1, "a moved credential leaves one audit event: {moved:?}");
    let (actor, detail) = &moved[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["provider_id"], json!(provider));
    assert_eq!(detail["from_account_id"], json!(a));
    assert_eq!(detail["to_account_id"], json!(b));
}

#[tokio::test]
async fn a_provider_move_whose_audit_event_fails_is_rolled_back() {
    with_isolated_database(
        "a_provider_move_whose_audit_event_fails_is_rolled_back",
        |pool| async move {
            bootstrap(&pool).await.expect("bootstrap core schema");
            let host = Host::new(pool.clone());
            let owner = mk_user(&pool).await;
            let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
            let provider = mk_provider(&pool, owner, a, "openai").await;

            refuse_audit_events(&pool).await;
            let refused = move_provider(
                &host,
                &ctx(owner),
                (a, provider),
                MoveProvider { target_account_id: b },
            )
            .await;
            assert!(refused.is_err(), "a move whose audit event fails must be refused");
            assert_eq!(provider_account(&pool, provider).await, a, "the credential must stay put");
        },
    )
    .await;
}

async fn bound_provider(pool: &PgPool, session: &str) -> Uuid {
    sqlx::query_scalar("SELECT account_id FROM session_tokens WHERE session_id = $1")
        .bind(session)
        .fetch_one(pool)
        .await
        .expect("token row")
}

async fn session_account(pool: &PgPool, session: &str) -> Option<String> {
    sqlx::query_scalar("SELECT account_id FROM sessions WHERE id = $1")
        .bind(session)
        .fetch_one(pool)
        .await
        .expect("session row")
}

#[tokio::test]
async fn a_remint_onto_another_account_records_who_moved_the_session_from_and_to() {
    let Some(pool) =
        shared_pool("a_remint_onto_another_account_records_who_moved_the_session_from_and_to")
            .await
    else {
        return;
    };
    let host = Host::new(pool.clone());
    let owner = mk_user(&pool).await;
    let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
    let (pa, pb) = (
        mk_provider(&pool, owner, a, "anthropic").await,
        mk_provider(&pool, owner, b, "anthropic").await,
    );
    let sid = mk_session(&pool, owner).await;

    mint_env_for_account(&host, pa, "anthropic", &sid, Some(owner)).await.expect("first mint");
    mint_env_for_account(&host, pa, "anthropic", &sid, Some(owner)).await.expect("same account");
    assert!(
        events_for_session(&pool, SESSION_ACCOUNT_SWITCHED, &sid).await.is_empty(),
        "binding a session and re-minting the same account move nothing"
    );

    mint_env_for_account(&host, pb, "anthropic", &sid, Some(owner)).await.expect("re-mint");
    assert_eq!(bound_provider(&pool, &sid).await, pb);
    assert_eq!(session_account(&pool, &sid).await, Some(pb.to_string()));
    let switched = events_for_session(&pool, SESSION_ACCOUNT_SWITCHED, &sid).await;
    assert_eq!(switched.len(), 1, "the re-mint moved the session: {switched:?}");
    let (actor, detail) = &switched[0];
    assert_eq!(actor, &format!("user:{owner}"));
    assert_eq!(detail["from_account_id"], json!(pa));
    assert_eq!(detail["to_account_id"], json!(pb));
    assert_eq!(detail["family"], json!("anthropic"));
}

#[tokio::test]
async fn a_remint_whose_audit_event_fails_keeps_the_old_binding() {
    with_isolated_database(
        "a_remint_whose_audit_event_fails_keeps_the_old_binding",
        |pool| async move {
            bootstrap(&pool).await.expect("bootstrap core schema");
            let host = Host::new(pool.clone());
            let owner = mk_user(&pool).await;
            let (a, b) = (mk_account(&pool, owner, "a").await, mk_account(&pool, owner, "b").await);
            let (pa, pb) = (
                mk_provider(&pool, owner, a, "anthropic").await,
                mk_provider(&pool, owner, b, "anthropic").await,
            );
            let sid = mk_session(&pool, owner).await;
            mint_env_for_account(&host, pa, "anthropic", &sid, Some(owner))
                .await
                .expect("first mint");

            refuse_audit_events(&pool).await;
            let refused = mint_env_for_account(&host, pb, "anthropic", &sid, Some(owner)).await;
            assert!(refused.is_err(), "a re-mint whose audit event fails must be refused");
            assert_eq!(bound_provider(&pool, &sid).await, pa, "the live token must stay bound");
            assert_eq!(session_account(&pool, &sid).await, Some(pa.to_string()));
        },
    )
    .await;
}

type ResetRow = (Uuid, String, String, Option<String>, Option<Uuid>);
type Claims = Arc<tokio::sync::Mutex<Vec<(Value, Vec<ResetRow>)>>>;

async fn reset_rows(pool: &PgPool, provider: Uuid) -> Vec<ResetRow> {
    sqlx::query_as(
        "SELECT id, outcome, idempotency_key, credit_id, requested_by \
           FROM account_limit_resets WHERE provider_id = $1 ORDER BY at",
    )
    .bind(provider)
    .fetch_all(pool)
    .await
    .expect("read limit resets")
}

#[tokio::test(flavor = "current_thread")]
async fn a_limit_reset_is_recorded_pending_before_the_claim_and_completed_after() {
    let Some(pool) =
        shared_pool("a_limit_reset_is_recorded_pending_before_the_claim_and_completed_after").await
    else {
        return;
    };
    let host = Host::new(pool.clone());
    let owner = mk_user(&pool).await;
    let account = mk_account(&pool, owner, "codex").await;
    let provider: Uuid = sqlx::query_scalar(
        "INSERT INTO account_providers \
           (user_id, account_id, provider, auth_scheme, encrypted_access_token, expires_at, \
            provider_account_id) \
         VALUES ($1, $2, 'openai', 'oauth', $3, now() + interval '1 hour', 'chatgpt-acct') \
         RETURNING id",
    )
    .bind(owner)
    .bind(account)
    .bind(cctui_crypto::encrypt("upstream-access", &VAULT_KEY))
    .fetch_one(&pool)
    .await
    .expect("seed codex provider");

    let seen: Claims = Arc::default();
    let upstream = axum::Router::new().fallback(axum::routing::post({
        let (pool, seen) = (pool.clone(), seen.clone());
        move |Json(body): Json<Value>| async move {
            let rows = reset_rows(&pool, provider).await;
            seen.lock().await.push((body, rows));
            Json(json!({ "outcome": "alreadyRedeemed" }))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    crate::routes::limit_reset::CONSUME_URL.set(Some(format!("http://{addr}/consume")));

    let out = crate::routes::limit_reset::redeem(
        &host,
        provider,
        "openai",
        Some("credit-1".to_owned()),
        Some(owner),
    )
    .await
    .expect("redeem");
    crate::routes::limit_reset::CONSUME_URL.set(None);
    server.abort();
    assert_eq!(out.outcome, "already_redeemed");

    let seen = std::mem::take(&mut *seen.lock().await);
    assert_eq!(seen.len(), 1, "one claim reaches upstream");
    let (body, at_claim) = &seen[0];
    let key = body["redeem_request_id"].as_str().expect("claim carries its key").to_owned();
    assert_eq!(at_claim.len(), 1, "a pending audit row must exist before the upstream claim");
    let (pending_id, outcome, pending_key, credit, requested_by) = &at_claim[0];
    assert_eq!(outcome, "pending");
    assert_eq!(pending_key, &key);
    assert_eq!(credit.as_deref(), Some("credit-1"));
    assert_eq!(*requested_by, Some(owner));

    let after = reset_rows(&pool, provider).await;
    assert_eq!(after.len(), 1, "the claim completes its pending row: {after:?}");
    assert_eq!(&after[0].0, pending_id);
    assert_eq!(after[0].1, "already_redeemed");
    assert_eq!(after[0].2, key);
}

/// Two servers share a database, each with its own reading from before the claim,
/// and upstream is not asked again yet.
#[tokio::test(flavor = "current_thread")]
async fn a_claimed_reset_is_gone_from_every_server_at_once() {
    use crate::gateway::usage::cache_usage;
    use cctui_server_kernel::accounts_types::UsageContext;

    let Some(pool) = shared_pool("a_claimed_reset_is_gone_from_every_server_at_once").await else {
        return;
    };
    let owner = mk_user(&pool).await;
    let account = mk_account(&pool, owner, "codex").await;
    let provider: Uuid = sqlx::query_scalar(
        "INSERT INTO account_providers \
           (user_id, account_id, provider, auth_scheme, encrypted_access_token, expires_at, \
            provider_account_id) \
         VALUES ($1, $2, 'openai', 'oauth', $3, now() + interval '1 hour', 'chatgpt-acct') \
         RETURNING id",
    )
    .bind(owner)
    .bind(account)
    .bind(cctui_crypto::encrypt("upstream-access", &VAULT_KEY))
    .fetch_one(&pool)
    .await
    .expect("seed codex provider");
    let before = json!({
        "five_hour": { "utilization": 100.0 },
        "reset_credits": { "available_count": 2, "credits": [
            { "id": "spent", "status": "available" },
            { "id": "open", "status": "available" },
        ] },
    });
    sqlx::query(
        "INSERT INTO account_usage_reads (account_id, read_after, reading, read_at) \
         VALUES ($1, now() + interval '1 minute', $2, now())",
    )
    .bind(provider)
    .bind(&before)
    .execute(&pool)
    .await
    .expect("seed the shared reading");
    let (claiming, other) = (Host::new(pool.clone()), Host::new(pool.clone()));
    for host in [&claiming, &other] {
        cache_usage(host.usage_cache(), provider, Some(before.clone()));
    }

    let upstream = axum::Router::new()
        .fallback(axum::routing::post(|| async { Json(json!({ "outcome": "reset" })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    crate::routes::limit_reset::CONSUME_URL.set(Some(format!("http://{addr}/consume")));
    let out = crate::routes::limit_reset::redeem(
        &claiming,
        provider,
        "openai",
        Some("spent".to_owned()),
        Some(owner),
    )
    .await
    .expect("redeem");
    crate::routes::limit_reset::CONSUME_URL.set(None);
    server.abort();
    assert_eq!(out.outcome, "reset");

    for (name, host) in [("claiming", claiming), ("other", other)] {
        let Json(rows) =
            crate::routes::accounts::all_accounts_usage(State(host), Extension(ctx(owner)))
                .await
                .expect("usage list");
        let offered: Vec<&str> = rows[0].usage.limit_resets.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(offered, ["open"], "the {name} server still offers a claimed reset");
    }
}
