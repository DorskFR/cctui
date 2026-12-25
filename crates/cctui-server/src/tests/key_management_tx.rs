use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::context::KernelContext;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

pub(super) const USER: [Scope; 3] = [Scope::Read, Scope::Spawn, Scope::Dispatch];

pub(super) struct Db {
    url: String,
    pub(super) pool: sqlx::PgPool,
    pub(super) state: AppState,
}

pub(super) async fn db(name: &str) -> Option<Db> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool =
        PgPoolOptions::new().max_connections(8).connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    Some(Db { url, pool, state })
}

pub(super) async fn seed_user(pool: &sqlx::PgPool, ceiling: &[Scope]) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("key-mgmt-tx-{uid}"))
        .bind(format!("not-a-sha-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, ceiling).await.unwrap();
    uid
}

pub(super) struct Key {
    pub(super) token: String,
    pub(super) id: Uuid,
}

/// `last_used_at` is set so the auth layer's touch does not queue on a held row.
pub(super) async fn key(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("key-mgmt-tx"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    let id = register_key(pool, new, grant).await.unwrap();
    sqlx::query("UPDATE auth_keys SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    Key { token, id }
}

pub(super) async fn call(
    state: AppState,
    token: String,
    method: Method,
    uri: String,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state);
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |json| Body::from(json.to_string())));
    let response = app.oneshot(request.unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

pub(super) async fn live(pool: &sqlx::PgPool, token: &str) -> bool {
    let fresh = AppState::for_test(pool.clone());
    call(fresh, token.to_owned(), Method::GET, "/me".to_owned(), None).await.0 == StatusCode::OK
}

pub(super) async fn grant_of(pool: &sqlx::PgPool, key_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT scope FROM key_acls WHERE key_id = $1 ORDER BY scope")
        .bind(key_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

pub(super) async fn cleanup(pool: &sqlx::PgPool, users: &[Uuid]) {
    for uid in users {
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
    }
}

async fn hold(
    pool: &sqlx::PgPool,
    keys: &[Uuid],
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    hold_users(pool, &[], keys).await
}

async fn hold_users(
    pool: &sqlx::PgPool,
    users: &[Uuid],
    keys: &[Uuid],
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(users)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM auth_keys WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(keys)
        .execute(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

async fn waiting_behind(probe: &sqlx::PgPool, holder: i32) -> i64 {
    sqlx::query_scalar(
        "WITH RECURSIVE blocked(pid) AS ( \
             SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
             UNION \
             SELECT a.pid FROM pg_stat_activity a, blocked b \
             WHERE b.pid = ANY(pg_blocking_pids(a.pid)) \
         ) SELECT count(*) FROM blocked",
    )
    .bind(holder)
    .fetch_one(probe)
    .await
    .unwrap()
}

async fn wait_behind(url: &str, holder: i32) {
    let probe = sqlx::PgPool::connect(url).await.expect("connect test db");
    let deadline = Instant::now() + Duration::from_secs(10);
    while waiting_behind(&probe, holder).await == 0 {
        assert!(Instant::now() < deadline, "the request never queued on the held row");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn spawn_call(
    db: &Db,
    token: &str,
    method: Method,
    uri: String,
    body: Option<Value>,
) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    tokio::spawn(call(db.state.clone(), token.to_owned(), method, uri, body))
}

#[tokio::test]
async fn a_revoke_is_refused_when_the_target_is_widened_past_the_caller_mid_flight() {
    let name = "a_revoke_is_refused_when_the_target_is_widened_past_the_caller_mid_flight";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read]).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    let wide =
        cctui_server_kernel::key_authority::Grant::fixture([Scope::Read, Scope::Spawn], None);
    cctui_server_kernel::key_authority::replace_key_scopes(&mut lock, sibling.id, &wide)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "a read-only key revoked a sibling widened to read+spawn on a stale check: {body}"
    );
    assert!(live(&db.pool, &sibling.token).await, "the widened sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_flight_cannot_complete_its_revoke() {
    let name = "a_caller_revoked_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &USER).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(caller.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert!(!code.is_success(), "a key revoked mid-request still revoked a sibling: {code} {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_revoked_mid_flight_cannot_complete_a_scope_edit() {
    let name = "an_admin_revoked_mid_flight_cannot_complete_a_scope_edit";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "dispatch"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(admin_key.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert!(!code.is_success(), "a revoked admin key widened a key mid-request: {code} {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_scope_edit_does_not_land_on_a_key_revoked_mid_flight() {
    let name = "a_scope_edit_does_not_land_on_a_key_revoked_mid_flight";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(target.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::NOT_FOUND, "an edit landed on a key revoked under it: {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_delegated_key_still_revokes_a_narrower_sibling() {
    let name = "a_delegated_key_still_revokes_a_narrower_sibling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;
    let wider = key(&db.pool, me, &USER).await;

    let uri = format!("/users/{me}/keys/{}", wider.id);
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{body}");

    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri.clone(), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    assert!(!live(&db.pool, &sibling.token).await);
    assert!(live(&db.pool, &wider.token).await);

    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "a second revoke finds nothing: {body}");

    let uri = format!("/users/{me}/keys/{}", Uuid::new_v4());
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_still_edits_a_live_key_and_misses_an_unknown_one() {
    let name = "an_admin_still_edits_a_live_key_and_misses_an_unknown_one";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read", "spawn"]);
    assert!(live(&db.pool, &target.token).await, "an edit keeps the secret working");

    let uri = format!("/users/{owner}/keys/{}/acls", Uuid::new_v4());
    let body = Some(json!({ "scopes": ["read"] }));
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{out}");
    cleanup(&db.pool, &[admin, owner]).await;
}

async fn seed_legacy_user(pool: &sqlx::PgPool, ceiling: &[Scope], token: &str) -> Uuid {
    let uid = seed_user(pool, ceiling).await;
    sqlx::query("UPDATE users SET key_hash = $1 WHERE id = $2")
        .bind(sha256_hex(token))
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    uid
}

async fn legacy_token(pool: &sqlx::PgPool, uid: Uuid) -> (String, Uuid) {
    let token = user_token(&mint_secret());
    let id = sqlx::query_scalar(
        "INSERT INTO user_tokens (user_id, token_hash, label) VALUES ($1, $2, NULL) RETURNING id",
    )
    .bind(uid)
    .bind(sha256_hex(&token))
    .fetch_one(pool)
    .await
    .unwrap();
    (token, id)
}

#[tokio::test]
async fn an_admin_demoted_mid_flight_cannot_widen_a_key() {
    let name = "an_admin_demoted_mid_flight_cannot_widen_a_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[admin], &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "dispatch"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, admin, &USER).await.unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::FORBIDDEN, "a demoted admin widened a key mid-request: {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_caller_narrowed_mid_flight_cannot_revoke_a_wider_sibling() {
    let name = "a_caller_narrowed_mid_flight_cannot_revoke_a_wider_sibling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let sibling = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    let narrow = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], None);
    cctui_server_kernel::key_authority::replace_key_scopes(&mut lock, caller.id, &narrow)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "a key narrowed to read revoked a read+spawn one: {body}"
    );
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_ceiling_change_queues_behind_an_in_flight_key_edit() {
    let name = "a_ceiling_change_queues_behind_an_in_flight_key_edit";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (lock, holder) = hold(&db.pool, &[target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    let uri = format!("/users/{owner}/acls");
    let ceiling =
        spawn_call(&db, &admin_key.token, Method::PATCH, uri, Some(json!({ "scopes": ["read"] })));

    let probe = sqlx::PgPool::connect(&db.url).await.expect("connect test db");
    let deadline = Instant::now() + Duration::from_secs(10);
    while waiting_behind(&probe, holder).await < 2 {
        assert!(
            !ceiling.is_finished(),
            "the owner's ceiling changed while an edit of its key was between check and commit"
        );
        assert!(Instant::now() < deadline, "the ceiling change never queued behind the edit");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, out) = ceiling.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, who) =
        call(db.state.clone(), target.token.clone(), Method::GET, "/me".into(), None).await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["scopes"], json!(["read"]), "the later ceiling bounds the edited key");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_legacy_token_revoked_mid_flight_cannot_complete_its_revoke() {
    let name = "a_legacy_token_revoked_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let (token, token_id) = legacy_token(&db.pool, me).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE user_tokens SET revoked_at = now() WHERE id = $1")
        .bind(token_id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a revoked legacy token revoked a key: {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_primary_rotated_mid_flight_cannot_complete_its_revoke() {
    let name = "a_legacy_primary_rotated_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &primary, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE users SET key_hash = 'rotated-' || gen_random_uuid()::text WHERE id = $1")
        .bind(me)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a rotated-out primary revoked a key: {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn live_legacy_credentials_still_revoke_a_sibling() {
    let name = "live_legacy_credentials_still_revoke_a_sibling";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let (token, _) = legacy_token(&db.pool, me).await;

    for caller in [&primary, &token] {
        let sibling = key(&db.pool, me, &[Scope::Read]).await;
        let uri = format!("/users/{me}/keys/{}", sibling.id);
        let (code, body) = call(db.state.clone(), caller.clone(), Method::DELETE, uri, None).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
        assert!(!live(&db.pool, &sibling.token).await);
    }
    cleanup(&db.pool, &[me]).await;
}

async fn standing(
    pool: &sqlx::PgPool,
    caller: &cctui_server_kernel::auth::AuthContext,
    token: &str,
    target: Uuid,
) -> Option<std::collections::BTreeSet<Scope>> {
    use cctui_server_kernel::key_authority::{Locked, ManagedKey};
    let mut tx = pool.begin().await.unwrap();
    match ManagedKey::lock(&mut tx, caller, &sha256_hex(token), caller.user_id, target)
        .await
        .unwrap()
    {
        Locked::Target { caller, .. } => Some(caller.scopes.clone()),
        Locked::CallerGone => None,
        Locked::Missing => panic!("the target is live"),
    }
}

fn context(user_id: Uuid, key_id: Uuid) -> cctui_server_kernel::auth::AuthContext {
    cctui_server_kernel::auth::AuthContext {
        user_id,
        key_id,
        machine_id: None,
        scopes: Scope::all().into_iter().collect(),
        expires_at: None,
    }
}

#[tokio::test]
async fn a_break_glass_context_is_held_to_its_keys_row() {
    let name = "a_break_glass_context_is_held_to_its_keys_row";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let env = key(&db.pool, admin, &Scope::all()).await;
    let target = key(&db.pool, admin, &[Scope::Read]).await;
    let glass = context(admin, Uuid::nil());

    let scopes = standing(&db.pool, &glass, &env.token, target.id).await;
    assert_eq!(scopes, Some(Scope::all().into_iter().collect()), "a live env key keeps admin");

    let unseeded = user_token(&mint_secret());
    assert_eq!(
        standing(&db.pool, &glass, &unseeded, target.id).await,
        None,
        "no row, no authority"
    );

    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(env.id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(standing(&db.pool, &glass, &env.token, target.id).await, None, "a revoked env key");
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn a_legacy_machine_key_stands_until_revoked() {
    let name = "a_legacy_machine_key_stands_until_revoked";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &[Scope::Read, Scope::Admin]).await;
    let target = key(&db.pool, me, &[Scope::Read]).await;
    let token = user_token(&mint_secret());
    let mid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
    )
    .bind(mid)
    .bind(me)
    .bind(format!("host-{mid}"))
    .bind(sha256_hex(&token))
    .execute(&db.pool)
    .await
    .unwrap();
    let machine = context(me, mid);

    let scopes = standing(&db.pool, &machine, &token, target.id).await;
    assert_eq!(scopes, Some(std::iter::once(Scope::Read).collect()), "a machine never holds admin");

    sqlx::query("UPDATE machines SET revoked_at = now() WHERE id = $1")
        .bind(mid)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(standing(&db.pool, &machine, &token, target.id).await, None);
    cleanup(&db.pool, &[me]).await;
}

async fn keys_of(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE user_id = $1")
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_admin_demoted_mid_mint_cannot_mint_for_another_user() {
    let name = "an_admin_demoted_mid_mint_cannot_mint_for_another_user";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;

    for (uri, body) in [
        (format!("/users/{owner}/keys"), json!({ "label": "x", "scopes": ["read", "spawn"] })),
        (format!("/users/{owner}/tokens"), json!({ "label": "x" })),
    ] {
        cctui_server_kernel::store::acls::set_user_ceiling(
            &mut db.pool.acquire().await.unwrap(),
            admin,
            &Scope::all(),
        )
        .await
        .unwrap();
        let before = keys_of(&db.pool, owner).await;
        let (mut lock, holder) = hold_users(&db.pool, &[admin, owner], &[admin_key.id]).await;
        let mint = spawn_call(&db, &admin_key.token, Method::POST, uri.clone(), Some(body));
        wait_behind(&db.url, holder).await;
        cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, admin, &USER).await.unwrap();
        lock.commit().await.unwrap();

        let (code, out) = mint.await.unwrap();
        assert_eq!(
            code,
            StatusCode::FORBIDDEN,
            "{uri}: a demoted admin minted for another user: {out}"
        );
        assert_eq!(keys_of(&db.pool, owner).await, before, "{uri}: nothing was minted");
    }
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_mint_cannot_mint() {
    let name = "a_caller_revoked_mid_mint_cannot_mint";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;

    for (uri, body) in [
        (format!("/users/{me}/keys"), json!({ "label": "x", "scopes": ["read"] })),
        (format!("/users/{me}/tokens"), json!({ "label": "x" })),
    ] {
        let caller = key(&db.pool, me, &USER).await;
        let before = keys_of(&db.pool, me).await;
        let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id]).await;
        let mint = spawn_call(&db, &caller.token, Method::POST, uri.clone(), Some(body));
        wait_behind(&db.url, holder).await;
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
            .bind(caller.id)
            .execute(&mut *lock)
            .await
            .unwrap();
        lock.commit().await.unwrap();

        let (code, out) = mint.await.unwrap();
        assert_eq!(
            code,
            StatusCode::UNAUTHORIZED,
            "{uri}: a key revoked mid-request minted: {out}"
        );
        assert_eq!(keys_of(&db.pool, me).await, before, "{uri}: nothing was minted");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_token_revoked_mid_mint_cannot_mint() {
    let name = "a_legacy_token_revoked_mid_mint_cannot_mint";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let (token, token_id) = legacy_token(&db.pool, me).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[]).await;
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read"] }));
    let mint = spawn_call(&db, &token, Method::POST, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE user_tokens SET revoked_at = now() WHERE id = $1")
        .bind(token_id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = mint.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a revoked legacy token minted: {out}");
    assert_eq!(keys_of(&db.pool, me).await, 0, "nothing was minted");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_mint_is_capped_by_a_ceiling_lowered_mid_flight() {
    let name = "a_mint_is_capped_by_a_ceiling_lowered_mid_flight";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &USER).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id]).await;
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
    let mint = spawn_call(&db, &caller.token, Method::POST, uri, body);
    wait_behind(&db.url, holder).await;
    cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, me, &[Scope::Read])
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = mint.await.unwrap();
    assert_eq!(code, StatusCode::OK, "{out}");
    let kid: Uuid = serde_json::from_value(out["id"].clone()).unwrap();
    assert_eq!(
        grant_of(&db.pool, kid).await,
        ["read"],
        "granted past the ceiling it committed under"
    );
    assert_eq!(out["scopes"], json!(["read"]), "the response reports what was granted");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn live_callers_still_mint_on_both_routes() {
    let name = "live_callers_still_mint_on_both_routes";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let (token, _) = legacy_token(&db.pool, me).await;
    let modern = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;

    for caller in [&primary, &token, &modern.token] {
        let uri = format!("/users/{me}/keys");
        let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
        let (code, out) = call(db.state.clone(), caller.clone(), Method::POST, uri, body).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let uri = format!("/users/{me}/tokens");
        let body = Some(json!({ "label": "x" }));
        let (code, out) = call(db.state.clone(), caller.clone(), Method::POST, uri, body).await;
        assert_eq!(code, StatusCode::OK, "{out}");
    }
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
    let (_, out) = call(db.state.clone(), modern.token.clone(), Method::POST, uri, body).await;
    assert_eq!(out["scopes"], json!(["read", "spawn"]), "still capped by the issuer");
    cleanup(&db.pool, &[me]).await;
}

const ENROLLER: [Scope; 4] = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll];

pub(super) async fn authenticates(pool: &sqlx::PgPool, token: &str) -> bool {
    cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone()).validate(token).await.is_some()
}

pub(super) struct Credential {
    pub(super) id: Uuid,
    pub(super) token: String,
}

pub(super) async fn dispatcher(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Credential {
    let id = Uuid::new_v4();
    let token = cctui_server_kernel::auth::machine_token(&mint_secret());
    let hash = sha256_hex(&token);
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash, key_preview) \
         VALUES ($1, $2, $3, 'http', $4, 'prev')",
    )
    .bind(id)
    .bind(uid)
    .bind(format!("d-{id}"))
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: Some("prev"),
        label: Some("d"),
        kind: "dispatcher",
        machine_id: None,
        dispatcher_id: Some(id),
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    register_key(pool, new, grant).await.unwrap();
    Credential { id, token }
}

async fn deleted(pool: &sqlx::PgPool, dispatcher: Uuid) -> bool {
    sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM dispatchers WHERE id = $1")
        .bind(dispatcher)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_short_lived_enroll_key_cannot_retire_a_permanent_dispatcher() {
    let name = "a_short_lived_enroll_key_cannot_retire_a_permanent_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let brief = key(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '1 day' WHERE id = $1")
        .bind(brief.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let target = dispatcher(&db.pool, me, &USER).await;

    let uri = format!("/dispatchers/{}", target.id);
    let (code, body) = call(db.state.clone(), brief.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a 1-day read+enroll key retired a dispatcher: {body}");
    assert!(!deleted(&db.pool, target.id).await);
    assert!(authenticates(&db.pool, &target.token).await, "the dispatcher key still works");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn the_owners_full_key_retires_its_dispatcher() {
    let name = "the_owners_full_key_retires_its_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let full = key(&db.pool, me, &ENROLLER).await;
    let target = dispatcher(&db.pool, me, &USER).await;

    let uri = format!("/dispatchers/{}", target.id);
    let (code, body) =
        call(db.state.clone(), full.token.clone(), Method::DELETE, uri.clone(), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    assert!(deleted(&db.pool, target.id).await);
    assert!(!authenticates(&db.pool, &target.token).await, "its key is revoked");
    let (code, body) = call(db.state.clone(), full.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_delete_cannot_retire_a_dispatcher() {
    let name = "a_caller_revoked_mid_delete_cannot_retire_a_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let caller = key(&db.pool, me, &ENROLLER).await;
    let target = dispatcher(&db.pool, me, &USER).await;
    let target_key: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE dispatcher_id = $1")
        .bind(target.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id, target_key]).await;
    let uri = format!("/dispatchers/{}", target.id);
    let delete = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(caller.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = delete.await.unwrap();
    assert_eq!(
        code,
        StatusCode::UNAUTHORIZED,
        "a key revoked mid-request retired a dispatcher: {body}"
    );
    assert!(!deleted(&db.pool, target.id).await);
    assert!(authenticates(&db.pool, &target.token).await);
    cleanup(&db.pool, &[me]).await;
}

pub(super) async fn legacy_machine(pool: &sqlx::PgPool, uid: Uuid) -> Credential {
    let id = Uuid::new_v4();
    let token = cctui_server_kernel::auth::machine_token(&mint_secret());
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
    )
    .bind(id)
    .bind(uid)
    .bind(format!("host-{id}"))
    .bind(sha256_hex(&token))
    .execute(pool)
    .await
    .unwrap();
    Credential { id, token }
}

pub(super) async fn machine(
    pool: &sqlx::PgPool,
    uid: Uuid,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Credential {
    let host = legacy_machine(pool, uid).await;
    let hash = sha256_hex(&host.token);
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: Some("prev"),
        label: Some("host"),
        kind: "machine",
        machine_id: Some(host.id),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], None);
    let key_id = register_key(pool, new, grant).await.unwrap();
    sqlx::query("UPDATE auth_keys SET expires_at = $1 WHERE id = $2")
        .bind(expires_at)
        .bind(key_id)
        .execute(pool)
        .await
        .unwrap();
    host
}

pub(super) async fn rotate(db: &Db, admin: &str, machine: Uuid) -> (StatusCode, Value) {
    let uri = format!("/admin/machines/{machine}/rotate");
    call(db.state.clone(), admin.to_owned(), Method::POST, uri, None).await
}

pub(super) async fn key_expiry(
    pool: &sqlx::PgPool,
    token: &str,
) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn rotating_a_live_machine_key_keeps_its_expiry() {
    let name = "rotating_a_live_machine_key_keeps_its_expiry";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let at = chrono::Utc::now() + chrono::Duration::days(10);
    let host = machine(&db.pool, owner, Some(at)).await;
    let before = key_expiry(&db.pool, &host.token).await;

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await, "the new key works");
    assert!(!authenticates(&db.pool, &host.token).await, "the old key is retired");
    assert_eq!(key_expiry(&db.pool, fresh).await, before, "rotation keeps the lifetime");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn rotating_an_expired_machine_key_as_a_full_admin_yields_a_working_key() {
    let name = "rotating_an_expired_machine_key_as_a_full_admin_yields_a_working_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = primary(&db.pool, admin).await;
    let owner = seed_user(&db.pool, &USER).await;
    let past = chrono::Utc::now() - chrono::Duration::days(1);
    let host = machine(&db.pool, owner, Some(past)).await;

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await, "rotation handed back a dead key: {out}");
    assert_eq!(key_expiry(&db.pool, fresh).await, None, "renewed by a permanent full admin");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_narrowed_admin_renews_another_owners_expired_or_legacy_machine_key() {
    let name = "a_narrowed_admin_renews_another_owners_expired_or_legacy_machine_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let owner = seed_user(&db.pool, &USER).await;
    let past = chrono::Utc::now() - chrono::Duration::days(1);

    for host in [machine(&db.pool, owner, Some(past)).await, legacy_machine(&db.pool, owner).await]
    {
        let (code, out) = rotate(&db, &narrow.token, host.id).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let fresh = out["key"].as_str().unwrap();
        assert!(authenticates(&db.pool, fresh).await);
        assert_eq!(key_expiry(&db.pool, fresh).await, None, "a renewal is permanent");
    }
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_full_admin_renews_a_legacy_machine_key() {
    let name = "a_full_admin_renews_a_legacy_machine_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = primary(&db.pool, admin).await;
    let owner = seed_user(&db.pool, &[Scope::Read, Scope::Spawn, Scope::Admin]).await;
    let host = legacy_machine(&db.pool, owner).await;
    assert!(authenticates(&db.pool, &host.token).await, "the legacy key works");

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await);
    assert!(!authenticates(&db.pool, &host.token).await, "the legacy secret is retired");
    assert_eq!(key_expiry(&db.pool, fresh).await, None);
    let kid: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(fresh))
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(grant_of(&db.pool, kid).await, ["read", "spawn"], "a machine never holds admin");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_machine_rotation_is_never_half_applied() {
    let name = "a_machine_rotation_is_never_half_applied";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = primary(&db.pool, admin).await;
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let host_key: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE machine_id = $1")
        .bind(host.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (lock, holder) = hold(&db.pool, &[host_key]).await;
    let uri = format!("/admin/machines/{}/rotate", host.id);
    let rotation = spawn_call(&db, &admin_key.token, Method::POST, uri, None);
    wait_behind(&db.url, holder).await;
    let (machine_hash, key_hash): (String, String) = sqlx::query_as(
        "SELECT m.key_hash, k.key_hash FROM machines m JOIN auth_keys k ON k.id = $2 WHERE m.id = $1",
    )
    .bind(host.id)
    .bind(host_key)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(machine_hash, key_hash, "the machine row moved before its key did");
    lock.commit().await.unwrap();

    let (code, out) = rotation.await.unwrap();
    assert_eq!(code, StatusCode::OK, "{out}");
    assert!(authenticates(&db.pool, out["key"].as_str().unwrap()).await);
    cleanup(&db.pool, &[admin, owner]).await;
}

pub(super) async fn primary(pool: &sqlx::PgPool, uid: Uuid) -> Key {
    let ceiling: Vec<Scope> = cctui_server_kernel::store::acls::user_ceiling(pool, uid)
        .await
        .unwrap()
        .into_iter()
        .collect();
    let primary = key(pool, uid, &ceiling).await;
    sqlx::query("UPDATE users SET key_hash = $1 WHERE id = $2")
        .bind(sha256_hex(&primary.token))
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    primary
}

pub(super) async fn expiring(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Key {
    let brief = key(pool, uid, scopes).await;
    sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '1 day' WHERE id = $1")
        .bind(brief.id)
        .execute(pool)
        .await
        .unwrap();
    brief
}

#[tokio::test]
async fn only_a_key_holding_its_ceiling_rotates_a_primary_key() {
    let name = "only_a_key_holding_its_ceiling_rotates_a_primary_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let uri = format!("/admin/users/{admin}/rotate");

    for refused in narrowed_admins(&db.pool, admin).await {
        let (code, out) =
            call(db.state.clone(), refused.token, Method::POST, uri.clone(), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed admin minted a primary: {out}");
    }
    for allowed in
        [expiring(&db.pool, admin, &Scope::all()).await, key(&db.pool, admin, &Scope::all()).await]
    {
        let (code, out) =
            call(db.state.clone(), allowed.token.clone(), Method::POST, uri.clone(), None).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        assert!(authenticates(&db.pool, out["key"].as_str().unwrap()).await);
    }
    cleanup(&db.pool, &[admin]).await;
}

async fn users_named(pool: &sqlx::PgPool, name: &str) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(name)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn only_a_key_holding_its_ceiling_creates_a_user() {
    let name = "only_a_key_holding_its_ceiling_creates_a_user";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let wanted = format!("created-{}", Uuid::new_v4());
    let body = || Some(json!({ "name": wanted }));

    for refused in narrowed_admins(&db.pool, admin).await {
        let (code, out) =
            call(db.state.clone(), refused.token, Method::POST, "/admin/users".into(), body())
                .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed admin created a user: {out}");
        assert!(users_named(&db.pool, &wanted).await.is_empty(), "no half-created user");
    }

    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let (code, out) =
        call(db.state.clone(), brief.token.clone(), Method::POST, "/admin/users".into(), body())
            .await;
    assert_eq!(code, StatusCode::OK, "a 1-day key holding the whole ceiling creates users: {out}");
    let created: Uuid = serde_json::from_value(out["id"].clone()).unwrap();
    let uri = format!("/users/{created}/acls");
    let (code, acls) = call(db.state.clone(), brief.token.clone(), Method::GET, uri, None).await;
    assert_eq!(code, StatusCode::OK, "{acls}");
    assert_eq!(acls["scopes"], json!(["read", "spawn", "dispatch", "enroll"]));
    let (code, who) = call(
        db.state.clone(),
        out["key"].as_str().unwrap().to_owned(),
        Method::GET,
        "/me".into(),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["key_expires_at"], Value::Null, "the primary outlives its creator: {who}");
    cleanup(&db.pool, &[admin, created]).await;
}

#[tokio::test]
async fn any_admin_rotates_another_owners_permanent_machine_key_and_it_stays_permanent() {
    let name = "any_admin_rotates_another_owners_permanent_machine_key_and_it_stays_permanent";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let [narrowed, _] = narrowed_admins(&db.pool, admin).await;

    for caller in [expiring(&db.pool, admin, &Scope::all()).await, narrowed] {
        let host = machine(&db.pool, owner, None).await;
        let (code, out) = rotate(&db, &caller.token, host.id).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let fresh = out["key"].as_str().unwrap();
        assert!(authenticates(&db.pool, fresh).await);
        assert!(!authenticates(&db.pool, &host.token).await);
        assert_eq!(key_expiry(&db.pool, fresh).await, None);
    }
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn an_expiring_admin_edits_and_revokes_a_key_that_outlives_it() {
    let name = "an_expiring_admin_edits_and_revokes_a_key_that_outlives_it";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "dispatch"] }));

    let (code, out) = call(db.state.clone(), brief.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["dispatch", "read", "spawn"]);
    let uri = format!("/users/{owner}/keys/{}", target.id);
    let (code, out) = call(db.state.clone(), brief.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!live(&db.pool, &target.token).await);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_self_revoke_takes_the_user_row_before_its_key() {
    let name = "a_self_revoke_takes_the_user_row_before_its_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let mine = primary(&db.pool, me).await;

    let (lock, holder) = hold_users(&db.pool, &[me], &[]).await;
    let revoke = spawn_call(&db, &mine.token, Method::DELETE, "/me/key".into(), None);
    wait_behind(&db.url, holder).await;
    let mut probe = db.pool.begin().await.unwrap();
    let free = sqlx::query("SELECT id FROM auth_keys WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(mine.id)
        .execute(&mut *probe)
        .await;
    probe.rollback().await.unwrap();
    assert!(free.is_ok(), "the revoke held the key row while waiting for the user row: {free:?}");
    lock.commit().await.unwrap();

    let (code, out) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!authenticates(&db.pool, &mine.token).await);
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_plugin_token_stands_as_a_plugin() {
    let name = "a_legacy_plugin_token_stands_as_a_plugin";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, me, &[Scope::Read]).await;
    let token = user_token(&mint_secret());
    sqlx::query("INSERT INTO user_tokens (user_id, token_hash, label) VALUES ($1, $2, 'plugin:x')")
        .bind(me)
        .bind(sha256_hex(&token))
        .execute(&db.pool)
        .await
        .unwrap();

    let scopes = standing(&db.pool, &context(me, Uuid::new_v4()), &token, target.id).await;
    assert_eq!(
        scopes,
        Some(std::iter::once(Scope::Read).collect()),
        "a plugin token holds read only"
    );
    cleanup(&db.pool, &[me]).await;
}

pub(super) async fn signed_in(pool: &sqlx::PgPool, uid: Uuid, kind: &str, scopes: &[Scope]) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("sign-in"),
        kind,
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: (kind == "passkey").then(Uuid::new_v4),
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    let id = register_key(pool, new, grant).await.unwrap();
    sqlx::query("UPDATE auth_keys SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    Key { token, id }
}

#[tokio::test]
async fn the_env_admin_creates_a_user_and_rotates_its_primary() {
    let name = "the_env_admin_creates_a_user_and_rotates_its_primary";
    let Some(db) = db(name).await else { return };
    let root = seed_user(&db.pool, &Scope::all()).await;
    let env = signed_in(&db.pool, root, "admin", &Scope::all()).await;

    let body = Some(json!({ "name": format!("env-made-{}", Uuid::new_v4()) }));
    let (code, out) =
        call(db.state.clone(), env.token.clone(), Method::POST, "/admin/users".into(), body).await;
    assert_eq!(code, StatusCode::OK, "the root credential creates users: {out}");
    let created: Uuid = serde_json::from_value(out["id"].clone()).unwrap();
    let uri = format!("/admin/users/{created}/rotate");
    let (code, rotated) = call(db.state.clone(), env.token.clone(), Method::POST, uri, None).await;
    assert_eq!(code, StatusCode::OK, "{rotated}");
    assert!(authenticates(&db.pool, rotated["key"].as_str().unwrap()).await);
    assert!(
        !authenticates(&db.pool, out["key"].as_str().unwrap()).await,
        "the old primary is gone"
    );
    cleanup(&db.pool, &[root, created]).await;
}

#[tokio::test]
async fn an_enroll_less_full_ceiling_session_rotates_a_user_but_cannot_enroll() {
    let name = "an_enroll_less_full_ceiling_session_rotates_a_user_but_cannot_enroll";
    let Some(db) = db(name).await else { return };
    let no_enroll = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Admin];
    let admin = seed_user(&db.pool, &no_enroll).await;
    let session = signed_in(&db.pool, admin, "passkey", &no_enroll).await;
    let other = seed_user(&db.pool, &USER).await;

    let uri = format!("/admin/users/{other}/rotate");
    let (code, out) = call(db.state.clone(), session.token.clone(), Method::POST, uri, None).await;
    assert_eq!(code, StatusCode::OK, "a full-ceiling sign-in provisions without enroll: {out}");

    let (code, who) =
        call(db.state.clone(), session.token.clone(), Method::GET, "/me".into(), None).await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["can_provision"], json!(false), "it may not enroll permanently: {who}");
    for (uri, body) in [
        ("/enroll", json!({ "hostname": "h", "kind": "persistent", "permanent": true })),
        ("/dispatcher/enroll", json!({ "name": format!("d-{admin}"), "permanent": true })),
    ] {
        let (code, out) =
            call(db.state.clone(), session.token.clone(), Method::POST, uri.into(), Some(body))
                .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{uri}: {out}");
    }
    cleanup(&db.pool, &[admin, other]).await;
}

#[tokio::test]
async fn a_dispatch_machine_is_never_given_a_key_by_rotation() {
    let name = "a_dispatch_machine_is_never_given_a_key_by_rotation";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = primary(&db.pool, admin).await;
    let owner = seed_user(&db.pool, &USER).await;
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, 'retired:' || $1::text, 'dispatch', 'prev')",
    )
    .bind(id)
    .bind(owner)
    .bind(format!("dispatch-{id}"))
    .execute(&db.pool)
    .await
    .unwrap();

    let (code, out) = rotate(&db, &admin_key.token, id).await;
    assert_eq!(code, StatusCode::CONFLICT, "a dispatch machine got a key: {out}");
    let hash: String = sqlx::query_scalar("SELECT key_hash FROM machines WHERE id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(hash, format!("retired:{id}"));
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE machine_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(keys, 0, "no credential was registered");
    cleanup(&db.pool, &[admin, owner]).await;
}

struct Workforce {
    owner: Key,
    dispatcher_key: Uuid,
    dispatcher_token: String,
    worker: String,
}

async fn workforce(pool: &sqlx::PgPool, me: Uuid) -> Workforce {
    let owner = key(pool, me, &USER).await;
    let dispatcher = dispatcher(pool, me, &USER).await;
    let dispatcher_key: Uuid =
        sqlx::query_scalar("SELECT id FROM auth_keys WHERE dispatcher_id = $1")
            .bind(dispatcher.id)
            .fetch_one(pool)
            .await
            .unwrap();
    let worker = cctui_server_kernel::auth::machine_token(&mint_secret());
    let new = NewKey {
        user_id: me,
        key_hash: &sha256_hex(&worker),
        key_preview: None,
        label: Some("worker"),
        kind: "ephemeral",
        machine_id: None,
        dispatcher_id: None,
        session_id: Some("key-mgmt-tx-worker"),
        passkey_id: None,
    };
    let expires = Some(chrono::Utc::now() + chrono::Duration::hours(1));
    let grant = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], expires);
    let worker_id = register_key(pool, new, grant).await.unwrap();
    cctui_server_kernel::key_authority::bind_worker_key(pool, worker_id, dispatcher.id)
        .await
        .unwrap();
    Workforce { owner, dispatcher_key, dispatcher_token: dispatcher.token, worker }
}

#[tokio::test]
async fn revoking_a_dispatcher_key_drops_its_cached_workers() {
    let name = "revoking_a_dispatcher_key_drops_its_cached_workers";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let crew = workforce(&db.pool, me).await;
    let auth = db.state.auth_config().clone();
    assert!(auth.validate(&crew.worker).await.is_some(), "the worker is cached while live");

    let uri = format!("/users/{me}/keys/{}", crew.dispatcher_key);
    let (code, out) =
        call(db.state.clone(), crew.owner.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(auth.validate(&crew.worker).await.is_none(), "a cached worker outlived its dispatcher");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_dispatcher_revoking_its_own_key_drops_its_cached_workers() {
    let name = "a_dispatcher_revoking_its_own_key_drops_its_cached_workers";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let crew = workforce(&db.pool, me).await;
    let auth = db.state.auth_config().clone();
    assert!(auth.validate(&crew.worker).await.is_some(), "the worker is cached while live");

    let (code, out) = call(
        db.state.clone(),
        crew.dispatcher_token.clone(),
        Method::DELETE,
        "/me/key".into(),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(auth.validate(&crew.worker).await.is_none(), "a cached worker outlived its dispatcher");
    cleanup(&db.pool, &[me]).await;
}

async fn ceiling_of(pool: &sqlx::PgPool, uid: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT scope FROM user_acls WHERE user_id = $1 ORDER BY scope")
        .bind(uid)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn only_a_key_holding_its_ceiling_widens_a_ceiling() {
    let name = "only_a_key_holding_its_ceiling_widens_a_ceiling";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let target = seed_user(&db.pool, &USER).await;
    let uri = format!("/users/{target}/acls");
    let set = |scopes: Value| Some(json!({ "scopes": scopes }));

    let wide = json!(["read", "spawn", "dispatch", "admin"]);
    for refused in narrowed_admins(&db.pool, admin).await {
        let (code, out) =
            call(db.state.clone(), refused.token, Method::PATCH, uri.clone(), set(wide.clone()))
                .await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed admin raised a ceiling: {out}");
        assert_eq!(ceiling_of(&db.pool, target).await, ["dispatch", "read", "spawn"]);
    }
    let [narrowed, _] = narrowed_admins(&db.pool, admin).await;
    let (code, out) =
        call(db.state.clone(), narrowed.token, Method::PATCH, uri.clone(), set(json!(["read"])))
            .await;
    assert_eq!(code, StatusCode::NO_CONTENT, "narrowing needs only an admin: {out}");
    assert_eq!(ceiling_of(&db.pool, target).await, ["read"]);

    let (code, out) =
        call(db.state.clone(), brief.token.clone(), Method::PATCH, uri, set(wide)).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "a 1-day key holding the whole ceiling: {out}");
    assert_eq!(ceiling_of(&db.pool, target).await, ["admin", "dispatch", "read", "spawn"]);
    cleanup(&db.pool, &[admin, target]).await;
}

async fn disabled(pool: &sqlx::PgPool, uid: Uuid) -> bool {
    sqlx::query_scalar("SELECT disabled_at IS NOT NULL FROM users WHERE id = $1")
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn only_a_key_holding_its_ceiling_re_enables_a_user() {
    let name = "only_a_key_holding_its_ceiling_re_enables_a_user";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let brief = expiring(&db.pool, admin, &Scope::all()).await;
    let target = seed_user(&db.pool, &USER).await;
    let uri = format!("/admin/users/{target}");
    let flag = |on: bool| Some(json!({ "disabled": on }));

    let [narrowed, _] = narrowed_admins(&db.pool, admin).await;
    let (code, out) =
        call(db.state.clone(), narrowed.token, Method::PATCH, uri.clone(), flag(true)).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "disabling needs only an admin: {out}");
    assert!(disabled(&db.pool, target).await);
    for refused in narrowed_admins(&db.pool, admin).await {
        let (code, out) =
            call(db.state.clone(), refused.token, Method::PATCH, uri.clone(), flag(false)).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed admin re-enabled a user: {out}");
        assert!(disabled(&db.pool, target).await, "the user stays disabled");
    }

    let (code, out) =
        call(db.state.clone(), brief.token.clone(), Method::PATCH, uri, flag(false)).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "a 1-day key holding the whole ceiling: {out}");
    assert!(!disabled(&db.pool, target).await);
    cleanup(&db.pool, &[admin, target]).await;
}

#[tokio::test]
async fn can_dispatch_takes_and_gives_the_dispatch_scope() {
    let name = "can_dispatch_takes_and_gives_the_dispatch_scope";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let whole = key(&db.pool, admin, &Scope::all()).await;
    let target = seed_user(&db.pool, &USER).await;
    let theirs = key(&db.pool, target, &USER).await;
    let uri = format!("/admin/users/{target}");
    let flag = |on: bool| Some(json!({ "can_dispatch": on }));
    let auth = db.state.auth_config();
    let dispatches =
        async || auth.validate(&theirs.token).await.is_some_and(|ctx| ctx.has(Scope::Dispatch));
    let listed = async || {
        let list = "/admin/users".to_owned();
        let (_, users) = call(db.state.clone(), whole.token.clone(), Method::GET, list, None).await;
        let id = json!(target);
        let row = users.as_array().unwrap().iter().find(|u| u["id"] == id).cloned();
        row.unwrap()["can_dispatch"].clone()
    };
    assert!(dispatches().await);
    assert_eq!(listed().await, true);

    let [narrowed, _] = narrowed_admins(&db.pool, admin).await;
    let (code, out) =
        call(db.state.clone(), narrowed.token, Method::PATCH, uri.clone(), flag(false)).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "narrowing needs only an admin: {out}");
    assert_eq!(ceiling_of(&db.pool, target).await, ["read", "spawn"]);
    assert!(!dispatches().await, "the user's cached key still dispatches");
    assert_eq!(listed().await, false);

    for refused in narrowed_admins(&db.pool, admin).await {
        let (code, out) =
            call(db.state.clone(), refused.token, Method::PATCH, uri.clone(), flag(true)).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed admin raised a ceiling: {out}");
        assert_eq!(ceiling_of(&db.pool, target).await, ["read", "spawn"]);
    }
    let (code, out) = call(db.state.clone(), whole.token, Method::PATCH, uri, flag(true)).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(ceiling_of(&db.pool, target).await, ["dispatch", "read", "spawn"]);
    assert!(dispatches().await);
    cleanup(&db.pool, &[admin, target]).await;
}

async fn machine_key_id(pool: &sqlx::PgPool, machine: Uuid) -> Uuid {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE machine_id = $1")
        .bind(machine)
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE auth_keys SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn machine_row_free(pool: &sqlx::PgPool, machine: Uuid) -> Result<(), sqlx::Error> {
    let mut probe = pool.begin().await.unwrap();
    let free = sqlx::query("SELECT id FROM machines WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(machine)
        .execute(&mut *probe)
        .await
        .map(drop);
    probe.rollback().await.unwrap();
    free
}

#[tokio::test]
async fn revoking_a_machine_takes_its_keys_before_its_row() {
    let name = "revoking_a_machine_takes_its_keys_before_its_row";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let host_key = machine_key_id(&db.pool, host.id).await;

    let (lock, holder) = hold(&db.pool, &[host_key]).await;
    let uri = format!("/admin/machines/{}", host.id);
    let revoke = spawn_call(&db, &admin_key.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    let free = machine_row_free(&db.pool, host.id).await;
    assert!(free.is_ok(), "the revoke held the machine row while waiting for its key: {free:?}");
    lock.commit().await.unwrap();

    let (code, out) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!authenticates(&db.pool, &host.token).await);
    cleanup(&db.pool, &[admin, owner]).await;
}

async fn revoke_own(db: &Db, token: &str, machine: Uuid) -> (StatusCode, Value) {
    let uri = format!("/machines/{machine}");
    call(db.state.clone(), token.to_owned(), Method::DELETE, uri, None).await
}

#[tokio::test]
async fn a_person_revokes_their_own_machine() {
    let name = "a_person_revokes_their_own_machine";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let mine = key(&db.pool, me, &USER).await;
    let host = machine(&db.pool, me, None).await;
    let spare = machine(&db.pool, me, None).await;
    let host_key = machine_key_id(&db.pool, host.id).await;
    let worker = issued_worker(&db.pool, me, host_key).await;
    let auth = db.state.auth_config().clone();
    for cached in [&host.token, &worker] {
        assert!(auth.validate(cached).await.is_some(), "cached while live");
    }

    let (code, out) = revoke_own(&db, &mine.token, host.id).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    for cached in [&host.token, &worker] {
        assert!(auth.validate(cached).await.is_none(), "the cache outlived the revoke");
    }
    assert!(!authenticates(&db.pool, &host.token).await);
    assert!(authenticates(&db.pool, &spare.token).await, "the other machine keeps its key");
    let listed = "/machines/resources".to_owned();
    let (_, rows) = call(db.state.clone(), mine.token.clone(), Method::GET, listed, None).await;
    let ids: Vec<&Value> = rows.as_array().unwrap().iter().map(|r| &r["machine_id"]).collect();
    assert_eq!(ids, [&json!(spare.id)], "a revoked machine leaves the person's list");
    let (code, out) = revoke_own(&db, &mine.token, host.id).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "revoked already: {out}");
    cleanup(&db.pool, &[me]).await;
}

/// A session of `user` on `machine`, and the token its worker uses the accounts with.
async fn worker_token(pool: &sqlx::PgPool, user: Uuid, provider: Uuid, machine: Uuid) -> String {
    let (session, token) = (Uuid::new_v4().to_string(), format!("cctui_s_{}", Uuid::new_v4()));
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, working_dir, user_id, machine_uuid, adapter_id) \
         VALUES ($1, 'm', '/w', $2, $3, 'claude-code')",
    )
    .bind(&session)
    .bind(user)
    .bind(machine)
    .execute(pool)
    .await
    .unwrap();
    mint(pool, &session, provider, &token).await;
    token
}

async fn mint(pool: &sqlx::PgPool, session: &str, provider: Uuid, token: &str) {
    sqlx::query(
        "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
    )
    .bind(cctui_server_kernel::auth::sha256_hex(token))
    .bind(session)
    .bind(provider)
    .execute(pool)
    .await
    .unwrap();
}

/// An account of `user` with one sign-in; returns the sign-in's id.
async fn login(pool: &sqlx::PgPool, user: Uuid) -> Uuid {
    let (account, provider) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'lost laptop')")
        .bind(account)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO account_providers \
             (id, user_id, provider, encrypted_refresh_token, account_id) \
         VALUES ($1, $2, 'anthropic', 'x', $3)",
    )
    .bind(provider)
    .bind(user)
    .bind(account)
    .execute(pool)
    .await
    .unwrap();
    provider
}

/// Revoked, it would cut off every running and later worker of its person.
#[tokio::test]
async fn the_row_of_dispatched_workers_is_revoked_by_nobody() {
    use cctui_server_accounts::gateway::credentials::resolve_account;
    let name = "the_row_of_dispatched_workers_is_revoked_by_nobody";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let mine = key(&db.pool, me, &USER).await;
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let workers = machine(&db.pool, me, None).await;
    sqlx::query("UPDATE machines SET kind = 'dispatch' WHERE id = $1")
        .bind(workers.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let provider = login(&db.pool, me).await;
    let token = worker_token(&db.pool, me, provider, workers.id).await;

    let (code, out) = revoke_own(&db, &mine.token, workers.id).await;
    assert_eq!(code, StatusCode::CONFLICT, "{out}");
    let uri = format!("/admin/machines/{}", workers.id);
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::CONFLICT, "{out}");
    assert!(resolve_account(&db.state, &token).await.unwrap().is_some());

    sqlx::query("UPDATE machines SET revoked_at = now() - interval '1 year' WHERE id = $1")
        .bind(workers.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let served = resolve_account(&db.state, &token).await.unwrap();
    assert!(served.is_some(), "an older server let an admin revoke it");
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();
    cleanup(&db.pool, &[me, admin]).await;
}

/// A lost laptop: with the machine its sessions lose the accounts, whoever revokes
/// it. The sessions of another machine go on.
#[tokio::test]
async fn revoking_a_machine_ends_the_account_access_of_its_sessions() {
    use cctui_server_accounts::gateway::credentials::resolve_account;
    let name = "revoking_a_machine_ends_the_account_access_of_its_sessions";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let mine = key(&db.pool, me, &USER).await;
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let provider = login(&db.pool, me).await;
    let spare = machine(&db.pool, me, None).await;
    let kept = worker_token(&db.pool, me, provider, spare.id).await;
    let resolves = async |token: &str| resolve_account(&db.state, token).await.unwrap().is_some();

    for by_admin in [false, true] {
        let lost = machine(&db.pool, me, None).await;
        let token = worker_token(&db.pool, me, provider, lost.id).await;
        assert!(resolves(&token).await, "live before");
        let (code, out) = if by_admin {
            let uri = format!("/admin/machines/{}", lost.id);
            call(db.state.clone(), admin_key.token.clone(), Method::DELETE, uri, None).await
        } else {
            revoke_own(&db, &mine.token, lost.id).await
        };
        assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
        let (session, ended): (String, bool) = sqlx::query_as(
            "SELECT session_id, revoked_at IS NOT NULL FROM session_tokens WHERE token_hash = $1",
        )
        .bind(cctui_server_kernel::auth::sha256_hex(&token))
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(ended, "revoked with the machine, by_admin: {by_admin}");
        assert!(!resolves(&token).await);

        let late = format!("cctui_s_{}", Uuid::new_v4());
        mint(&db.pool, &session, provider, &late).await;
        assert!(!resolves(&late).await, "one minted at the same moment is no use either");
    }
    assert!(resolves(&kept).await, "the other machine's worker goes on");
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();
    cleanup(&db.pool, &[me, admin]).await;
}

/// Its token was minted before the session registered, and now it never will.
#[tokio::test]
async fn a_launch_in_flight_loses_the_accounts_with_its_machine() {
    use cctui_server_accounts::gateway::credentials::resolve_account;
    let name = "a_launch_in_flight_loses_the_accounts_with_its_machine";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let mine = key(&db.pool, me, &USER).await;
    let provider = login(&db.pool, me).await;
    let (lost, spare) = (machine(&db.pool, me, None).await, machine(&db.pool, me, None).await);
    let launch = async |machine: Uuid| {
        let (session, token) = (Uuid::new_v4().to_string(), format!("cctui_s_{}", Uuid::new_v4()));
        mint(&db.pool, &session, provider, &token).await;
        sqlx::query(
            "INSERT INTO machine_launches (command_id, session_id, machine_id, user_id, \
             acting_user_id, adapter_id, working_dir) \
             VALUES (gen_random_uuid(), $1, $2, $3, $3, 'claude-code', '/w')",
        )
        .bind(&session)
        .bind(machine)
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();
        (session, token)
    };
    let resolves = async |token: &str| resolve_account(&db.state, token).await.unwrap().is_some();
    let (moved, in_flight) = launch(lost.id).await;
    let (_, elsewhere) = launch(spare.id).await;
    assert!(resolves(&in_flight).await && resolves(&elsewhere).await, "live before");

    let (code, out) = revoke_own(&db, &mine.token, lost.id).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!resolves(&in_flight).await);
    assert!(resolves(&elsewhere).await, "the other machine's launch goes on");

    sqlx::query(
        "INSERT INTO sessions (id, machine_id, working_dir, user_id, machine_uuid, adapter_id) \
         VALUES ($1, 'm', '/w', $2, $3, 'claude-code')",
    )
    .bind(&moved)
    .bind(me)
    .bind(spare.id)
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(resolves(&in_flight).await, "a registered session is where its row says");
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn nobody_revokes_somebody_elses_machine_as_their_own() {
    let name = "nobody_revokes_somebody_elses_machine_as_their_own";
    let Some(db) = db(name).await else { return };
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let other = seed_user(&db.pool, &USER).await;
    let theirs = key(&db.pool, other, &USER).await;
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    sqlx::query(
        "INSERT INTO resource_shares (resource_type, resource_id, grantee_id) \
         VALUES ('machine', $1, $2)",
    )
    .bind(host.id)
    .bind(other)
    .execute(&db.pool)
    .await
    .unwrap();

    for (who, token) in [("a grantee", &theirs.token), ("an admin", &admin_key.token)] {
        let (code, out) = revoke_own(&db, token, host.id).await;
        assert_eq!(code, StatusCode::NOT_FOUND, "{who}: {out}");
    }
    assert!(authenticates(&db.pool, &host.token).await, "the machine is untouched");
    cleanup(&db.pool, &[owner, other, admin]).await;
}

#[tokio::test]
async fn a_key_that_could_not_issue_the_machines_cannot_revoke_it() {
    let name = "a_key_that_could_not_issue_the_machines_cannot_revoke_it";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, me, None).await;
    let host_key = machine_key_id(&db.pool, host.id).await;
    sqlx::query("INSERT INTO key_acls (key_id, scope) VALUES ($1, 'dispatch')")
        .bind(host_key)
        .execute(&db.pool)
        .await
        .unwrap();
    let reader = key(&db.pool, me, &[Scope::Read]).await;
    let narrower = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let sibling = machine(&db.pool, me, None).await;
    let door = dispatcher(&db.pool, me, &USER).await;
    for (who, token) in [
        ("a read-only key", &reader.token),
        ("a narrower key", &narrower.token),
        ("the machine's own key", &host.token),
        ("another machine's key", &sibling.token),
        ("a dispatcher's key", &door.token),
    ] {
        let (code, out) = revoke_own(&db, token, host.id).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{who}: {out}");
    }
    assert!(authenticates(&db.pool, &host.token).await, "the machine is untouched");

    sqlx::query("UPDATE machines SET kind = 'dispatch' WHERE id = $1")
        .bind(sibling.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let mine = key(&db.pool, me, &USER).await;
    let (code, out) = revoke_own(&db, &mine.token, sibling.id).await;
    assert_eq!(code, StatusCode::CONFLICT, "the row of dispatched workers stays: {out}");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn deenrolling_takes_the_keys_before_the_machine_row() {
    let name = "deenrolling_takes_the_keys_before_the_machine_row";
    let Some(db) = db(name).await else { return };
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let host_key = machine_key_id(&db.pool, host.id).await;
    assert!(authenticates(&db.pool, &host.token).await);

    let (lock, holder) = hold(&db.pool, &[host_key]).await;
    let deenroll = spawn_call(&db, &host.token, Method::POST, "/deenroll".into(), None);
    wait_behind(&db.url, holder).await;
    let free = machine_row_free(&db.pool, host.id).await;
    assert!(free.is_ok(), "deenroll held the machine row while waiting for its key: {free:?}");
    let gone: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM machines WHERE id = $1")
            .bind(host.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!gone, "the machine was deleted while its key still authenticated");
    lock.commit().await.unwrap();

    let (code, out) = deenroll.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(!authenticates(&db.pool, &host.token).await);
    cleanup(&db.pool, &[owner]).await;
}

#[tokio::test]
async fn rotation_keeps_a_machine_keys_narrower_grant() {
    let name = "rotation_keeps_a_machine_keys_narrower_grant";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let host =
        machine(&db.pool, owner, Some(chrono::Utc::now() + chrono::Duration::days(10))).await;

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(out["key"].as_str().unwrap()))
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(grant_of(&db.pool, fresh).await, ["read"], "rotation widened a read-only machine");
    cleanup(&db.pool, &[admin, owner]).await;
}

async fn keyless_dispatcher(pool: &sqlx::PgPool, uid: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash, key_preview) \
         VALUES ($1, $2, $3, 'http', $4, 'prev')",
    )
    .bind(id)
    .bind(uid)
    .bind(format!("legacy-{id}"))
    .bind(sha256_hex(&mint_secret()))
    .execute(pool)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn a_keyless_dispatcher_is_retired_only_by_a_key_holding_the_ceiling() {
    let name = "a_keyless_dispatcher_is_retired_only_by_a_key_holding_the_ceiling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let narrow = key(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let brief = expiring(&db.pool, me, &ENROLLER).await;
    let target = keyless_dispatcher(&db.pool, me).await;
    let uri = format!("/dispatchers/{target}");

    let (code, out) =
        call(db.state.clone(), narrow.token.clone(), Method::DELETE, uri.clone(), None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a partial key retired a keyless dispatcher: {out}");
    assert!(!deleted(&db.pool, target).await);
    let (code, out) = call(db.state.clone(), brief.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "expiry is no condition: {out}");
    assert!(deleted(&db.pool, target).await);
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn the_env_admin_token_cannot_revoke_itself() {
    let name = "the_env_admin_token_cannot_revoke_itself";
    let Some(db) = db(name).await else { return };
    let root = seed_user(&db.pool, &Scope::all()).await;
    let env = signed_in(&db.pool, root, "admin", &Scope::all()).await;

    let (code, out) =
        call(db.state.clone(), env.token.clone(), Method::DELETE, "/me/key".into(), None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "the configured env token revoked its own row: {out}");
    assert!(
        out.to_string().contains("CCTUI_ADMIN_TOKENS"),
        "the refusal says where the token lives: {out}"
    );
    assert!(authenticates(&db.pool, &env.token).await, "break-glass still works");
    cleanup(&db.pool, &[root]).await;
}

async fn issued_worker(pool: &sqlx::PgPool, me: Uuid, issuer: Uuid) -> String {
    let worker = cctui_server_kernel::auth::machine_token(&mint_secret());
    let new = NewKey {
        user_id: me,
        key_hash: &sha256_hex(&worker),
        key_preview: None,
        label: Some("worker"),
        kind: "ephemeral",
        machine_id: None,
        dispatcher_id: None,
        session_id: Some("key-mgmt-tx-issued"),
        passkey_id: None,
    };
    let expires = Some(chrono::Utc::now() + chrono::Duration::hours(1));
    let grant = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], expires);
    let id = register_key(pool, new, grant).await.unwrap();
    cctui_server_kernel::key_authority::bind_worker_issuer(pool, id, issuer).await.unwrap();
    worker
}

#[tokio::test]
async fn revoking_an_issuing_key_drops_its_cached_workers() {
    let name = "revoking_an_issuing_key_drops_its_cached_workers";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let owner = key(&db.pool, me, &USER).await;
    let auth = db.state.auth_config().clone();

    for by_owner in [true, false] {
        let issuer = key(&db.pool, me, &USER).await;
        let worker = issued_worker(&db.pool, me, issuer.id).await;
        assert!(auth.validate(&worker).await.is_some(), "the worker is cached while live");
        let (token, uri) = if by_owner {
            (owner.token.clone(), format!("/users/{me}/keys/{}", issuer.id))
        } else {
            (issuer.token.clone(), "/me/key".to_owned())
        };
        let (code, out) = call(db.state.clone(), token, Method::DELETE, uri, None).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
        assert!(
            auth.validate(&worker).await.is_none(),
            "by_owner={by_owner}: a cached worker outlived the key that issued it"
        );
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn revoking_an_issuing_machine_drops_its_cached_workers() {
    let name = "revoking_an_issuing_machine_drops_its_cached_workers";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let me = seed_user(&db.pool, &USER).await;
    let auth = db.state.auth_config().clone();

    for by_admin in [true, false] {
        let host = machine(&db.pool, me, None).await;
        let host_key = machine_key_id(&db.pool, host.id).await;
        let worker = issued_worker(&db.pool, me, host_key).await;
        assert!(auth.validate(&worker).await.is_some(), "the worker is cached while live");
        let (token, method, uri) = if by_admin {
            (admin_key.token.clone(), Method::DELETE, format!("/admin/machines/{}", host.id))
        } else {
            (host.token.clone(), Method::POST, "/deenroll".to_owned())
        };
        let (code, out) = call(db.state.clone(), token, method, uri, None).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
        assert!(
            auth.validate(&worker).await.is_none(),
            "by_admin={by_admin}: a cached worker outlived the machine that issued it"
        );
    }
    cleanup(&db.pool, &[admin, me]).await;
}

async fn labelled_token(pool: &sqlx::PgPool, uid: Uuid, label: &str) -> (String, Uuid) {
    let token = user_token(&mint_secret());
    let id = sqlx::query_scalar(
        "INSERT INTO user_tokens (user_id, token_hash, label) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(uid)
    .bind(sha256_hex(&token))
    .bind(label)
    .fetch_one(pool)
    .await
    .unwrap();
    (token, id)
}

async fn label_of(pool: &sqlx::PgPool, token_id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT label FROM user_tokens WHERE id = $1")
        .bind(token_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_relabel_never_moves_a_token_into_or_out_of_a_plugin() {
    let name = "a_relabel_never_moves_a_token_into_or_out_of_a_plugin";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let me = seed_user(&db.pool, &USER).await;
    let (plugin, plugin_id) = labelled_token(&db.pool, me, "plugin:ghreview").await;
    let (_, human_id) = labelled_token(&db.pool, me, "laptop").await;
    let relabel = |id: Uuid, label: &str| {
        let uri = format!("/admin/users/{me}/tokens/{id}");
        call(
            db.state.clone(),
            admin_key.token.clone(),
            Method::PATCH,
            uri,
            Some(json!({ "label": label })),
        )
    };

    let (code, out) = relabel(plugin_id, "laptop").await;
    assert_eq!(code, StatusCode::CONFLICT, "a plugin token was relabelled as a person's: {out}");
    assert_eq!(label_of(&db.pool, plugin_id).await.as_deref(), Some("plugin:ghreview"));
    let resolved = cctui_server_kernel::auth::AuthConfig::new(vec![], db.pool.clone())
        .validate_principal(&plugin)
        .await
        .expect("the plugin token authenticates");
    assert!(
        matches!(resolved.kind, cctui_server_kernel::auth::KeyKind::Plugin(_)),
        "the token is still its plugin's: {:?}",
        resolved.kind
    );

    let (code, out) = relabel(human_id, "plugin:ghreview").await;
    assert_eq!(code, StatusCode::CONFLICT, "a person's token was relabelled as a plugin's: {out}");
    assert_eq!(label_of(&db.pool, human_id).await.as_deref(), Some("laptop"));

    let (code, out) = relabel(human_id, "desktop").await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(label_of(&db.pool, human_id).await.as_deref(), Some("desktop"));
    cleanup(&db.pool, &[admin, me]).await;
}

/// Admin keys narrower than their owner's ceiling: a minted key and a sign-in.
async fn narrowed_admins(pool: &sqlx::PgPool, admin: Uuid) -> [Key; 2] {
    let minted = key(pool, admin, &[Scope::Read, Scope::Spawn, Scope::Admin]).await;
    let narrowed = signed_in(
        pool,
        admin,
        "device",
        &[Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Admin],
    )
    .await;
    [minted, narrowed]
}

#[tokio::test]
async fn a_narrowed_sign_in_cannot_reshape_its_own_ceiling() {
    let name = "a_narrowed_sign_in_cannot_reshape_its_own_ceiling";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let device = signed_in(&db.pool, admin, "device", &[Scope::Admin, Scope::Read]).await;
    sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '30 days' WHERE id = $1")
        .bind(device.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let uri = format!("/users/{admin}/acls");
    let set = |scopes: Value| Some(json!({ "scopes": scopes }));

    let (code, out) = call(
        db.state.clone(),
        device.token.clone(),
        Method::PATCH,
        uri.clone(),
        set(json!(["admin", "read"])),
    )
    .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a narrowed sign-in shrank its ceiling to fit: {out}");
    assert_eq!(ceiling_of(&db.pool, admin).await.len(), Scope::all().len());

    let signed_in = primary(&db.pool, admin).await;
    let narrower = json!(["read", "spawn", "dispatch", "enroll", "admin"]);
    let (code, out) =
        call(db.state.clone(), signed_in.token.clone(), Method::PATCH, uri, set(narrower)).await;
    assert_eq!(
        code,
        StatusCode::NO_CONTENT,
        "a provisioning sign-in reshapes its own ceiling: {out}"
    );
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn an_admin_key_cannot_rewiden_itself() {
    let name = "an_admin_key_cannot_rewiden_itself";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let all = json!(["read", "spawn", "dispatch", "enroll", "admin"]);

    let uri = format!("/users/{admin}/keys/{}/acls", narrow.id);
    let body = Some(json!({ "scopes": all }));
    let (code, out) = call(db.state.clone(), narrow.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(
        grant_of(&db.pool, narrow.id).await,
        ["admin", "read"],
        "an admin key widened itself"
    );

    let signed_in = primary(&db.pool, admin).await;
    let uri = format!("/users/{admin}/keys/{}/acls", signed_in.id);
    let body = Some(json!({ "scopes": all }));
    let (code, out) =
        call(db.state.clone(), signed_in.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&db.pool, signed_in.id).await.len(), Scope::all().len());
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn a_locked_caller_is_the_key_it_presented() {
    let name = "a_locked_caller_is_the_key_it_presented";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let shown = key(&db.pool, me, &[Scope::Read]).await;
    let other = key(&db.pool, me, &USER).await;
    let ctx = cctui_server_kernel::auth::AuthContext {
        user_id: me,
        key_id: shown.id,
        machine_id: None,
        scopes: USER.into_iter().collect(),
        expires_at: None,
    };
    let mut tx = db.pool.begin().await.unwrap();
    let locked = cctui_server_kernel::key_authority::lock_caller(
        &mut tx,
        &ctx,
        &sha256_hex(&other.token),
        me,
    )
    .await
    .unwrap();
    assert!(locked.is_none(), "another key's hash stood in for the caller's");
    tx.rollback().await.unwrap();
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_revoked_admin_cannot_complete_a_destructive_request() {
    let name = "a_revoked_admin_cannot_complete_a_destructive_request";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let target = seed_user(&db.pool, &USER).await;

    for (held, method, uri) in [
        (target, Method::DELETE, format!("/admin/users/{target}")),
        (owner, Method::DELETE, format!("/admin/machines/{}", host.id)),
    ] {
        let admin_key = key(&db.pool, admin, &Scope::all()).await;
        let (mut lock, holder) = hold_users(&db.pool, &[held], &[]).await;
        let request = spawn_call(&db, &admin_key.token, method, uri.clone(), None);
        wait_behind(&db.url, holder).await;
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
            .bind(admin_key.id)
            .execute(&mut *lock)
            .await
            .unwrap();
        lock.commit().await.unwrap();
        let (code, out) = request.await.unwrap();
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{uri}: a revoked admin key still acted: {out}");
    }
    let revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM users WHERE id = $1")
            .bind(target)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!revoked, "the user is untouched");
    assert!(authenticates(&db.pool, &host.token).await, "the machine is untouched");
    cleanup(&db.pool, &[admin, owner, target]).await;
}

#[tokio::test]
async fn the_env_admin_cannot_be_retired_through_the_api() {
    let name = "the_env_admin_cannot_be_retired_through_the_api";
    let Some(db) = db(name).await else { return };
    let root = seed_user(&db.pool, &Scope::all()).await;
    let env = signed_in(&db.pool, root, "admin", &Scope::all()).await;
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;

    for (method, uri, body) in [
        (Method::DELETE, format!("/users/{root}/keys/{}", env.id), None),
        (Method::PATCH, format!("/admin/users/{root}"), Some(json!({ "disabled": true }))),
        (Method::DELETE, format!("/admin/users/{root}"), None),
        (Method::DELETE, format!("/admin/users/{root}/purge"), None),
    ] {
        let (code, out) =
            call(db.state.clone(), admin_key.token.clone(), method, uri.clone(), body).await;
        assert_eq!(
            code,
            StatusCode::FORBIDDEN,
            "{uri}: the env admin was retired through the API: {out}"
        );
        assert!(authenticates(&db.pool, &env.token).await, "{uri}: break-glass still works");
    }
    cleanup(&db.pool, &[root, admin]).await;
}
