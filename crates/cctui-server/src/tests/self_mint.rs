use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::context::KernelContext;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

const CEILING: [Scope; 3] = [Scope::Read, Scope::Spawn, Scope::Dispatch];

async fn seed_user(pool: &sqlx::PgPool) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("self-mint-{uid}"))
        .bind(format!("hsm-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, &CEILING).await.unwrap();
    uid
}

async fn sign_in(pool: &sqlx::PgPool, uid: Uuid) -> String {
    let token = user_token(&mint_secret());
    let key = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("sign-in"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    register_key(pool, key, cctui_server_kernel::key_authority::Grant::fixture(CEILING, None))
        .await
        .unwrap();
    token
}

async fn call(
    state: &AppState,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state.clone());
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

fn sorted(v: &Value) -> Vec<String> {
    let mut out: Vec<String> =
        v.as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_owned()).collect();
    out.sort();
    out
}

#[tokio::test]
async fn plain_user_mints_own_token_within_ceiling() {
    let name = "plain_user_mints_own_token_within_ceiling";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let me = seed_user(&pool).await;
    let other = seed_user(&pool).await;
    let token = sign_in(&pool, me).await;
    let ceiling = ["dispatch", "read", "spawn"];

    let (code, acls) = call(&state, &token, Method::GET, &format!("/users/{me}/acls"), None).await;
    assert_eq!(code, StatusCode::OK, "{acls}");
    assert_eq!(sorted(&acls["scopes"]), ceiling);

    let wanted = json!({ "label": "cli", "scopes": ["read", "spawn", "dispatch", "admin"] });
    let (code, minted) =
        call(&state, &token, Method::POST, &format!("/users/{me}/keys"), Some(wanted)).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    assert_eq!(sorted(&minted["scopes"]), ceiling, "admin is above the ceiling");

    let fresh = minted["key"].as_str().unwrap().to_owned();
    let (code, who) = call(&state, &fresh, Method::GET, "/me", None).await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["role"], "user");
    assert_eq!(sorted(&who["scopes"]), ceiling);

    let (code, listed) =
        call(&state, &token, Method::GET, &format!("/users/{me}/keys"), None).await;
    assert_eq!(code, StatusCode::OK, "{listed}");
    assert_eq!(listed.as_array().unwrap().len(), 2);

    let refused = [
        (Method::GET, format!("/users/{other}/acls"), None),
        (Method::GET, format!("/users/{other}/keys"), None),
        (Method::POST, format!("/users/{other}/keys"), Some(json!({ "scopes": ["read"] }))),
        (Method::PATCH, format!("/users/{me}/acls"), Some(json!({ "scopes": ["admin"] }))),
    ];
    for (method, uri, body) in refused {
        let (code, _) = call(&state, &token, method.clone(), &uri, body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{method} {uri}");
    }

    for uid in [me, other] {
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }
}
