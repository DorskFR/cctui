//! User token, ACL and API key routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Human, HumanWrite, Scope as ScopeAz};
use cctui_server_kernel::routing::{delete, erase, get, patch, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add_step_up(
        &[Method::POST],
        "/users/{id}/tokens",
        post(cctui_server_sessions::routes::daemon::mint_user_token::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: admin may mint for anyone; a user only for itself.
        Authenticated,
    )
    .add(
        &[GET],
        "/users/{id}/acls",
        get(cctui_server_accounts::identity::admin::get_user_acls::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin.
        Authenticated,
    )
    .add_step_up(
        &[Method::PATCH],
        "/users/{id}/acls",
        patch(cctui_server_accounts::identity::admin::set_user_acls::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add_step_up(
        &[GET, Method::POST],
        "/users/{id}/keys",
        get(cctui_server_accounts::identity::admin::list_user_keys::<crate::state::AppState>).post(
            erase(cctui_server_accounts::identity::admin::mint_user_key::<crate::state::AppState>),
        ),
        Authn::Bearer,
        // In-handler: self or admin; a mint needs a human credential and is
        // capped at the ceiling ∩ the caller's scopes.
        Authenticated,
    )
    .add(
        &[Method::DELETE],
        "/users/{id}/keys/{kid}",
        delete(cctui_server_accounts::identity::admin::revoke_user_key::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin, with a human credential.
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/users/{id}/keys/revoke",
        post(cctui_server_accounts::identity::admin::revoke_user_keys::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin, with a human credential; each key as DELETE.
        Authenticated,
    )
    .add(
        &[GET],
        "/users/{id}/keys/{kid}/purge",
        get(cctui_server_accounts::identity::client_key::purge_survey::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin.
        Human,
    )
    .add(
        &[Method::PUT],
        "/users/{id}/keys/{kid}/purge",
        put(cctui_server_accounts::identity::client_key::set_purge::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin.
        HumanWrite,
    )
    .add(
        &[Method::POST],
        "/users/{id}/keys/{kid}/purge/confirm",
        post(cctui_server_accounts::identity::client_key::confirm_purge::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: self or admin.
        HumanWrite,
    )
    .add_step_up(
        &[Method::PATCH],
        "/users/{id}/keys/{kid}/acls",
        patch(cctui_server_accounts::identity::admin::set_key_acls::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use cctui_server_kernel::auth::{
        NewKey, Scope, machine_token, mint_secret, register_key, sha256_hex, user_token,
    };
    use cctui_server_kernel::context::KernelContext;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use uuid::Uuid;

    use crate::state::AppState;

    async fn seed_user(pool: &sqlx::PgPool, ceiling: &[Scope], primary_hash: &str) -> Uuid {
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("key-revoke-{uid}"))
            .bind(primary_hash)
            .execute(pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, ceiling).await.unwrap();
        uid
    }

    async fn key(
        pool: &sqlx::PgPool,
        uid: Uuid,
        token: &str,
        kind: &str,
        machine_id: Option<Uuid>,
        scopes: &[Scope],
    ) -> Uuid {
        let key = NewKey {
            user_id: uid,
            key_hash: &sha256_hex(token),
            key_preview: None,
            label: Some(kind),
            kind,
            machine_id,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        };
        register_key(
            pool,
            key,
            cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None),
        )
        .await
        .unwrap()
    }

    async fn machine(pool: &sqlx::PgPool, uid: Uuid, token: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
             VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
        )
        .bind(id)
        .bind(uid)
        .bind(format!("host-{id}"))
        .bind(sha256_hex(token))
        .execute(pool)
        .await
        .unwrap();
        id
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

    async fn status(state: &AppState, token: &str, method: Method, uri: &str) -> StatusCode {
        call(state, token, method, uri, None).await.0
    }

    async fn state(name: &str) -> Option<(sqlx::PgPool, AppState)> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        Some((pool.clone(), AppState::for_test(pool)))
    }

    const USER: [Scope; 3] = [Scope::Read, Scope::Spawn, Scope::Dispatch];

    async fn cleanup(pool: &sqlx::PgPool, users: &[Uuid]) {
        for uid in users {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
        }
    }

    #[tokio::test]
    async fn owner_can_revoke_own_key() {
        let Some((pool, state)) = state("owner_can_revoke_own_key").await else { return };
        let primary = user_token(&mint_secret());
        let me = seed_user(&pool, &USER, &sha256_hex(&primary)).await;
        key(&pool, me, &primary, "user", None, &USER).await;

        let (code, minted) = call(
            &state,
            &primary,
            Method::POST,
            &format!("/users/{me}/keys"),
            Some(json!({ "label": "lost", "scopes": ["read"] })),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{minted}");
        let lost = minted["key"].as_str().unwrap().to_owned();
        let kid = minted["id"].as_str().unwrap().to_owned();
        assert_eq!(status(&state, &lost, Method::GET, "/me").await, StatusCode::OK);

        let uri = format!("/users/{me}/keys/{kid}");
        assert_eq!(status(&state, &primary, Method::DELETE, &uri).await, StatusCode::NO_CONTENT);
        assert_eq!(
            status(&state, &lost, Method::GET, "/me").await,
            StatusCode::UNAUTHORIZED,
            "the cached principal is purged with the revoke"
        );
        assert_eq!(status(&state, &primary, Method::DELETE, &uri).await, StatusCode::NOT_FOUND);
        cleanup(&pool, &[me]).await;
    }

    #[tokio::test]
    async fn non_owner_non_admin_cannot_revoke() {
        let Some((pool, state)) = state("non_owner_non_admin_cannot_revoke").await else {
            return;
        };
        let owner_token = user_token(&mint_secret());
        let owner = seed_user(&pool, &USER, &sha256_hex(&owner_token)).await;
        let kid = key(&pool, owner, &owner_token, "user", None, &USER).await;
        let other_token = user_token(&mint_secret());
        let other = seed_user(&pool, &USER, &sha256_hex(&other_token)).await;
        key(&pool, other, &other_token, "user", None, &USER).await;

        let uri = format!("/users/{owner}/keys/{kid}");
        assert_eq!(status(&state, &other_token, Method::DELETE, &uri).await, StatusCode::FORBIDDEN);
        assert_eq!(status(&state, &owner_token, Method::GET, "/me").await, StatusCode::OK);
        cleanup(&pool, &[owner, other]).await;
    }

    #[tokio::test]
    async fn machine_key_cannot_revoke_its_owners_keys() {
        let Some((pool, state)) = state("machine_key_cannot_revoke_its_owners_keys").await else {
            return;
        };
        let primary = user_token(&mint_secret());
        let me = seed_user(&pool, &USER, &sha256_hex(&primary)).await;
        let kid = key(&pool, me, &primary, "user", None, &USER).await;
        let daemon = machine_token(&mint_secret());
        let mid = machine(&pool, me, &daemon).await;
        key(&pool, me, &daemon, "machine", Some(mid), &USER).await;

        let uri = format!("/users/{me}/keys/{kid}");
        assert_eq!(status(&state, &daemon, Method::DELETE, &uri).await, StatusCode::FORBIDDEN);
        assert_eq!(status(&state, &primary, Method::GET, "/me").await, StatusCode::OK);
        cleanup(&pool, &[me]).await;
    }

    async fn mint(state: &AppState, token: &str, uid: Uuid, label: &str) -> (String, String) {
        let body = json!({ "label": label, "scopes": ["read"] });
        let (code, minted) =
            call(state, token, Method::POST, &format!("/users/{uid}/keys"), Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{minted}");
        (minted["key"].as_str().unwrap().to_owned(), minted["id"].as_str().unwrap().to_owned())
    }

    /// A narrow key revokes what it may and reports the rest: the wider
    /// primary is refused, an unknown id is not found, and its own key,
    /// listed first, is revoked last so it can still act on the others.
    #[tokio::test]
    async fn bulk_revoke_reports_each_key_and_applies_the_allowed_ones() {
        let Some((pool, state)) =
            state("bulk_revoke_reports_each_key_and_applies_the_allowed_ones").await
        else {
            return;
        };
        let primary = user_token(&mint_secret());
        let me = seed_user(&pool, &USER, &sha256_hex(&primary)).await;
        let primary_id = key(&pool, me, &primary, "user", None, &USER).await;
        let (narrow, narrow_id) = mint(&state, &primary, me, "narrow").await;
        let (spare, spare_id) = mint(&state, &primary, me, "spare").await;
        let unknown = Uuid::new_v4().to_string();

        let ids = json!({ "ids": [narrow_id, primary_id, spare_id, unknown] });
        let (code, body) =
            call(&state, &narrow, Method::POST, &format!("/users/{me}/keys/revoke"), Some(ids))
                .await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let outcomes = body["outcomes"].as_array().unwrap();
        let got: Vec<(&str, bool)> = outcomes
            .iter()
            .map(|o| (o["id"].as_str().unwrap(), o["revoked"].as_bool().unwrap()))
            .collect();
        let primary_id = primary_id.to_string();
        assert_eq!(
            got,
            vec![
                (primary_id.as_str(), false),
                (spare_id.as_str(), true),
                (unknown.as_str(), false),
                (narrow_id.as_str(), true),
            ],
            "{body}"
        );
        assert!(outcomes[0]["error"].as_str().unwrap().contains("every scope"), "{body}");
        assert_eq!(outcomes[1]["error"], Value::Null);
        assert_eq!(outcomes[2]["error"], "key not found");

        assert_eq!(status(&state, &primary, Method::GET, "/me").await, StatusCode::OK);
        for gone in [&spare, &narrow] {
            assert_eq!(status(&state, gone, Method::GET, "/me").await, StatusCode::UNAUTHORIZED);
        }
        cleanup(&pool, &[me]).await;
    }

    /// The call-level gates of the single revoke: another user and a
    /// machine key are refused outright and nothing is revoked.
    #[tokio::test]
    async fn bulk_revoke_keeps_the_single_revoke_authorization() {
        let Some((pool, state)) = state("bulk_revoke_keeps_the_single_revoke_authorization").await
        else {
            return;
        };
        let owner_token = user_token(&mint_secret());
        let owner = seed_user(&pool, &USER, &sha256_hex(&owner_token)).await;
        let kid = key(&pool, owner, &owner_token, "user", None, &USER).await;
        let other_token = user_token(&mint_secret());
        let other = seed_user(&pool, &USER, &sha256_hex(&other_token)).await;
        key(&pool, other, &other_token, "user", None, &USER).await;
        let daemon = machine_token(&mint_secret());
        let mid = machine(&pool, owner, &daemon).await;
        key(&pool, owner, &daemon, "machine", Some(mid), &USER).await;

        let uri = format!("/users/{owner}/keys/revoke");
        for token in [&other_token, &daemon] {
            let (code, body) =
                call(&state, token, Method::POST, &uri, Some(json!({ "ids": [kid] }))).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{body}");
        }
        assert_eq!(status(&state, &owner_token, Method::GET, "/me").await, StatusCode::OK);

        let many: Vec<String> = (0..=cctui_server_accounts::identity::admin::MAX_BULK_REVOKE)
            .map(|_| Uuid::new_v4().to_string())
            .collect();
        let (code, _) =
            call(&state, &owner_token, Method::POST, &uri, Some(json!({ "ids": many }))).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "an oversized batch is refused whole");
        cleanup(&pool, &[owner, other]).await;
    }

    /// The `create_user` shape: the primary secret lives in `users.key_hash`
    /// and in `auth_keys`. Once revoked it cannot authenticate, so it cannot
    /// mint its own replacement.
    #[tokio::test]
    async fn revoked_key_cannot_mint_a_new_key() {
        let Some((pool, state)) = state("revoked_key_cannot_mint_a_new_key").await else { return };
        let primary = user_token(&mint_secret());
        let me = seed_user(&pool, &USER, &sha256_hex(&primary)).await;
        let kid = key(&pool, me, &primary, "user", None, &USER).await;
        let sign_in = user_token(&mint_secret());
        key(&pool, me, &sign_in, "user", None, &USER).await;
        assert_eq!(status(&state, &primary, Method::GET, "/me").await, StatusCode::OK);

        let uri = format!("/users/{me}/keys/{kid}");
        assert_eq!(status(&state, &sign_in, Method::DELETE, &uri).await, StatusCode::NO_CONTENT);

        let mint = json!({ "label": "again", "scopes": ["read"] });
        let (code, _) =
            call(&state, &primary, Method::POST, &format!("/users/{me}/keys"), Some(mint)).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "a revoked key cannot mint");
        let fresh = AppState::for_test(pool.clone());
        assert_eq!(
            status(&fresh, &primary, Method::GET, "/me").await,
            StatusCode::UNAUTHORIZED,
            "the database, not just the cache, refuses it"
        );
        cleanup(&pool, &[me]).await;
    }

    /// A daemon key enrolled by an admin, before or after its grant was
    /// narrowed, and a legacy machine row with no `auth_keys` mirror: none of
    /// them reaches an admin route.
    #[tokio::test]
    async fn machine_key_cannot_call_admin_routes() {
        let Some((pool, state)) = state("machine_key_cannot_call_admin_routes").await else {
            return;
        };
        let all = Scope::all();
        let admin_token = user_token(&mint_secret());
        let admin = seed_user(&pool, &all, &sha256_hex(&admin_token)).await;
        key(&pool, admin, &admin_token, "user", None, &all).await;
        let victim = seed_user(&pool, &USER, &format!("not-a-sha-{}", Uuid::new_v4())).await;

        let enrolled = machine_token(&mint_secret());
        let mid = machine(&pool, admin, &enrolled).await;
        key(&pool, admin, &enrolled, "machine", Some(mid), &all).await;
        let legacy = machine_token(&mint_secret());
        machine(&pool, admin, &legacy).await;

        assert_eq!(status(&state, &admin_token, Method::GET, "/admin/users").await, StatusCode::OK);
        let tightened = [
            (Method::GET, "/admin/users".to_owned(), None),
            (Method::POST, "/admin/users".to_owned(), Some(json!({ "name": "planted" }))),
            (Method::POST, format!("/admin/users/{victim}/rotate"), None),
            (Method::PATCH, format!("/users/{victim}/acls"), Some(json!({ "scopes": ["admin"] }))),
            (Method::DELETE, format!("/admin/users/{victim}"), None),
            (Method::POST, format!("/admin/machines/{mid}/rotate"), None),
        ];
        for token in [&enrolled, &legacy] {
            let (code, who) = call(&state, token, Method::GET, "/me", None).await;
            assert_eq!(code, StatusCode::OK, "{who}");
            assert_eq!(who["role"], "machine", "{who}");
            assert!(!who["scopes"].as_array().unwrap().contains(&json!("admin")), "{who}");
            for (method, uri, body) in &tightened {
                let (code, out) = call(&state, token, method.clone(), uri, body.clone()).await;
                assert_eq!(code, StatusCode::FORBIDDEN, "{method} {uri}: {out}");
            }
        }
        cleanup(&pool, &[admin, victim]).await;
    }
}
