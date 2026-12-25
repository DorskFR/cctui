use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use cctui_server_kernel::test_support::{TestHost, db_url, unreachable_pool};
use jsonwebtoken::{EncodingKey, Header, encode};
use serde_json::{Value, json};

const DOMAIN: &str = "example.cloudflareaccess.com";
const EMAIL: &str = "alice@example.com";

async fn access(users: &str) -> Arc<CloudflareAccess> {
    let access = CloudflareAccess::new(DOMAIN, "other-app, cctui-app", users, true).unwrap();
    *access.cache.lock().await = KeyCache {
        keys: serde_json::from_str(include_str!("test-jwks.json")).unwrap(),
        fetched_at: Some(Instant::now()),
        attempted_at: Some(Instant::now()),
    };
    Arc::new(access)
}

fn claims() -> Value {
    let now = Utc::now().timestamp();
    json!({
        "email": EMAIL.to_ascii_uppercase(),
        "iss": format!("https://{DOMAIN}"),
        "aud": ["another-app", "cctui-app"],
        "exp": now + 300,
        "iat": now - 3600,
        "nbf": now - 60,
    })
}

fn token(claims: &Value, kid: &str) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(kid.to_owned());
    // Public fixture key used only by these tests.
    let encoded = include_str!("test-rsa-der.b64").lines().collect::<String>();
    let key = EncodingKey::from_rsa_der(&STANDARD.decode(encoded).unwrap());
    encode(&header, claims, &key).unwrap()
}

fn assertion_header(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(ASSERTION, token.parse().unwrap());
    headers
}

#[tokio::test]
async fn verifies_application_identity_and_accepts_optional_nbf() {
    let access = access("").await;
    assert_eq!(access.verify(&token(&claims(), "fixture")).await.unwrap().email, EMAIL);

    let mut without_nbf = claims();
    without_nbf.as_object_mut().unwrap().remove("nbf");
    assert!(access.verify(&token(&without_nbf, "fixture")).await.is_ok());

    let mut within_clock_skew = claims();
    within_clock_skew["nbf"] = json!(Utc::now().timestamp() + 10);
    assert!(access.verify(&token(&within_clock_skew, "fixture")).await.is_ok());
}

#[tokio::test]
async fn the_sign_in_is_as_old_as_the_assertion_and_never_in_the_future() {
    let access = access("").await;
    let at = async |iat: Value| {
        let mut claims = claims();
        claims["iat"] = iat;
        access.verify(&token(&claims, "fixture")).await.unwrap().signed_in_at
    };
    let now = Utc::now();
    assert_eq!(at(json!(now.timestamp() - 900)).await.timestamp(), now.timestamp() - 900);
    assert!(at(json!(now.timestamp() + 900)).await <= Utc::now());
    assert_eq!(at(Value::Null).await, DateTime::UNIX_EPOCH);
}

#[tokio::test]
async fn rejects_wrong_audience_issuer_expiry_and_service_tokens() {
    let access = access("").await;
    for (name, value) in [
        ("aud", json!(["wrong-app"])),
        ("iss", json!("https://wrong.cloudflareaccess.com")),
        ("exp", json!(Utc::now().timestamp() - 60)),
        ("nbf", json!(Utc::now().timestamp() + 60)),
        ("email", Value::Null),
        ("email", json!("   ")),
    ] {
        let mut bad = claims();
        bad[name] = value;
        assert!(access.verify(&token(&bad, "fixture")).await.is_err(), "{name}");
    }
}

#[tokio::test]
async fn rejects_bad_signatures_algorithms_and_unknown_keys() {
    let access = access("").await;
    let valid = token(&claims(), "fixture");
    let (body, signature) = valid.rsplit_once('.').unwrap();
    let mut bad_signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
    bad_signature[0] ^= 0x80;
    let tampered = format!("{body}.{}", URL_SAFE_NO_PAD.encode(bad_signature));
    assert!(access.verify(&tampered).await.is_err());

    let payload = URL_SAFE_NO_PAD.encode(claims().to_string());
    let none = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"fixture"}"#);
    assert!(access.verify(&format!("{none}.{payload}.")).await.is_err());

    let mut hs = Header::new(Algorithm::HS256);
    hs.kid = Some("fixture".to_owned());
    let hs_token = encode(&hs, &claims(), &EncodingKey::from_secret(b"test").unwrap()).unwrap();
    assert!(access.verify(&hs_token).await.is_err());

    let last_fetch = access.cache.lock().await.attempted_at;
    assert!(access.verify(&token(&claims(), "unknown")).await.is_err());
    assert_eq!(access.cache.lock().await.attempted_at, last_fetch);
}

#[tokio::test]
async fn disabled_is_inert_and_unmapped_is_forbidden_without_a_db_lookup() {
    let state = State(TestHost::new(unreachable_pool()));
    let assertion = token(&claims(), "fixture");
    let disabled = login(state.clone(), None, assertion_header(&assertion)).await;
    assert_eq!(disabled.err().unwrap().into_response().status(), StatusCode::NOT_FOUND);
    assert_eq!(config(None).await.status(), StatusCode::NOT_FOUND);

    let access = Some(Extension(access("").await));
    let unmapped = login(state.clone(), access.clone(), assertion_header(&assertion)).await;
    assert_eq!(unmapped.err().unwrap().into_response().status(), StatusCode::FORBIDDEN);

    let mut headers = HeaderMap::new();
    headers.insert("cf-access-authenticated-user-email", EMAIL.parse().unwrap());
    let email_only = login(state.clone(), access.clone(), headers).await;
    assert_eq!(email_only.err().unwrap().into_response().status(), StatusCode::UNAUTHORIZED);

    let mut headers = assertion_header(&assertion);
    headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
    let cross_site = login(state, access, headers).await;
    assert_eq!(cross_site.err().unwrap().into_response().status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn mapped_cookie_creates_a_short_lived_session_and_logout_revokes_it() {
    let Some(url) = db_url("cf_access_browser_session") else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users (id, name, key_hash) VALUES (gen_random_uuid(), 'Access fixture', gen_random_uuid()::text) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let state = State(TestHost::new(pool.clone()));
    let access = Some(Extension(access(&format!("{EMAIL}={user}")).await));
    let claims = claims();
    let assertion = token(&claims, "fixture");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        format!("other=ignored; CF_Authorization={assertion}").parse().unwrap(),
    );
    let response = login(state.clone(), access, headers).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cookie = response.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
    let session_token = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    let hash = auth::sha256_hex(session_token);

    let row: (Uuid, String, DateTime<Utc>, DateTime<Utc>, Option<Uuid>) = sqlx::query_as(
        "SELECT user_id, kind, expires_at, signed_in_at, passkey_id FROM auth_keys WHERE key_hash = $1",
    )
    .bind(&hash)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, user);
    assert_eq!(row.1, cctui_server_kernel::key_authority::CF_ACCESS_SESSION_KIND);
    assert!(row.2.timestamp() <= claims["exp"].as_i64().unwrap() + 15);
    assert_eq!(row.3.timestamp(), claims["iat"].as_i64().unwrap(), "the exchange is no sign-in");
    assert!(row.4.is_none());

    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.split(';').next().unwrap().parse().unwrap());
    let response = super::super::auth::logout(state, headers).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["x-cctui-cf-access-logout"], "1");
    assert!(response.headers()[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=0"));
    let revoked: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT revoked_at FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(revoked.is_some());
    sqlx::query("DELETE FROM auth_keys WHERE user_id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(user).execute(&pool).await.unwrap();
}
