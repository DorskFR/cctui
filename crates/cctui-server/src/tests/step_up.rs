use std::collections::BTreeSet;
use std::path::Path;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use cctui_server_kernel::auth::{
    AUTH_COOKIE, NewKey, Scope, mint_secret, register_key, sha256_hex, user_token,
};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::key_authority::{CF_ACCESS_SESSION_KIND, Grant, PASSKEY_SESSION_KIND};
use cctui_server_kernel::step_up;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use super::enroll_authority::{seed_user, state};
use crate::state::AppState;

/// Every POST that hands out a credential outliving a browser session.
const MINTING: [&str; 9] = [
    "/accounts/{id}/service-tokens",
    "/admin/machines/{id}/rotate",
    "/admin/users",
    "/admin/users/{id}/rotate",
    "/auth/device/{user_code}/decision",
    "/dispatcher/enroll",
    "/enroll",
    "/users/{id}/keys",
    "/users/{id}/tokens",
];

#[test]
fn every_minting_route_asks_for_a_recent_sign_in() {
    let routes = crate::build_api_routes().into_parts().2;
    let marked: Vec<_> = routes.iter().filter(|r| r.step_up).collect();
    assert!(marked.iter().all(|r| r.method == Method::POST));
    let marked: BTreeSet<&str> = marked.iter().map(|r| r.path).collect();
    assert_eq!(marked, BTreeSet::from(MINTING));
}

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() && name != "tests" {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

fn enclosing_fn(before: &str) -> &str {
    let name = &before[before.rfind("fn ").unwrap() + 3..];
    &name[..name.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(name.len())]
}

/// The functions that write a credential, and why each is covered. A new one
/// fails here: register the POST that reaches it with `Routes::add_minting` and
/// list it in [`MINTING`], or say why no browser session can use it.
#[test]
fn every_function_that_writes_a_credential_is_accounted_for() {
    const KNOWN: [&str; 13] = [
        "create_user",
        "insert_dispatcher",
        "enroll_machine",
        "mint_device_token",
        "mint_service_token",
        "mint_user_key",
        "mint_user_token",
        "rotate_machine",
        "rotate_primary_key",
        // Signs a person in: the sign-in itself is the proof.
        "mint_browser_session",
        // A worker's key, which ends with its session.
        "mint_ephemeral_dispatch_key",
        // Handed to the plugin's backend, never to the caller.
        "mint",
        // The tokens of the server's own environment, at startup.
        "seed_admin",
    ];
    let mut files = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap().to_string_lossy().starts_with("cctui-server") {
            sources(&path.join("src"), &mut files);
        }
    }
    let mut found = BTreeSet::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
        for call in ["register_key(", "mint_service("] {
            for (at, _) in code.match_indices(call) {
                if !code[..at].ends_with("fn ") {
                    found.insert(enclosing_fn(&code[..at]).to_owned());
                }
            }
        }
    }
    assert_eq!(found, KNOWN.into_iter().map(str::to_owned).collect());
}

struct Session {
    token: String,
    id: Uuid,
}

async fn session(pool: &sqlx::PgPool, uid: Uuid, kind: &str, minutes_ago: i32) -> Session {
    let token = user_token(&mint_secret());
    let key = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("step-up"),
        kind,
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let id = register_key(pool, key, Grant::fixture(Scope::all(), None)).await.unwrap();
    sqlx::query(
        "UPDATE auth_keys SET signed_in_at = now() - make_interval(mins => $2) WHERE id = $1",
    )
    .bind(id)
    .bind(minutes_ago)
    .execute(pool)
    .await
    .unwrap();
    Session { token, id }
}

async fn add_passkey(pool: &sqlx::PgPool, uid: Uuid) {
    sqlx::query(
        "INSERT INTO webauthn_credentials (user_id, credential_id, passkey, label) \
         VALUES ($1, gen_random_uuid()::text::bytea, '{}', 'test')",
    )
    .bind(uid)
    .execute(pool)
    .await
    .unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Sent {
    Cookie,
    Bearer,
}

/// Whether `path` answered by asking for the passkey. No body is sent and the
/// ids name nobody, so a request that is let through changes nothing.
async fn asked(state: &AppState, token: &str, sent: Sent, method: Method, path: &str) -> bool {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state.clone());
    let uri = path.replace("{id}", &Uuid::new_v4().to_string()).replace("{user_code}", "NOPE-NOPE");
    let request = Request::builder().method(method).uri(uri);
    let request = match sent {
        Sent::Cookie => request.header(header::COOKIE, format!("{AUTH_COOKIE}={token}")),
        Sent::Bearer => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
    };
    let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status();
    assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}: the key must authenticate");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let asked = body["code"] == step_up::CODE;
    assert!(!asked || status == StatusCode::FORBIDDEN);
    asked
}

async fn drop_user(pool: &sqlx::PgPool, uid: Uuid) {
    sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
}

#[tokio::test]
async fn an_old_browser_session_is_asked_on_every_minting_route_however_it_is_sent() {
    let Some((pool, state)) = state("step_up_every_route").await else { return };
    state.auth_config().ask_for_passkeys();
    let uid = seed_user(&pool, &Scope::all()).await;
    add_passkey(&pool, uid).await;
    for kind in [PASSKEY_SESSION_KIND, CF_ACCESS_SESSION_KIND] {
        let old = session(&pool, uid, kind, 11).await;
        let fresh = session(&pool, uid, kind, 9).await;
        for path in MINTING {
            for sent in [Sent::Cookie, Sent::Bearer] {
                let post = Method::POST;
                assert!(
                    asked(&state, &old.token, sent, post.clone(), path).await,
                    "{path} {sent:?}"
                );
                assert!(!asked(&state, &fresh.token, sent, post, path).await, "{path} {sent:?}");
            }
        }
        for path in ["/admin/users", "/users/{id}/keys", "/accounts/{id}/service-tokens"] {
            assert!(
                !asked(&state, &old.token, Sent::Cookie, Method::GET, path).await,
                "GET {path}"
            );
        }
        step_up::confirm(&pool, old.id).await.unwrap();
        assert!(!asked(&state, &old.token, Sent::Cookie, Method::POST, "/enroll").await);
    }
    drop_user(&pool, uid).await;
}

#[tokio::test]
async fn nobody_without_a_way_to_confirm_is_asked() {
    let Some((pool, state)) = state("step_up_nobody_locked_out").await else { return };
    let uid = seed_user(&pool, &Scope::all()).await;
    let mut old = Vec::new();
    for kind in [PASSKEY_SESSION_KIND, CF_ACCESS_SESSION_KIND, "user", "device"] {
        old.push(session(&pool, uid, kind, 60 * 24 * 20).await);
    }
    let any_asked = async || {
        for key in &old {
            for path in MINTING {
                if asked(&state, &key.token, Sent::Cookie, Method::POST, path).await {
                    return true;
                }
            }
        }
        false
    };
    state.auth_config().ask_for_passkeys();
    assert!(!any_asked().await, "a user without a passkey");

    add_passkey(&pool, uid).await;
    assert!(any_asked().await);
    for lasting in &old[2..] {
        for path in MINTING {
            let post = Method::POST;
            assert!(!asked(&state, &lasting.token, Sent::Bearer, post, path).await, "{path}");
        }
        step_up::confirm(&pool, lasting.id).await.unwrap();
        let signed_in: bool = sqlx::query_scalar(
            "SELECT signed_in_at > now() - interval '1 day' FROM auth_keys WHERE id = $1",
        )
        .bind(lasting.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!signed_in, "a lasting key is no sign-in");
    }

    let unconfigured = AppState::for_test(pool.clone());
    for path in MINTING {
        let token = &old[0].token;
        let asked = asked(&unconfigured, token, Sent::Cookie, Method::POST, path).await;
        assert!(!asked, "a server without an external URL: {path}");
    }
    drop_user(&pool, uid).await;
}
