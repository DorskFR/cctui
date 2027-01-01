//! Whoever holds a person's key from a file is not that person in their browser,
//! whatever they do with it.

use axum::http::header;
use cctui_server_extras::plugin_archive::test_support::{plugin_tgz, tgz};
use cctui_server_kernel::test_support::with_isolated_database;

use super::super::step_up::{Authenticator, ORIGIN, with_passkeys};
use super::*;

/// A program with a key, which goes the way of a browser by itself.
struct Program<'a> {
    w: &'a World,
    cookie: String,
}

impl Program<'_> {
    async fn posts(&self, path: &str, body: &Value) -> (StatusCode, Value, Option<String>) {
        let answer = self
            .w
            .http
            .post(format!("http://{}/api/v1{path}", self.w.addr))
            .header(header::COOKIE, format!("cctui_auth={}", self.cookie))
            .header(header::ORIGIN, ORIGIN)
            .json(body)
            .send()
            .await
            .unwrap();
        let cookie = answer.headers().get(header::SET_COOKIE).map(|c| {
            let c = c.to_str().unwrap();
            c.split_once('=').unwrap().1.split(';').next().unwrap().to_owned()
        });
        let code = answer.status();
        (code, answer.json().await.unwrap_or_default(), cookie)
    }

    /// Signs in with the key, registers `passkey` and signs in with that.
    async fn makes_itself_a_browser(&self, passkey: &Authenticator) -> String {
        let (code, ..) = self.posts("/auth/login", &json!({ "token": self.cookie })).await;
        assert_eq!(code, StatusCode::NO_CONTENT);
        self.registers(passkey).await
    }

    async fn registers(&self, passkey: &Authenticator) -> String {
        let (code, asked, _) = self.posts("/passkeys/register/start", &json!({})).await;
        assert_eq!(code, StatusCode::OK, "{asked}");
        let made = json!({ "ceremony": asked["ceremony"], "label": "mine",
            "credential": passkey.registers(&asked["options"]) });
        let (code, made, _) = self.posts("/passkeys/register/finish", &made).await;
        assert_eq!(code, StatusCode::OK, "signing in stays open to them: {made}");
        self.signs_in(passkey).await
    }

    async fn signs_in(&self, passkey: &Authenticator) -> String {
        let (code, asked, _) = self.posts("/auth/passkey/login/start", &json!({})).await;
        assert_eq!(code, StatusCode::OK, "{asked}");
        let answer = json!({ "ceremony": asked["ceremony"],
            "credential": passkey.answer(&asked["options"]) });
        let (code, said, cookie) = self.posts("/auth/passkey/login/finish", &answer).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{said}");
        cookie.expect("a session")
    }
}

#[tokio::test]
async fn a_key_from_a_file_does_not_lend_with_a_passkey_it_made_itself() {
    let Some(url) = cctui_server_kernel::test_support::db_url("lending_sign_in") else { return };
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(8).connect(&url).await.unwrap();
    let mut state = with_passkeys(AppState::for_test(pool.clone()), &pool);
    state.config.allowed_origins = vec![ORIGIN.to_owned()];
    let w = world_of(state, pool).await;
    let app = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&app, "wait=false").await;

    let file = user_token(&mint_secret());
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch];
    key_of_kind(&w.pool, w.user, &file, "user", &scopes).await;
    assert_eq!(w.lend(&file, &session).await, StatusCode::FORBIDDEN);
    let passkey = Authenticator::made_up(w.user);
    let browser = Program { w: &w, cookie: file }.makes_itself_a_browser(&passkey).await;
    let path = format!("/api/v1/sessions/{session}/lending/osprey");
    let (code, said) = w.call(&browser, Method::PUT, &path, None).await;
    assert_eq!((code, w.holder()), (StatusCode::FORBIDDEN, None));
    assert!(said["error"].as_str().unwrap().contains("was added today"), "{said}");

    // The person's own of last month, and a sign-in from before keys named theirs.
    let mine = Authenticator::enrolled(&w.pool, w.user).await;
    let age = async |passkey: &Authenticator, days: i32| {
        sqlx::query(
            "UPDATE webauthn_credentials SET created_at = now() - make_interval(days => $2), \
                    counts_from = now() - make_interval(days => $2 - 7) \
              WHERE credential_id = $1",
        )
        .bind(passkey.raw_id())
        .bind(days)
        .execute(&w.pool)
        .await
        .unwrap();
    };
    age(&mine, 30).await;
    let signed_in = Program { w: &w, cookie: String::new() }.signs_in(&mine).await;
    assert_eq!(w.lend(&signed_in, &session).await, StatusCode::NO_CONTENT);
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::FORBIDDEN, "one passkey is new");
    let told = async || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM notifications WHERE user_id = $1 AND title LIKE 'A passkey was added%'",
        )
        .bind(w.user)
        .fetch_one(&w.pool)
        .await
        .unwrap()
    };
    for _ in 0..40 {
        if told().await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(told().await, 1, "the person hears of it");
    let body: String = sqlx::query_scalar(
        "SELECT body FROM notifications WHERE user_id = $1 AND title LIKE 'A passkey%'",
    )
    .bind(w.user)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert!(body.contains("\u{201c}mine\u{201d} signs in from now on and can lend"), "{body}");
    // Added by the person themselves, it counts at once and is no news.
    let second = Authenticator::made_up(w.user);
    let program = Program { w: &w, cookie: signed_in };
    let browser_two = program.registers(&second).await;
    assert_eq!(w.lend(&browser_two, &session).await, StatusCode::NO_CONTENT);
    assert_eq!(told().await, 1);
    for (days, code) in [(6, StatusCode::FORBIDDEN), (7, StatusCode::NO_CONTENT)] {
        age(&passkey, days).await;
        assert_eq!(w.lend(&browser, &session).await, code, "after {days} days");
        assert_eq!(w.lend(&w.person, &session).await, code);
    }
    w.gone().await;
}

/// Where an app can be lent, code in the person's page is as good as the person.
#[tokio::test]
async fn a_key_from_a_file_brings_no_page_code_to_where_an_app_can_be_lent() {
    // Of its own: a plugin in the table shows up in every other test's server.
    with_isolated_database("lending_page_code", |pool| async move {
        crate::db::migrate(&pool, false).await.unwrap();
        page_code(world_on(pool).await).await;
    })
    .await;
}

async fn page_code(w: World) {
    let all = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Admin];
    let mut conn = w.pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, w.user, &all).await.unwrap();
    drop(conn);
    let (file, browser) = (user_token(&mint_secret()), user_token(&mint_secret()));
    key_of_kind(&w.pool, w.user, &file, "user", &all).await;
    key_of_kind(&w.pool, w.user, &browser, "passkey", &all).await;
    let (ok, no) = (StatusCode::OK, StatusCode::FORBIDDEN);

    assert_eq!(w.installs(&file, &demo("1.0.0")).await, ok, "nothing can be lent here yet");
    assert_eq!(w.turns(&file, "demo", true).await, ok);
    assert_eq!(w.switches(&file, "demo", true).await, ok);
    assert_eq!(w.installs(&file, &osprey()).await, ok);

    assert_eq!(w.installs(&file, &demo("1.0.1")).await, no, "an update brings new code");
    assert_eq!(w.installs(&file, &plugin("other", r#","styles":["a.css"]"#)).await, no);
    assert_eq!(w.installs(&file, &plugin("quiet", "")).await, ok, "one without code is free");
    assert_eq!(w.switches(&file, "demo", true).await, ok, "it was on before");
    for (on, code) in [(false, ok), (true, no)] {
        assert_eq!(w.switches(&file, "demo", on).await, code, "for oneself: {on}");
    }
    for (on, code) in [(false, ok), (true, no)] {
        assert_eq!(w.turns(&file, "demo", on).await, code, "for everybody: {on}");
    }
    let gone = w.call(&file, Method::DELETE, "/api/v1/admin/plugins/osprey", None).await.0;
    assert_eq!(gone, no, "or the rule goes with it");
    let plain = plugin("osprey", "");
    assert_eq!(w.installs(&file, &plain).await, no, "as it would with one that lends nothing");
    assert_eq!(w.installs(&file, &osprey()).await, ok, "the same again is free");
    assert_eq!(w.turns(&file, "osprey", false).await, ok);
    assert_eq!(w.installs(&file, &demo("1.0.1")).await, no, "it can be switched on again");

    assert_eq!(w.installs(&browser, &demo("1.0.1")).await, ok);
    assert_eq!(w.turns(&browser, "demo", true).await, ok);
    let proxied = r#","instanceSettings":[{"key":"upstream","label":"URL","type":"url"}],
        "backend":{"upstreamSetting":"upstream"}"#;
    assert_eq!(w.installs(&browser, &plugin("proxied", proxied)).await, ok);
    for (token, code) in [(&file, no), (&browser, ok)] {
        let to = json!({ "values": { "upstream": "https://example.com" } });
        let path = "/api/v1/admin/plugins/proxied/settings";
        let (got, said) = w.call(token, Method::PUT, path, Some(to)).await;
        assert_eq!(got, code, "where its answers come from: {said}");
    }
    assert_eq!(w.switches(&browser, "demo", true).await, ok);
    let gone = w.call(&browser, Method::DELETE, "/api/v1/admin/plugins/osprey", None).await.0;
    assert_eq!(gone, StatusCode::NO_CONTENT);
    assert_eq!(w.installs(&file, &demo("1.0.2")).await, ok, "as before");
    w.gone().await;
}

fn plugin(id: &str, more: &str) -> Vec<u8> {
    let form = format!(r#"{{"id":"{id}","name":"{id}","version":"1.0.0","cctuiApi":1{more}}}"#);
    tgz(&[("plugin.json", form.as_bytes()), ("a.css", b"a{}")])
}

fn demo(version: &str) -> Vec<u8> {
    plugin_tgz("demo", None, version)
}

fn osprey() -> Vec<u8> {
    let form = json!({ "id": "osprey", "name": "Osprey", "version": "1.0.0", "cctuiApi": 1,
        "lend": { "heard": ["osprey"], "picture": ["M16 7h.01"] }, "tool": { "args": ["tools"] } });
    tgz(&[("plugin.json", form.to_string().as_bytes())])
}

impl World {
    async fn installs(&self, token: &str, archive: &[u8]) -> StatusCode {
        let file = reqwest::multipart::Part::bytes(archive.to_vec()).file_name("p.tgz");
        let answer = self
            .http
            .post(format!("http://{}/api/v1/admin/plugins", self.addr))
            .bearer_auth(token)
            .multipart(reqwest::multipart::Form::new().part("file", file))
            .send()
            .await
            .unwrap();
        answer.status()
    }

    /// For everybody.
    async fn turns(&self, token: &str, id: &str, on: bool) -> StatusCode {
        let path = format!("/api/v1/admin/plugins/{id}");
        self.call(token, Method::PATCH, &path, Some(json!({ "enabled": on }))).await.0
    }

    /// For oneself.
    async fn switches(&self, token: &str, id: &str, on: bool) -> StatusCode {
        let path = "/api/v1/settings";
        let (_, now) = self.call(token, Method::GET, path, None).await;
        let data = json!({ "plugins": { "enabled": { id: on } } });
        let body = json!({ "version": 1, "data": data, "revision": now["revision"] });
        self.call(token, Method::PUT, path, Some(body)).await.0
    }
}
