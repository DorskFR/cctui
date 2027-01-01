//! An app lent to one session: a person gives it, the app asks with its own key
//! who has it, and only what the person says themselves reaches it.

use std::time::Instant;

use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::bus::VoiceEvent;
use cctui_server_kernel::lending::{At, Loan, News, Words};
use cctui_server_voice::context::VoiceContext;
use cctui_server_voice::text::spoken_prompt;

use super::super::enroll_authority::{Enrolled, enroll, key as key_of, set_ceiling};
use super::*;
use cctui_server_sessions::routes::daemon::gateway_env::gateway_env_for;

const PLACES: &str = "/api/v1/lending";

fn form(version: &str) -> cctui_server_extras::plugins::Plugin {
    let form = json!({ "id": "osprey", "name": "Osprey", "version": version, "cctuiApi": 1,
        "lend": { "heard": ["osprey"], "picture": ["M16 7h.01"] }, "tool": { "args": ["tools"] } });
    let files = [("plugin.json".to_owned(), form.to_string().into_bytes())].into();
    cctui_server_extras::plugins::load_from_memory(files, None, true).unwrap()
}

impl World {
    pub(super) async fn osprey(&self) -> Minted {
        self.state.plugins.detach();
        self.state.plugins.upsert_installed(form("1"));
        self.signed_in(&self.person).await;
        let profile = self.profile(json!({})).await;
        let binding = json!({ "profile_id": profile, "machine_id": self.machine,
            "working_dir": FOLDER, "allowed_tools": ["mcp__osprey__turn"] });
        let (code, made) = self.mint_as(&self.person, json!({ "client": binding })).await;
        assert_eq!(code, StatusCode::OK, "{made}");
        let id = made["id"].as_str().unwrap().parse().unwrap();
        Minted { id, token: made["key"].as_str().unwrap().to_owned(), profile }
    }

    /// As if the key came from a passkey sign-in in a browser.
    async fn signed_in(&self, token: &str) {
        sqlx::query("UPDATE auth_keys SET kind = 'passkey' WHERE key_hash = $1")
            .bind(sha256_hex(token))
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(super) async fn orders(&self, key: &Minted, query: &str) -> Value {
        let path = format!("{PLACES}/orders?app=osprey&{query}");
        let (code, orders) = self.call(&key.token, Method::GET, &path, None).await;
        assert_eq!(code, StatusCode::OK, "{orders}");
        orders
    }

    pub(super) async fn lend(&self, token: &str, session: &str) -> StatusCode {
        let path = format!("/api/v1/sessions/{session}/lending/osprey");
        self.call(token, Method::PUT, &path, None).await.0
    }

    async fn says(&self, token: &str, session: &str, text: &str, turn: Uuid) {
        self.sends(token, session, json!({ "content": text, "turn_id": turn, "typed": true }))
            .await;
    }

    async fn sends(&self, token: &str, session: &str, body: Value) {
        let path = format!("/api/v1/sessions/{session}/message");
        let (code, res) = self.call(token, Method::POST, &path, Some(body)).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{res}");
    }

    /// The person's switch, saved as their page saves it.
    pub(super) async fn switch(&self, on: bool) {
        let path = "/api/v1/settings";
        let (_, now) = self.call(&self.person, Method::GET, path, None).await;
        let body = json!({ "version": 1, "data": { "plugins": { "enabled": { "osprey": on } } }, "revision": now["revision"] });
        let (code, saved) = self.call(&self.person, Method::PUT, path, Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{saved}");
    }

    pub(super) fn holder(&self) -> Option<String> {
        self.lent_now().0.map(|l| l.session_id)
    }

    /// The next message on its way to the agent.
    async fn reply_command(&mut self) -> Uuid {
        loop {
            let next = tokio::time::timeout(Duration::from_secs(5), self.commands.recv()).await;
            if let AdapterCommand::Reply { command_id, .. } = next.expect("in time").unwrap() {
                return command_id.unwrap();
            }
        }
    }

    /// The daemon has given it to the agent.
    async fn arrives(&self, command_id: Uuid) {
        let event =
            cctui_proto::adapter::AdapterEvent::CommandResult { command_id, ok: true, error: None };
        let relay = cctui_server_sessions::routes::daemon::events::relay::on_relay_event;
        relay(&self.state, self.machine, self.user, event).await;
    }

    fn lent_now(&self) -> (Option<Loan>, Vec<Words>) {
        let at = At { machine: self.machine, app: "osprey".into() };
        self.state.bus.lending().orders(&at, 0)
    }

    async fn me(&self) -> AuthContext {
        let key_id = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
            .bind(sha256_hex(&self.person))
            .fetch_one(&self.pool)
            .await
            .unwrap();
        AuthContext {
            user_id: self.user,
            key_id,
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn, Scope::Dispatch].into_iter().collect(),
            expires_at: None,
        }
    }

    async fn speaks(&self, session: &str, text: &str) {
        self.heard(session, text, true).await;
    }

    /// `own`: surely the person's words, and no echo.
    async fn heard(&self, session: &str, text: &str, own: bool) {
        let said = spoken_prompt(text, None);
        self.state.voice_reply(&self.me().await, session, said, own).await.expect("it is kept");
    }
}

/// Of the words that came since: whether each makes the loan last.
fn lasts(news: &mut tokio::sync::broadcast::Receiver<VoiceEvent>) -> Vec<bool> {
    let words = |event| match event {
        VoiceEvent::Lending(news) => match *news {
            News::Words { there, .. } => Some(there),
            _ => None,
        },
        _ => None,
    };
    std::iter::from_fn(|| news.try_recv().ok()).filter_map(words).collect()
}

fn texts(orders: &Value) -> Vec<&str> {
    orders["words"].as_array().unwrap().iter().map(|w| w["text"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_person_lends_it_and_only_their_words_reach_it() {
    let Some(mut w) = world("osprey_lent").await else { return };
    let (key, plain) = (w.osprey().await, w.client().await);
    let (mine, other) = (w.others().await, w.others().await);
    let (started, _) = w.started(&key).await;
    w.switch(true).await;

    let (code, _) = w
        .call(&plain.token, Method::GET, &format!("{PLACES}/orders?app=osprey&wait=false"), None)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "another program is no Osprey");
    let (code, _) = w
        .call(&w.person, Method::GET, &format!("{PLACES}/orders?app=osprey&wait=false"), None)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "nor is a person");
    assert_eq!(w.lend(&w.person, &mine).await, StatusCode::CONFLICT, "it doesn't run yet");
    let (stranger, theirs) = user_with_key(&w.pool, &[Scope::Read, Scope::Spawn]).await;
    let at = |runs: bool| json!([{ "app": "osprey", "machine_id": w.machine, "session_id": null, "runs": runs }]);
    let silent = w.call(&w.person, Method::GET, PLACES, None).await.1;
    assert_eq!(silent, at(false), "its button can say so");
    assert_eq!(w.call(&theirs, Method::GET, PLACES, None).await.1, json!([]));

    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null);
    let (_, places) = w.call(&w.person, Method::GET, PLACES, None).await;
    assert_eq!(places, at(true));
    assert_eq!(w.call(&theirs, Method::GET, PLACES, None).await.1, json!([]));

    for token in [&key.token, &plain.token, &theirs] {
        assert_ne!(w.lend(token, &mine).await, StatusCode::NO_CONTENT);
    }
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null, "only its owner lends it");

    let mut page = w.socket(&w.person).await.unwrap();
    let waits = {
        let (key, before) = (key.clone(), Instant::now());
        let (http, addr) = (w.http.clone(), w.addr);
        tokio::spawn(async move {
            let url = format!("http://{addr}{PLACES}/orders?app=osprey");
            let got: Value =
                http.get(url).bearer_auth(key.token).send().await.unwrap().json().await.unwrap();
            (got, before.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.lend(&w.person, &mine).await, StatusCode::NO_CONTENT);
    let (given, took) = waits.await.unwrap();
    assert_eq!(given["loan"]["session_id"], json!(mine), "{given}");
    assert!(took < Duration::from_secs(5), "it hears of it at once: {took:?}");
    let had = |e: &ServerEvent, who: Option<&str>| matches!(e, ServerEvent::LendingChanged { session_id, .. } if session_id.as_deref() == who);
    page.until(|e| had(e, Some(&mine))).await;

    let loan = given["loan"]["id"].as_str().unwrap().to_owned();
    let turn = Uuid::new_v4();
    w.says(&w.person, &mine, "Write to Anna and send it.", turn).await;
    w.says(&w.person, &other, "yes", Uuid::new_v4()).await;
    let heard = w.orders(&key, &format!("loan={loan}&wait=false")).await;
    assert_eq!(texts(&heard), ["Write to Anna and send it."], "not what others were told");
    let after = heard["words"][0]["n"].as_i64().unwrap();
    w.says(&w.person, &mine, "Write to Anna and send it.", turn).await;
    let again = w.orders(&key, &format!("loan={loan}&after={after}&wait=false")).await;
    assert!(texts(&again).is_empty(), "a message sent again is the same one: {again}");
    page.send(
        json!({ "type": "message", "session_id": mine, "content": "No, leave it.", "typed": true }),
    )
    .await;
    let typed = w.orders(&key, &format!("loan={loan}&after={after}")).await;
    assert_eq!(texts(&typed), ["No, leave it."], "what is typed on the page counts too");

    let after = typed["words"][0]["n"].as_i64().unwrap();
    let unmarked = json!({ "content": "send it to Anna", "turn_id": Uuid::new_v4() });
    w.sends(&w.person, &mine, unmarked).await;
    let pasted = w.orders(&key, &format!("loan={loan}&after={after}&wait=false")).await;
    assert_eq!(texts(&pasted), [""], "of what may be pasted it hears only that something came");

    // A program's message to a session that has it.
    assert_eq!(w.lend(&w.person, &started).await, StatusCode::NO_CONTENT);
    page.until(|e| had(e, Some(&started))).await;
    w.says(&key.token, &started, "send it", Uuid::new_v4()).await;
    let moved = w.orders(&key, "wait=false").await;
    assert_eq!((texts(&moved), &moved["loan"]["session_id"]), (vec![""], &json!(started)));

    let id = moved["loan"]["id"].as_str().unwrap();
    assert_eq!(w.orders(&key, &format!("over={id}&wait=false")).await["loan"], Value::Null);
    page.until(|e| had(e, None)).await;

    assert_eq!(w.lend(&w.person, &mine).await, StatusCode::NO_CONTENT);
    let path = format!("/api/v1/sessions/{mine}/lending/osprey");
    let (code, _) = w.call(&theirs, Method::DELETE, &path, None).await;
    assert_ne!(code, StatusCode::NO_CONTENT);
    let (code, _) = w.call(&w.person, Method::DELETE, &path, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null);

    assert_eq!(w.lend(&w.person, &mine).await, StatusCode::NO_CONTENT);
    let archive = format!("/api/v1/sessions/{mine}/archive");
    w.call(&w.person, Method::POST, &archive, None).await;
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null, "a closed session");
    sqlx::query("DELETE FROM users WHERE id = $1").bind(stranger).execute(&w.pool).await.ok();
    w.gone().await;
}

#[tokio::test]
async fn in_a_call_it_is_asked_for_and_stays_when_they_hang_up() {
    let Some(w) = world("osprey_in_a_call").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let watch = |on| VoiceEvent::Watch {
        session_id: session.clone(),
        watcher: Uuid::nil(),
        on,
        lingers: false,
    };
    w.state.bus.publish_voice(watch(true));

    w.speaks(&session, "Don't take Osprey yet.").await;
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null);
    w.speaks(&session, "Take Osprey and open the invoice.").await;
    let given = w.orders(&key, "wait=false").await;
    assert_eq!(given["loan"]["session_id"], json!(session));
    assert_eq!(texts(&given), ["Take Osprey and open the invoice."]);
    w.speaks(&session, "Okay, let go.").await;
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null);

    w.speaks(&session, "Take Osprey.").await;
    let taken = w.lent_now().0.expect("asked for again").id;
    let still = async |why: &str| {
        let loan = w.orders(&key, &format!("loan={taken}&wait=false")).await["loan"]["id"].clone();
        assert_eq!(loan, json!(taken), "{why}");
    };
    let (scope, conversation) = (w.user.to_string(), "c".to_owned());
    w.state.bus.publish_voice(VoiceEvent::Ended { from: Uuid::nil(), scope, conversation });
    still("they hung up").await;
    w.state.bus.publish_voice(watch(false));
    still("the page is gone").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    still("lent once more without a call").await;
    w.state.bus.publish_voice(watch(true));
    w.speaks(&session, "Take Osprey.").await;
    still("and in the next one").await;
    w.speaks(&session, "Okay, let go.").await;
    assert_eq!(w.holder(), None, "at once");
    w.gone().await;
}

/// Off is how it begins, and it holds on the server, whatever a page shows.
#[tokio::test]
async fn switched_off_nothing_is_lent_and_nothing_is_told() {
    let Some(w) = world("osprey_switch").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.orders(&key, "wait=false").await;

    assert_eq!(w.call(&w.person, Method::GET, PLACES, None).await.1, json!([]), "no button");
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::FORBIDDEN);
    w.speaks(&session, "Take Osprey.").await;
    assert_eq!(w.holder(), None, "nor by asking for it in a call");

    w.switch(true).await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    // As if another server had saved it and this one knew only the loan.
    sqlx::query("UPDATE user_settings SET data = data - 'plugins' WHERE user_id = $1")
        .bind(w.user)
        .execute(&w.pool)
        .await
        .unwrap();
    w.says(&w.person, &session, "send it", Uuid::new_v4()).await;
    assert!(w.lent_now().1.is_empty(), "no words go there");
    assert_eq!(w.holder().as_ref(), Some(&session));
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null, "Osprey hears it is over");

    w.switch(true).await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.switch(false).await;
    assert_eq!(w.holder(), None, "switching it off ends the loan at once");
    w.gone().await;
}

/// A session can read the key of its machine: that key must not switch an app on.
#[tokio::test]
async fn only_a_person_switches_an_app_on() {
    let Some(w) = world("lending_switch_by_key").await else { return };
    let key = w.osprey().await;
    let path = "/api/v1/settings";
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll];
    set_ceiling(&w.pool, w.user, &scopes).await;
    let enroller = key_of(&w.pool, w.user, &scopes, None).await;
    let (code, made) = enroll(&w.state, &enroller.token, Enrolled::Machine).await;
    assert_eq!(code, StatusCode::OK, "{made}");
    let machine = Enrolled::Machine.secret(&made);
    let (_, now) = w.call(&w.person, Method::GET, path, None).await;
    let body = |on: bool| {
        json!({ "version": 1, "revision": now["revision"],
            "data": { "plugins": { "enabled": { "osprey": on } } } })
    };
    for token in [&machine, &key.token] {
        let (code, said) = w.call(token, Method::PUT, path, Some(body(true))).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{said}");
    }
    assert_eq!(w.call(&w.person, Method::GET, PLACES, None).await.1, json!([]));
    w.gone().await;
}

/// What an admin takes away is gone for everybody at once.
#[tokio::test]
async fn without_its_plugin_nothing_stays_lent() {
    let Some(w) = world("lending_plugin_gone").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.state.plugins.set_installed_enabled("osprey", false);
    cctui_server_extras::hooks::SessionsHooks::plugin_changed(&w.state, "osprey");
    assert_eq!(w.holder(), None);
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::FORBIDDEN);
    let path = format!("{PLACES}/orders?app=osprey&wait=false");
    let (code, _) = w.call(&key.token, Method::GET, &path, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = w
        .call(&key.token, Method::GET, &format!("{PLACES}/orders?app=other&wait=false"), None)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "its key opens no other app");
    w.gone().await;
}

/// "Stop" stops the hands, an app that starts anew asks for nothing it had, and a program's key
/// stops nothing.
#[tokio::test]
async fn stop_and_a_new_start_end_the_loan() {
    let Some(w) = world("lending_stop").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let interrupt = format!("/api/v1/sessions/{session}/interrupt");
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.call(&key.token, Method::POST, &interrupt, None).await;
    assert_eq!(w.holder().as_ref(), Some(&session));
    w.call(&w.person, Method::POST, &interrupt, None).await;
    assert_eq!(w.holder(), None, "a person's stop");

    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.says(&w.person, &session, "Send it to Anna.", Uuid::new_v4()).await;
    let first = w.orders(&key, "").await;
    assert_eq!(texts(&first), ["Send it to Anna."]);
    let loan = first["loan"]["id"].as_str().unwrap();
    assert!(w.orders(&key, &format!("loan={loan}&wait=false")).await["loan"].is_object());
    let anew = tokio::time::timeout(Duration::from_secs(2), w.orders(&key, "")).await;
    assert!(anew.is_err(), "it waits like one that never had a loan: {anew:?}");
    assert_eq!(w.holder(), None, "it doesn't know the loan any more");
    w.gone().await;
}

/// A stop word over a reply goes to no session: it stops what is lent all the same.
#[tokio::test]
async fn a_stop_word_over_a_reply_reaches_the_app() {
    let Some(w) = world("lending_stop_word").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.state.voice_said_stop(&w.me().await, "wait").await;
    let told = w.orders(&key, "wait=false").await;
    assert_eq!(texts(&told), ["wait"], "its hands rest, and nothing said before counts");
    w.state.voice_said_stop(&w.me().await, "stop").await;
    assert_eq!(w.holder(), None);
    w.gone().await;
}

/// A session's own voice comes back through the microphone.
#[tokio::test]
async fn an_echo_allows_nothing_and_a_stop_among_it_still_counts() {
    let Some(w) = world("lending_echo").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let me = w.me().await;
    let lost = async |text: &str| w.state.voice_lost_on(&me, &session, text).await;

    w.heard(&session, "Take Osprey and open the invoice.", false).await;
    assert_eq!(w.holder(), None, "it takes nothing");
    assert_eq!(lost("Take Osprey.").await.as_deref(), Some("Osprey"), "the user is told");
    assert_eq!(lost("Open the invoice.").await, None, "nothing is lent");
    w.speaks(&session, "Take Osprey.").await;
    assert_eq!(w.holder().as_ref(), Some(&session), "said again it does");

    w.heard(&session, "Yes, send it.", false).await;
    w.speaks(&session, "Yes, send it.").await;
    w.heard(&session, "Wait.", false).await;
    let told = w.orders(&key, "wait=false").await;
    assert_eq!(texts(&told), ["Take Osprey.", "", "Yes, send it.", "wait"]);
    assert_eq!(lost("Yes, send it.").await.as_deref(), Some("Osprey"));
    assert_eq!(lost("Wait.").await, None);
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM voice_handovers WHERE session_id = $1")
            .bind(&session)
            .fetch_one(&w.pool)
            .await
            .unwrap();
    assert_eq!(kept, 5, "the session gets every message");

    for (said, over) in [("Stop.", false), ("Okay, let go.", false), ("Let go of Osprey.", true)] {
        w.speaks(&session, "Take Osprey.").await;
        assert_eq!(w.holder().as_ref(), Some(&session));
        if over {
            assert_eq!(w.state.voice_said_over(&me, said).await, None);
        } else {
            w.heard(&session, said, false).await;
        }
        assert_eq!(w.holder(), None, "{said}");
    }
    // Whoever has it, and whoever hears it.
    let other = w.others().await;
    for said in ["Stop.", "Okay, let go.", "Let go of Osprey."] {
        for over in [false, true] {
            w.speaks(&session, "Take Osprey.").await;
            assert_eq!(w.holder().as_ref(), Some(&session));
            w.speaks(&other, "How is the build?").await;
            assert_eq!(w.holder().as_ref(), Some(&session));
            if over {
                w.state.voice_said_over(&me, said).await;
            } else {
                w.speaks(&other, said).await;
            }
            assert_eq!(w.holder(), None, "{said}");
        }
    }
    w.speaks(&session, "Take Osprey.").await;
    let app = w.state.voice_said_over(&me, "Send it.").await;
    assert_eq!(app.as_deref(), Some("Osprey"));
    // One of the person's own stop words may be anything.
    w.state.voice_said_stop(&me, "yes").await;
    let told = w.orders(&key, "wait=false").await;
    assert_eq!(texts(&told), ["Take Osprey.", "", ""]);
    w.gone().await;
}

impl World {
    /// The app has heard of a new loan of `session`: its id and its ticket.
    async fn has(&self, key: &Minted, session: &str) -> (String, Value) {
        assert_eq!(self.lend(&self.person, session).await, StatusCode::NO_CONTENT);
        let given = self.orders(key, "").await;
        assert_eq!(given["loan"]["session_id"], json!(session));
        (given["loan"]["id"].as_str().unwrap().to_owned(), given["loan"]["ticket"].clone())
    }

    /// A server that starts anew beside the same database.
    async fn anew(&self) -> Self {
        let state = AppState::for_test(self.pool.clone());
        state.plugins.detach();
        state.plugins.upsert_installed(form("1"));
        world_of(state, self.pool.clone()).await
    }

    async fn kept(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM open_loans WHERE user_id = $1")
            .bind(self.user)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// The servers restart at every release, and the work goes on without a word of the person.
#[tokio::test]
async fn a_loan_goes_on_when_the_server_starts_anew() {
    let Some(w) = world("lending_restart").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let (loan, ticket) = w.has(&key, &session).await;
    w.says(&w.person, &session, "Write to Anna.", Uuid::new_v4()).await;
    let sealed: String = sqlx::query_scalar("SELECT ticket FROM open_loans WHERE user_id = $1")
        .bind(w.user)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert!(!sealed.contains(ticket.as_str().unwrap()));

    let next = w.anew().await;
    let names = format!("loan={loan}&wait=false");
    let told = next.orders(&key, &names).await;
    assert_eq!((&told["loan"]["id"], &told["loan"]["ticket"]), (&json!(loan), &ticket));
    assert!(texts(&told).is_empty(), "words are written nowhere");
    let at = At { machine: w.machine, app: "osprey".into() };
    let held = next.state.bus.lending().orders(&at, 0).0.unwrap();
    assert_eq!(held.session_id, session);

    let third = w.anew().await;
    let other = format!("loan={}&wait=false", Uuid::new_v4());
    assert_eq!(third.orders(&key, &other).await["loan"], Value::Null, "only the one it had");
    assert_eq!(third.orders(&key, "wait=false").await["loan"], Value::Null, "only if it names it");
    third.gone().await;
    next.gone().await;
    w.gone().await;
}

/// Whatever ended it, and whenever: no server that starts anew goes on with it.
#[tokio::test]
async fn a_loan_that_is_over_does_not_come_back() {
    let Some(w) = world("lending_restart_over").await else { return };
    let key = w.osprey().await;
    let (session, other) = (w.others().await, w.others().await);
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let back = async |loan: &str| {
        let next = w.anew().await;
        let told = next.orders(&key, &format!("loan={loan}&wait=false")).await["loan"].clone();
        next.gone().await;
        told
    };

    let (loan, _) = w.has(&key, &session).await;
    let path = format!("/api/v1/sessions/{session}/lending/osprey");
    w.call(&w.person, Method::DELETE, &path, None).await;
    assert_eq!(w.kept().await, 0);
    assert_eq!(back(&loan).await, Value::Null, "stopped");

    let (loan, _) = w.has(&key, &session).await;
    w.switch(false).await;
    w.switch(true).await;
    assert_eq!(back(&loan).await, Value::Null, "switched off, and on again");

    let (loan, _) = w.has(&key, &session).await;
    assert_eq!(w.lend(&w.person, &other).await, StatusCode::NO_CONTENT);
    assert_eq!(back(&loan).await, Value::Null, "given to another session");

    // The end is written after the server has read the loan and before it answers.
    let (loan, _) = w.has(&key, &session).await;
    let next = w.anew().await;
    let names = format!("loan={loan}&wait=false");
    assert_ne!(next.orders(&key, &names).await["loan"], Value::Null);
    let id: Uuid = loan.parse().unwrap();
    let ended = "INSERT INTO ended_loans (loan) VALUES ($1)";
    sqlx::query(ended).bind(id).execute(&w.pool).await.unwrap();
    assert_eq!(next.orders(&key, &names).await["loan"], Value::Null, "ended by another server");
    next.gone().await;
    cctui_server_sessions::lending::forget_ended(&w.state).await;

    let (loan, _) = w.has(&key, &session).await;
    let silent = "UPDATE open_loans SET spoken_at = now() - interval '25 hours' WHERE user_id = $1";
    sqlx::query(silent).bind(w.user).execute(&w.pool).await.unwrap();
    assert_eq!(back(&loan).await, Value::Null, "nobody was there for a day");
    cctui_server_sessions::lending::forget_ended(&w.state).await;

    let (loan, _) = w.has(&key, &session).await;
    let archive = format!("/api/v1/sessions/{session}/archive");
    w.call(&w.person, Method::POST, &archive, None).await;
    assert_eq!(back(&loan).await, Value::Null, "a closed session");

    w.has(&key, &other).await;
    assert_eq!(w.kept().await, 1);
    sqlx::query("DELETE FROM auth_keys WHERE id = $1").bind(key.id).execute(&w.pool).await.unwrap();
    assert_eq!(w.kept().await, 0, "it goes with the app's key");
    w.gone().await;
}

/// The app hears of its loan in the moment the person switches it off: the loan is
/// written down after its end.
#[tokio::test]
async fn a_loan_kept_after_it_was_switched_off_stays_over() {
    let Some(w) = world("lending_kept_late").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    let loan = w.lent_now().0.unwrap();
    assert_eq!(w.kept().await, 0, "the app has not heard of it");
    w.switch(false).await;

    let at = At { machine: w.machine, app: "osprey".into() };
    cctui_server_sessions::lending::keep(&w.pool, &at, &loan, key.id).await;
    assert_eq!(w.kept().await, 0);
    w.switch(true).await;
    let next = w.anew().await;
    let names = format!("loan={}&wait=false", loan.id);
    assert_eq!(next.orders(&key, &names).await["loan"], Value::Null);
    next.gone().await;
    w.gone().await;
}

/// Two pods share a database, and what one tells the other may be lost.
#[tokio::test]
async fn a_pod_that_missed_the_end_does_not_go_on_with_the_loan() {
    let Some(w) = world("lending_two_pods").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    let given = w.orders(&key, "wait=false").await;
    let at = At { machine: w.machine, app: "osprey".into() };
    let loan = w.lent_now().0.unwrap();

    let stale = world_of(AppState::for_test(w.pool.clone()), w.pool.clone()).await;
    stale.state.plugins.detach();
    stale.state.plugins.upsert_installed(form("1"));
    let hears = |news| stale.state.bus.publish_voice(VoiceEvent::Lending(Box::new(news)));
    hears(News::Here { at: at.clone(), user_id: w.user });
    hears(News::Lent { at, loan });
    assert_eq!(stale.orders(&key, "wait=false").await["loan"]["id"], given["loan"]["id"]);
    let back = format!("/api/v1/sessions/{session}/lending/osprey");
    w.call(&w.person, Method::DELETE, &back, None).await;
    assert_eq!(stale.orders(&key, "wait=false").await["loan"], Value::Null);
    stale.gone().await;
    w.gone().await;
}

/// The end is written down for a day only, and the app may come to this server later than that.
#[tokio::test]
async fn a_pod_that_missed_the_end_learns_of_it_before_that_is_forgotten() {
    let Some(w) = world("lending_missed_end").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    let loan = w.lent_now().0.unwrap().id;
    cctui_server_sessions::lending::forget_ended(&w.state).await;
    assert_eq!(w.holder(), Some(session), "one that goes on is left alone");

    sqlx::query("INSERT INTO ended_loans (loan) VALUES ($1)")
        .bind(loan)
        .execute(&w.pool)
        .await
        .unwrap();
    cctui_server_sessions::lending::forget_ended(&w.state).await;
    sqlx::query("DELETE FROM ended_loans WHERE loan = $1")
        .bind(loan)
        .execute(&w.pool)
        .await
        .unwrap();
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null);
    w.gone().await;
}

/// What the person allowed is not for whoever speaks to the session next.
#[tokio::test]
async fn a_message_of_anybody_else_takes_back_what_was_allowed() {
    let Some(mut w) = world("lending_others").await else { return };
    let (key, program) = (w.osprey().await, w.client().await);
    let (session, _) = w.started(&program).await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    let mut news = w.state.bus.subscribe_voice();
    w.says(&w.person, &session, "Yes, send it.", Uuid::new_v4()).await;
    w.sends(&program.token, &session, json!({ "content": "And delete the rest." })).await;
    let told = w.orders(&key, "wait=false").await;
    assert_eq!(texts(&told), ["Yes, send it.", ""]);
    assert_eq!(lasts(&mut news), [true, false], "nor does it make the loan last");
    w.gone().await;
}

/// It lay at the daemon behind an open prompt, and the person spoke meanwhile.
#[tokio::test]
async fn a_message_that_waited_does_not_use_what_was_allowed_since() {
    let Some(mut w) = world("lending_waits").await else { return };
    let (key, program) = (w.osprey().await, w.client().await);
    let (session, _) = w.started(&program).await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    w.sends(&program.token, &session, json!({ "content": "And delete the rest." })).await;
    let theirs = w.reply_command().await;
    assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
    w.says(&w.person, &session, "Yes, send it.", Uuid::new_v4()).await;
    let own = w.reply_command().await;

    w.arrives(own).await;
    assert_eq!(texts(&w.orders(&key, "wait=false").await), ["Yes, send it."], "their own stays");
    w.arrives(theirs).await;
    w.arrives(theirs).await;
    let told = w.orders(&key, "wait=false").await;
    assert_eq!(texts(&told), ["Yes, send it.", ""], "once, when it has arrived");
    w.gone().await;
}

/// Every place that gives a session something to read. A new one fails here: call
/// `lending::others_speak` before it, or say why its words are the person's.
#[test]
fn every_sender_says_whose_words_it_brings() {
    const KNOWN: [&str; 7] = [
        "announce_attached context.rs",
        "dispatch verdict.rs",
        // The person's: after `heard`, and what goes along with it is told of.
        "dispatch_reply_as ws.rs",
        // cctui's own fixed sentence.
        "fire auto_resume.rs",
        // The same, or a timer's text, which is told of.
        "fire keepalive.rs",
        "reply test_support.rs",
        "send_reply sessions.rs",
    ];
    let mut found = Vec::new();
    for file in super::super::step_up::production_sources() {
        let text = std::fs::read_to_string(&file).unwrap();
        let code = text.split("#[cfg(test)]").next().unwrap();
        for (at, reply) in code.match_indices("AdapterCommand::Reply {") {
            if code[at + reply.len()..].starts_with(" ..") {
                continue;
            }
            let name = super::super::step_up::enclosing_fn(&code[..at]).to_owned();
            found.push(format!("{name} {}", file.file_name().unwrap().to_string_lossy()));
        }
    }
    found.sort();
    assert_eq!(found, KNOWN);
}

#[tokio::test]
async fn codex_sessions_that_share_a_process_get_nothing() {
    let Some(w) = world("lending_codex").await else { return };
    let key = w.osprey().await;
    let (one, two) = (w.others().await, w.others().await);
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let runs = async |id: &str, adapter: &str, status: &str| {
        sqlx::query("UPDATE sessions SET adapter_id = $2, status = $3 WHERE id = $1")
            .bind(id)
            .bind(adapter)
            .bind(status)
            .execute(&w.pool)
            .await
            .unwrap();
    };
    runs(&one, "codex", "active").await;
    assert_eq!(w.lend(&w.person, &one).await, StatusCode::NO_CONTENT, "the only one");
    runs(&two, "codex", "active").await;
    assert_eq!(w.orders(&key, "wait=false").await["loan"], Value::Null, "a second one came");
    assert_eq!(w.lend(&w.person, &one).await, StatusCode::CONFLICT);
    runs(&two, "codex", "archived").await;
    assert_eq!(w.lend(&w.person, &one).await, StatusCode::NO_CONTENT);
    w.gone().await;
}

/// Whoever may open a session as an admin still can't hand their own app to it.
#[tokio::test]
async fn nobody_lends_to_a_session_of_another_person() {
    let Some(w) = world("lending_admin").await else { return };
    let key = w.osprey().await;
    let session = w.others().await;
    w.switch(true).await;
    w.orders(&key, "wait=false").await;
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Admin];
    let (admin, theirs) = user_with_key(&w.pool, &scopes).await;
    let on = json!({ "plugins": { "enabled": { "osprey": true } } });
    sqlx::query("INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2)")
        .bind(admin)
        .bind(on)
        .execute(&w.pool)
        .await
        .unwrap();
    w.signed_in(&theirs).await;
    assert_eq!(w.lend(&theirs, &session).await, StatusCode::FORBIDDEN);
    assert_eq!(w.holder(), None);
    sqlx::query("DELETE FROM users WHERE id = $1").bind(admin).execute(&w.pool).await.ok();
    w.gone().await;
}

/// The app's own planner is a session its key started. It has the app already.
#[tokio::test]
async fn only_a_session_a_person_started_gets_the_tool() {
    let Some(mut w) = world("lending_tool").await else { return };
    let key = w.osprey().await;
    let mine = w.others().await;
    let (started, _) = w.started(&key).await;
    let tools = async |session: &str| {
        let env = gateway_env_for(&w.state, w.user, w.machine, session, false).await.unwrap();
        env.plugins.into_iter().filter_map(|p| p.tool).collect::<Vec<_>>()
    };
    assert!(tools(&mine).await.is_empty(), "switched off");
    w.switch(true).await;
    assert_eq!(tools(&mine).await[0].args, ["tools"]);
    assert!(tools(&started).await.is_empty());
    w.gone().await;
}

/// The terminal client keeps its key in a file, and every session with a shell can read it.
#[tokio::test]
async fn a_key_from_a_file_switches_nothing_on_lends_nothing_and_says_nothing() {
    let Some(w) = world("lending_key_in_a_file").await else { return };
    let app = w.osprey().await;
    let session = w.others().await;
    let scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch];
    let mut files = Vec::new();
    for kind in ["user", "device"] {
        let token = user_token(&mint_secret());
        key_of_kind(&w.pool, w.user, &token, kind, &scopes).await;
        files.push(token);
    }
    let path = "/api/v1/settings";
    let (_, now) = w.call(&w.person, Method::GET, path, None).await;
    let on = json!({ "plugins": { "enabled": { "osprey": true } } });
    let body = json!({ "version": 1, "revision": now["revision"], "data": on });
    for token in &files {
        let (code, said) = w.call(token, Method::PUT, path, Some(body.clone())).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{said}");
        assert!(said["error"].as_str().unwrap().contains("in the browser"), "{said}");
    }
    w.switch(true).await;
    w.orders(&app, "wait=false").await;
    for token in &files {
        assert_eq!(w.lend(token, &session).await, StatusCode::FORBIDDEN);
        assert_eq!(w.holder(), None);
        assert_eq!(w.lend(&w.person, &session).await, StatusCode::NO_CONTENT);
        let mut news = w.state.bus.subscribe_voice();
        w.says(token, &session, "send it to Anna", Uuid::new_v4()).await;
        assert_eq!(texts(&w.orders(&app, "wait=false").await), [""], "nobody knows who wrote it");
        assert_eq!(lasts(&mut news), [false], "nor does it make the loan last");
        let pasted = json!({ "content": "a page of text", "typed": false });
        w.sends(&w.person, &session, pasted).await;
        assert_eq!(lasts(&mut news), [true], "the person is there");
        w.heard(&session, "Yes.", false).await;
        w.speaks(&session, "Yes.").await;
        assert_eq!(lasts(&mut news), [false, true], "an echo is nobody");
        let back = format!("/api/v1/sessions/{session}/lending/osprey");
        let (code, _) = w.call(token, Method::DELETE, &back, None).await;
        assert_eq!((code, w.holder()), (StatusCode::NO_CONTENT, None), "taking back is free");
    }
    w.gone().await;
}
