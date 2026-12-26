mod dispatch;
mod dispatch_archive;
mod dispatch_policy;
mod execution_failures;
mod machine_liveness;
mod machine_resources;
mod worker_jobs;

/// A live key for `uid` holding `read` and `dispatch`, and the context and
/// header the dispatch route receives with it.
async fn dispatching_key(
    pool: &sqlx::PgPool,
    uid: uuid::Uuid,
) -> (cctui_server_kernel::auth::AuthContext, axum::http::HeaderMap) {
    use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex};
    const SCOPES: [Scope; 2] = [Scope::Read, Scope::Dispatch];
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, &SCOPES).await.unwrap();
    drop(conn);
    let token = cctui_server_kernel::auth::user_token(&mint_secret());
    let key = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("dispatch-test"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(SCOPES, None);
    let key_id = register_key(pool, key, grant).await.unwrap();
    let ctx = cctui_server_kernel::auth::AuthContext {
        user_id: uid,
        key_id,
        machine_id: None,
        scopes: SCOPES.into_iter().collect(),
        expires_at: None,
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    (ctx, headers)
}
