use std::collections::BTreeSet;
use std::path::Path;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cctui_server_accounts::routes::auth::{LoginRequest, login};
use cctui_server_kernel::auth::{
    AUTH_COOKIE, NewKey, Scope, mint_secret, register_key, sha256_hex, user_token,
};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::key_authority::{CF_ACCESS_SESSION_KIND, Grant, PASSKEY_SESSION_KIND};
use cctui_server_kernel::step_up;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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

/// Every DELETE that takes a passkey away: without one its user is not asked.
const REMOVING: [&str; 2] = ["/admin/users/{id}/passkeys/{passkey}", "/passkeys/{id}"];

/// Every PATCH that can give an account or a key more rights.
const WIDENING: [&str; 3] =
    ["/admin/users/{id}", "/users/{id}/acls", "/users/{id}/keys/{kid}/acls"];

fn guarded() -> impl Iterator<Item = (Method, &'static str)> {
    let minting = MINTING.into_iter().map(|path| (Method::POST, path));
    let widening = WIDENING.into_iter().map(|path| (Method::PATCH, path));
    minting.chain(widening).chain(REMOVING.into_iter().map(|path| (Method::DELETE, path)))
}

#[test]
fn exactly_the_guarded_routes_ask_for_a_recent_sign_in() {
    let routes = crate::build_api_routes().into_parts().2;
    let name = |method: &Method, path: &str| format!("{method} {path}");
    let marked: BTreeSet<_> =
        routes.iter().filter(|r| r.step_up).map(|r| name(&r.method, r.path)).collect();
    assert_eq!(marked, guarded().map(|(method, path)| name(&method, path)).collect());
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

/// Of all server crates.
pub(super) fn production_sources() -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap().to_string_lossy().starts_with("cctui-server") {
            sources(&path.join("src"), &mut files);
        }
    }
    files
}

pub(super) fn enclosing_fn(before: &str) -> &str {
    let name = &before[before.rfind("fn ").unwrap() + 3..];
    &name[..name.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(name.len())]
}

/// The functions that write a credential, and why each is covered. A new one
/// fails here: register the POST that reaches it with `Routes::add_step_up` and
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
    let files = production_sources();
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

async fn send(
    state: &AppState,
    token: &str,
    sent: Sent,
    method: Method,
    path: &str,
    body: Body,
) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state.clone());
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    let request = match sent {
        Sent::Cookie => request.header(header::COOKIE, format!("{AUTH_COOKIE}={token}")),
        Sent::Bearer => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
    };
    let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    assert_ne!(status, StatusCode::UNAUTHORIZED, "{path}: the key must authenticate");
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Whether `path` answered by asking for the passkey. No body is sent and the
/// ids name nobody, so a request that is let through changes nothing.
async fn asked(state: &AppState, token: &str, sent: Sent, method: Method, path: &str) -> bool {
    let path = path
        .replace("{id}", &Uuid::new_v4().to_string())
        .replace("{passkey}", &Uuid::new_v4().to_string())
        .replace("{kid}", &Uuid::new_v4().to_string())
        .replace("{user_code}", "NOPE-NOPE");
    let (status, body) = send(state, token, sent, method, &path, Body::empty()).await;
    let asked = body["code"] == step_up::CODE;
    assert!(!asked || status == StatusCode::FORBIDDEN);
    asked
}

pub(super) const ORIGIN: &str = "https://cctui.example.com";

pub(super) fn with_passkeys(mut state: AppState, pool: &sqlx::PgPool) -> AppState {
    let passkeys =
        cctui_server_accounts::relying_party::build(ORIGIN, None, &[], pool.clone(), b"test");
    state.passkeys = Some(std::sync::Arc::new(passkeys.expect("relying party")));
    state.auth_config().ask_for_passkeys();
    state
}

/// A passkey that signs, so the routes verify a real answer.
pub(super) struct Authenticator {
    key: EcdsaKeyPair,
    id: String,
    user: Uuid,
}

impl Authenticator {
    /// One that no server knows yet: a few lines of any program.
    pub(super) fn made_up(user: Uuid) -> Self {
        let (alg, rng) = (&ECDSA_P256_SHA256_ASN1_SIGNING, SystemRandom::new());
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap();
        Self { key, id: URL_SAFE_NO_PAD.encode(Uuid::new_v4().as_bytes()), user }
    }

    /// What it answers when a page asks it to register.
    pub(super) fn registers(&self, options: &Value) -> Value {
        const PRESENT_VERIFIED_BACKED_UP_NEW: u8 = 0b101_1101;
        let client = json!({
            "type": "webauthn.create",
            "challenge": options["publicKey"]["challenge"],
            "origin": ORIGIN,
            "crossOrigin": false,
        });
        let raw = URL_SAFE_NO_PAD.decode(&self.id).unwrap();
        let (x, y) = self.key.public_key().as_ref()[1..].split_at(32);
        let site = options["publicKey"]["rp"]["id"].as_str().unwrap();
        let mut data = Sha256::digest(site).to_vec();
        data.push(PRESENT_VERIFIED_BACKED_UP_NEW);
        data.extend([0; 4 + 16]);
        data.extend(u16::try_from(raw.len()).unwrap().to_be_bytes());
        data.extend(&raw);
        // CBOR {1: 2, 3: -7, -1: 1, -2: x, -3: y}: an ES256 key.
        data.extend([0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20]);
        data.extend(x);
        data.extend([0x22, 0x58, 0x20]);
        data.extend(y);
        // CBOR {"fmt": "none", "attStmt": {}, "authData": data}
        let mut object = b"\xa3\x63fmt\x64none\x67attStmt\xa0\x68authData\x58".to_vec();
        object.push(u8::try_from(data.len()).unwrap());
        object.extend(data);
        json!({
            "id": self.id,
            "rawId": self.id,
            "type": "public-key",
            "response": {
                "attestationObject": URL_SAFE_NO_PAD.encode(object),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client.to_string()),
                "transports": ["internal"],
            },
            "clientExtensionResults": { "credProps": { "rk": true } },
        })
    }

    pub(super) fn raw_id(&self) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(&self.id).unwrap()
    }

    pub(super) async fn enrolled(pool: &sqlx::PgPool, user: Uuid) -> Self {
        let Self { key, id, .. } = Self::made_up(user);
        let raw = URL_SAFE_NO_PAD.decode(&id).unwrap();
        let (x, y) = key.public_key().as_ref()[1..].split_at(32);
        let (x, y) = (URL_SAFE_NO_PAD.encode(x), URL_SAFE_NO_PAD.encode(y));
        let unasked = "NotRequested";
        let stored = json!({ "cred": {
            "cred_id": id,
            "cred": { "type_": "ES256", "key": { "EC_EC2": { "curve": "SECP256R1", "x": x, "y": y } } },
            "counter": 0,
            "transports": ["internal"],
            "user_verified": true,
            "backup_eligible": true,
            "backup_state": true,
            "registration_policy": "required",
            "extensions": {
                "cred_protect": unasked, "hmac_create_secret": unasked,
                "appid": unasked, "cred_props": unasked,
            },
            "attestation": { "data": "None", "metadata": "None" },
            "attestation_format": "none",
        }});
        sqlx::query(
            "INSERT INTO webauthn_credentials (user_id, credential_id, passkey, label) \
             VALUES ($1, $2, $3, 'test')",
        )
        .bind(user)
        .bind(raw.as_slice())
        .bind(stored)
        .execute(pool)
        .await
        .unwrap();
        Self { key, id, user }
    }

    pub(super) fn answer(&self, options: &Value) -> Value {
        const PRESENT_VERIFIED_BACKED_UP: u8 = 0b1_1101;
        let client = json!({
            "type": "webauthn.get",
            "challenge": options["publicKey"]["challenge"],
            "origin": ORIGIN,
            "crossOrigin": false,
        })
        .to_string();
        let mut signed = Sha256::digest(options["publicKey"]["rpId"].as_str().unwrap()).to_vec();
        signed.push(PRESENT_VERIFIED_BACKED_UP);
        signed.extend([0; 4]);
        let authenticator_data = URL_SAFE_NO_PAD.encode(&signed);
        signed.extend(Sha256::digest(&client));
        let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        json!({
            "id": self.id,
            "rawId": self.id,
            "type": "public-key",
            "response": {
                "authenticatorData": authenticator_data,
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client),
                "signature": URL_SAFE_NO_PAD.encode(signature),
                "userHandle": URL_SAFE_NO_PAD.encode(self.user.as_bytes()),
            },
        })
    }
}

async fn passkey_test(
    state: &AppState,
    token: &str,
    sent: Sent,
    answering: &Authenticator,
) -> (StatusCode, Value) {
    let start = "/passkeys/test/start";
    let (code, started) = send(state, token, sent, Method::POST, start, Body::empty()).await;
    assert_eq!(code, StatusCode::OK, "{started}");
    let answer = json!({
        "ceremony": started["ceremony"],
        "credential": answering.answer(&started["options"]),
    });
    let finish = "/passkeys/test/finish";
    send(state, token, sent, Method::POST, finish, Body::from(answer.to_string())).await
}

async fn drop_user(pool: &sqlx::PgPool, uid: Uuid) {
    sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
}

#[tokio::test]
async fn an_old_browser_session_is_asked_on_every_guarded_route_however_it_is_sent() {
    let Some((pool, state)) = state("step_up_every_route").await else { return };
    state.auth_config().ask_for_passkeys();
    let uid = seed_user(&pool, &Scope::all()).await;
    add_passkey(&pool, uid).await;
    for kind in [PASSKEY_SESSION_KIND, CF_ACCESS_SESSION_KIND] {
        let old = session(&pool, uid, kind, 11).await;
        let fresh = session(&pool, uid, kind, 9).await;
        for (method, path) in guarded() {
            for sent in [Sent::Cookie, Sent::Bearer] {
                let post = method.clone();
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
        let renamed =
            asked(&state, &old.token, Sent::Cookie, Method::PATCH, "/passkeys/{id}").await;
        assert!(!renamed, "a new name gives nobody anything");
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
            for (method, path) in guarded() {
                if asked(&state, &key.token, Sent::Cookie, method, path).await {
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
        for (method, path) in guarded() {
            assert!(!asked(&state, &lasting.token, Sent::Bearer, method, path).await, "{path}");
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
    for (method, path) in guarded() {
        let token = &old[0].token;
        let asked = asked(&unconfigured, token, Sent::Cookie, method, path).await;
        assert!(!asked, "a server that verifies no passkeys: {path}");
    }
    drop_user(&pool, uid).await;
}

#[tokio::test]
async fn the_persons_own_passkey_makes_an_old_session_recent() {
    let Some((pool, state)) = state("step_up_own_passkey").await else { return };
    let state = with_passkeys(state, &pool);
    let (me, other) = (seed_user(&pool, &Scope::all()).await, seed_user(&pool, &[]).await);
    let mine = Authenticator::enrolled(&pool, me).await;
    let theirs = Authenticator::enrolled(&pool, other).await;
    for kind in [PASSKEY_SESSION_KIND, CF_ACCESS_SESSION_KIND] {
        for sent in [Sent::Cookie, Sent::Bearer] {
            let old = session(&pool, me, kind, 11).await;
            let post = Method::POST;

            let (code, body) = passkey_test(&state, &old.token, sent, &theirs).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "somebody else's passkey: {body}");
            assert!(asked(&state, &old.token, sent, post.clone(), "/enroll").await, "{kind}");

            let (code, body) = passkey_test(&state, &old.token, sent, &mine).await;
            assert_eq!(code, StatusCode::OK, "{kind} {sent:?}: {body}");
            assert!(!asked(&state, &old.token, sent, post, "/enroll").await, "{kind} {sent:?}");
        }
    }
    drop_user(&pool, me).await;
    drop_user(&pool, other).await;
}

#[tokio::test]
async fn a_passkey_is_not_removed_by_an_old_browser_session() {
    let Some((pool, state)) = state("step_up_removal").await else { return };
    let state = with_passkeys(state, &pool);
    let me = seed_user(&pool, &Scope::all()).await;
    let mine = Authenticator::enrolled(&pool, me).await;
    let stored = async || -> Vec<Uuid> {
        sqlx::query_scalar(
            "SELECT id FROM webauthn_credentials WHERE user_id = $1 ORDER BY created_at",
        )
        .bind(me)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let remove = async |token: &str, path: &str| {
        let (code, body) =
            send(&state, token, Sent::Bearer, Method::DELETE, path, Body::empty()).await;
        (code, body["code"] == step_up::CODE)
    };
    let kept = stored().await[0];
    for own in [true, false] {
        add_passkey(&pool, me).await;
        let spare = stored().await[1];
        let path = |id: Uuid| {
            if own { format!("/passkeys/{id}") } else { format!("/admin/users/{me}/passkeys/{id}") }
        };
        let old = session(&pool, me, CF_ACCESS_SESSION_KIND, 11).await;
        for id in [spare, kept] {
            assert_eq!(remove(&old.token, &path(id)).await, (StatusCode::FORBIDDEN, true));
        }
        assert_eq!(stored().await, [kept, spare]);

        let (code, body) = passkey_test(&state, &old.token, Sent::Bearer, &mine).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(remove(&old.token, &path(spare)).await, (StatusCode::NO_CONTENT, false));
        assert_eq!(stored().await, [kept]);
    }

    let fresh = session(&pool, me, CF_ACCESS_SESSION_KIND, 0).await;
    let last = remove(&fresh.token, &format!("/passkeys/{kept}")).await;
    assert_eq!(last, (StatusCode::NO_CONTENT, false), "a lost passkey can go after a new sign-in");
    drop_user(&pool, me).await;
}

#[tokio::test]
async fn a_session_entered_at_the_sign_in_page_stays_as_old_as_it_is() {
    let Some((pool, state)) = state("step_up_reentered").await else { return };
    state.auth_config().ask_for_passkeys();
    let uid = seed_user(&pool, &Scope::all()).await;
    add_passkey(&pool, uid).await;
    let enter = async |token: &str| {
        let body = Json(LoginRequest { token: token.to_owned() });
        login(State(state.clone()), HeaderMap::new(), body).await.status()
    };
    for kind in [PASSKEY_SESSION_KIND, CF_ACCESS_SESSION_KIND] {
        let old = session(&pool, uid, kind, 11).await;
        assert_eq!(enter(&old.token).await, StatusCode::NO_CONTENT);
        for sent in [Sent::Cookie, Sent::Bearer] {
            let still = asked(&state, &old.token, sent, Method::POST, "/enroll").await;
            assert!(still, "{kind} {sent:?}");
        }
    }

    let lasting = session(&pool, uid, "user", 11).await;
    assert_eq!(enter(&lasting.token).await, StatusCode::NO_CONTENT);
    let recent: bool = sqlx::query_scalar(
        "SELECT signed_in_at > now() - interval '1 minute' FROM auth_keys WHERE id = $1",
    )
    .bind(lasting.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(recent, "a person's own key does sign them in");
    drop_user(&pool, uid).await;
}
