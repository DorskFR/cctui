//! What a program hears of an answer while the model still writes it: the real
//! gateway in front of an upstream whose answer the test writes piece by piece.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::body::{Body, Bytes};
use cctui_server_kernel::bus::VoiceEvent;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use super::*;

mod text_stream;

const PROMPT: &str = "sing the kestrel song";

/// The server has one list for the whole process, so for the tests beside this one too.
static ALLOWED: Mutex<Vec<String>> = Mutex::new(Vec::new());

type Pieces = UnboundedReceiver<Bytes>;

fn allow(addr: Option<SocketAddr>) {
    // Held until it is set, or an older list could replace a newer one.
    let mut all = ALLOWED.lock().unwrap();
    all.extend(addr.map(|addr| addr.to_string()));
    cctui_server_kernel::outbound::set_upstream_allowlist(&all);
    drop(all);
}

struct Upstream {
    addr: SocketAddr,
    answers: Arc<Mutex<VecDeque<Pieces>>>,
}

/// The answer to one request, written while the test looks on.
struct Answer {
    pieces: UnboundedSender<Bytes>,
    /// All that was written.
    body: Vec<u8>,
    harness: JoinHandle<(Vec<u8>, Duration)>,
}

impl Answer {
    fn event(&mut self, event: &Value) {
        let kind = event["type"].as_str().unwrap();
        self.raw(format!("event: {kind}\ndata: {event}\n\n").into_bytes());
    }

    fn raw(&mut self, bytes: Vec<u8>) {
        self.body.extend_from_slice(&bytes);
        self.pieces.send(bytes.into()).expect("the gateway reads the answer");
    }

    fn delta(&mut self, index: u64, delta: &Value) {
        self.event(&json!({ "type": "content_block_delta", "index": index, "delta": delta }));
    }

    fn text(&mut self, text: &str) {
        self.delta(1, &json!({ "type": "text_delta", "text": text }));
    }

    fn stop(&mut self) {
        self.event(&json!({ "type": "content_block_stop", "index": 1 }));
    }

    /// What the harness got, and how long it took.
    async fn ends(mut self) -> Duration {
        self.event(&json!({ "type": "message_stop" }));
        let Self { pieces, body, harness } = self;
        drop(pieces);
        let (got, took) = tokio::time::timeout(Duration::from_secs(20), harness)
            .await
            .expect("the answer ends")
            .unwrap();
        assert!(got == body, "the harness gets the bytes of the upstream, {} of them", body.len());
        took
    }
}

impl Upstream {
    async fn start() -> Self {
        let answers = Arc::new(Mutex::new(VecDeque::<Pieces>::new()));
        let queue = answers.clone();
        let app = axum::Router::new().fallback(move || {
            let pieces = queue.lock().unwrap().pop_front().expect("an answer is ready");
            async move {
                let body = futures_util::stream::unfold(pieces, |mut pieces| async move {
                    let piece = pieces.recv().await?;
                    Some((Ok::<_, std::convert::Infallible>(piece), pieces))
                });
                ([("content-type", "text/event-stream")], Body::from_stream(body))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        allow(Some(addr));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { addr, answers }
    }
}

struct Stage {
    w: World,
    upstream: Upstream,
    key: Minted,
    own: String,
}

async fn stage(name: &str) -> Option<Stage> {
    let mut w = world(name).await?;
    let key = w.client().await;
    let (own, _) = w.started(&key).await;
    Some(Stage { upstream: Upstream::start().await, w, key, own })
}

impl Stage {
    /// The model call of `session`'s harness for `messages`.
    async fn asks(&self, session: &str, messages: Value) -> Answer {
        let (provider, account) = (Uuid::new_v4(), Uuid::new_v4());
        let token = format!("cctui_s_{}", Uuid::new_v4());
        let sealed = cctui_crypto::encrypt("k", &cctui_server_kernel::crypto::vault_key());
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $1::text)")
            .bind(account)
            .bind(self.w.user)
            .execute(&self.w.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, \
               encrypted_access_token, base_url) \
             VALUES ($1, $2, $3, 'anthropic-compatible', 'api_key', $4, $5)",
        )
        .bind(provider)
        .bind(self.w.user)
        .bind(account)
        .bind(sealed)
        .bind(format!("http://{}", self.upstream.addr))
        .execute(&self.w.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id, user_id) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(sha256_hex(&token))
        .bind(session)
        .bind(provider)
        .bind(self.w.user)
        .execute(&self.w.pool)
        .await
        .unwrap();
        let (pieces, answer) = unbounded_channel();
        self.upstream.answers.lock().unwrap().push_back(answer);
        let request = self
            .w
            .http
            .post(format!("http://{}/gateway/anthropic/v1/messages", self.w.addr))
            .bearer_auth(token)
            .json(&json!({ "model": "claude-opus-4-1", "max_tokens": 9, "stream": true,
                "tools": [{ "name": "Bash" }], "messages": messages }));
        let from = Instant::now();
        let mut response = request.try_clone().unwrap().send().await.unwrap();
        for _ in 0..5 {
            if response.status() != StatusCode::BAD_GATEWAY {
                break;
            }
            // The tests of the server settings replace the list for this process.
            allow(None);
            response = request.try_clone().unwrap().send().await.unwrap();
        }
        assert_eq!(response.status(), StatusCode::OK);
        let harness = tokio::spawn(async move {
            let mut got = Vec::new();
            while let Some(chunk) = response.chunk().await.unwrap() {
                got.extend_from_slice(&chunk);
            }
            (got, from.elapsed())
        });
        Answer { pieces, body: Vec::new(), harness }
    }

    async fn sings(&self) -> Answer {
        self.asks(&self.own, json!([{ "role": "user", "content": PROMPT }])).await
    }

    fn echo(&self, session: &str, prompt: &str) {
        let data = json!({ "type": "text", "content": format!("▷ User: {prompt}"), "ts": 0 });
        self.publish(session, data);
    }

    fn publish(&self, session: &str, data: Value) {
        self.w.state.bus.publish_server(ServerEvent::Stream {
            session_id: session.to_owned(),
            data: serde_json::from_value(data).unwrap(),
        });
    }

    fn daemon_says(&self, delta: &str) {
        self.w.state.bus.publish_server(ServerEvent::TextDelta {
            session_id: self.own.clone(),
            item_id: "msg_1:0".into(),
            delta: delta.into(),
        });
    }

    async fn teed(&self, session: &str, on: bool) {
        for _ in 0..500 {
            if self.w.state.bus.voice_watched(session) == on {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("watched is not {on}");
    }

    /// Nobody reads the session any more, though its answers may still be kept.
    async fn unread(&self) {
        for _ in 0..500 {
            if self.w.state.bus.voice_watchers(&self.own).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("still read");
    }

    /// A socket of the key that watches its own session's text, the prompt known.
    async fn listener(&self) -> Socket {
        let mut ws = self.w.socket(&self.key.token).await.expect("admitted");
        ws.send(json!({ "type": "watch_text", "session_id": self.own, "watch": true })).await;
        self.teed(&self.own, true).await;
        self.echo(&self.own, PROMPT);
        ws.until(|e| matches!(e, ServerEvent::Stream { .. })).await;
        ws
    }

    async fn settings(&self, data: Value) {
        sqlx::query(
            "INSERT INTO user_settings (user_id, version, data) VALUES ($1, 1, $2) \
                     ON CONFLICT (user_id) DO UPDATE SET data = $2",
        )
        .bind(self.w.user)
        .bind(data)
        .execute(&self.w.pool)
        .await
        .unwrap();
    }

    /// Everything the socket gets up to a mark published now.
    async fn heard(&self, ws: &mut Socket) -> Vec<ServerEvent> {
        // The text has gone through the gateway and the bus by then.
        tokio::time::sleep(Duration::from_millis(150)).await;
        self.w.publish_status(&self.own);
        ws.until(|e| matches!(e, ServerEvent::Status { .. })).await
    }
}

fn text_of(events: &[ServerEvent]) -> String {
    let deltas = events.iter().filter_map(|e| match e {
        ServerEvent::TextDelta { delta, .. } => Some(delta.as_str()),
        _ => None,
    });
    deltas.collect()
}

fn is_text(event: &ServerEvent) -> bool {
    matches!(event, ServerEvent::TextDelta { .. })
}

#[tokio::test(flavor = "multi_thread")]
async fn text_arrives_while_the_answer_is_written() {
    let Some(s) = stage("live_text_arrives").await else { return };
    let mut ws = s.listener().await;
    let mut answer = s.sings().await;
    answer.delta(0, &json!({ "type": "thinking_delta", "thinking": "a thought " }));
    answer.text("Over the ");
    let first = ws.until(is_text).await;
    assert!(!answer.harness.is_finished(), "the upstream still writes");
    // A socket gets a heartbeat whenever it is due.
    let first: Vec<_> =
        first.into_iter().filter(|e| !matches!(e, ServerEvent::Heartbeat { .. })).collect();
    let [ServerEvent::TextDelta { session_id, item_id, delta }] = first.as_slice() else {
        panic!("{first:?}")
    };
    assert_eq!((session_id, delta.as_str()), (&s.own, "Over the "));
    assert!(item_id.starts_with("gw:") && item_id.ends_with(":1"), "{item_id}");

    answer.text("hills");
    answer.stop();
    let last = ws.until(is_text).await;
    assert_eq!(text_of(&last), "hills", "the last word waits for the end of the block only");
    answer.delta(2, &json!({ "type": "input_json_delta", "partial_json": "{\"text_delta\": 1}" }));
    let rest = s.heard(&mut ws).await;
    assert_eq!(rest.len(), 1, "no thought, no tool input, no prompt: {rest:?}");
    answer.ends().await;

    ws.send(json!({ "type": "watch_text", "session_id": s.own, "watch": false })).await;
    s.teed(&s.own, false).await;
    s.w.gone().await;
}

/// Measured, not judged: `--nocapture` shows it.
#[tokio::test(flavor = "multi_thread")]
async fn the_way_of_a_word_is_short() {
    let Some(s) = stage("live_text_latency").await else { return };
    let mut ws = s.listener().await;
    for (name, first, piece) in
        [("ends on a space", "word ", "word "), ("as models write", "word", " word")]
    {
        let mut took = Vec::new();
        for _ in 0..40 {
            let mut answer = s.sings().await;
            let from = Instant::now();
            answer.text(first);
            let mut ws_next = Box::pin(ws.until(is_text));
            loop {
                // 25 ms between the pieces is a model at 40 tokens a second.
                let tick = tokio::time::sleep(Duration::from_millis(25));
                tokio::select! {
                    _ = &mut ws_next => break,
                    () = tick => answer.text(piece),
                }
            }
            took.push(from.elapsed());
            drop(ws_next);
            answer.stop();
            answer.ends().await;
            s.heard(&mut ws).await;
        }
        took.sort();
        println!("{name}: median {:?}, max {:?}", took[took.len() / 2], took[took.len() - 1]);
        assert!(took[took.len() / 2] < Duration::from_millis(500), "{took:?}");
    }
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_session_is_heard() {
    let Some(mut s) = stage("live_text_others").await else { return };
    let other_key = s.w.client().await;
    let (others, _) = s.w.started(&other_key).await;
    let persons = s.w.others().await;
    let mut ws = s.listener().await;
    for foreign in [&others, &persons] {
        // Somebody else has the gateway read them.
        let (session_id, watcher) = (foreign.clone(), Uuid::new_v4());
        s.w.state.bus.publish_voice(VoiceEvent::Watch {
            session_id,
            watcher,
            on: true,
            lingers: false,
        });
        ws.refusal(json!({ "type": "watch_text", "session_id": foreign, "watch": true })).await;
        s.echo(foreign, PROMPT);
        let mut answer = s.asks(foreign, json!([{ "role": "user", "content": PROMPT }])).await;
        answer.text("not yours ");
        answer.stop();
        answer.ends().await;
        let heard = s.heard(&mut ws).await;
        assert!(!heard.iter().any(|e| about(e, foreign) || is_text(e)), "{heard:?}");
    }
    s.w.gone().await;
}

/// The watch alone does not let text through: whose the session is, is asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_stops_being_the_keys_is_silent() {
    let Some(s) = stage("live_text_disowned").await else { return };
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) \
         VALUES ($1, 'message', $2)",
    )
    .bind(&s.own)
    .bind(json!({ "role": "user", "text": PROMPT }))
    .execute(&s.w.pool)
    .await
    .unwrap();
    for own in [true, false] {
        let mut ws = s.w.socket(&s.key.token).await.unwrap();
        ws.send(json!({ "type": "watch_text", "session_id": s.own, "watch": true })).await;
        s.teed(&s.own, true).await;
        if !own {
            sqlx::query("DELETE FROM client_sessions WHERE session_id = $1")
                .bind(&s.own)
                .execute(&s.w.pool)
                .await
                .unwrap();
        }
        let mut answer = s.sings().await;
        answer.text("la ");
        let next = tokio::time::timeout(Duration::from_secs(2), ws.until(is_text)).await;
        assert_eq!(next.is_ok(), own, "a prompt from before the watch counts too: {next:?}");
        answer.ends().await;
        drop(ws);
        s.teed(&s.own, false).await;
    }
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_ends_stops_the_text() {
    let Some(s) = stage("live_text_key_ends").await else { return };
    for sql in [
        "UPDATE auth_keys SET revoked_at = now() WHERE id = $1",
        "UPDATE auth_keys SET revoked_at = NULL, expires_at = now() WHERE id = $1",
    ] {
        let mut ws = s.listener().await;
        let mut answer = s.sings().await;
        answer.text("la ");
        ws.until(is_text).await;
        sqlx::query(sql).bind(s.key.id).execute(&s.w.pool).await.unwrap();
        s.w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
        let from = Instant::now();
        ws.closes().await;
        assert!(from.elapsed() < Duration::from_secs(6), "{:?}", from.elapsed());
        s.teed(&s.own, false).await;
        answer.text("la ");
        answer.ends().await;
        sqlx::query("UPDATE auth_keys SET revoked_at = NULL, expires_at = now() + interval '1 day' WHERE id = $1")
            .bind(s.key.id)
            .execute(&s.w.pool)
            .await
            .unwrap();
        s.w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
    }
    s.w.gone().await;
}

/// 24 MB, more than the buffers on the way to a socket nobody reads can take.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_never_slows_or_changes_the_answer() {
    #[derive(Debug, PartialEq)]
    enum Listens {
        Nobody,
        Reads,
        NeverReads,
        BreaksOff,
    }
    let Some(s) = stage("live_text_harness").await else { return };
    let line = "la ".repeat(40_000);
    let mut took = Vec::new();
    for how in [Listens::Nobody, Listens::Reads, Listens::NeverReads, Listens::BreaksOff] {
        let mut ws = if how == Listens::Nobody { None } else { Some(s.listener().await) };
        assert_eq!(s.w.state.bus.voice_watched(&s.own), how != Listens::Nobody);
        let reader = if how == Listens::Reads {
            let mut ws = ws.take().unwrap();
            Some(tokio::spawn(async move { while ws.0.next().await.is_some_and(|m| m.is_ok()) {} }))
        } else {
            None
        };
        let mut answer = s.sings().await;
        for n in 0..200 {
            answer.text(&line);
            if n == 50 && how == Listens::BreaksOff {
                ws = None;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        took.push((how, answer.ends().await));
        if let Some(ws) = &mut ws {
            // It is stuck, and the key ends: the watch is not held for it.
            sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
                .bind(s.key.id)
                .execute(&s.w.pool)
                .await
                .unwrap();
            s.w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
            let end = Instant::now();
            while s.w.state.bus.voice_watched(&s.own) {
                assert!(end.elapsed() < Duration::from_secs(25), "the watch outlives its key");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            ws.0.get_mut();
            sqlx::query("UPDATE auth_keys SET revoked_at = NULL WHERE id = $1")
                .bind(s.key.id)
                .execute(&s.w.pool)
                .await
                .unwrap();
            s.w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
        }
        drop(ws);
        if let Some(reader) = reader {
            reader.abort();
        }
        s.teed(&s.own, false).await;
    }
    println!("{took:?}");
    let nobody = took[0].1;
    assert!(took.iter().all(|(_, t)| *t < nobody * 2), "{took:?}");
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_in_pieces_stays_hidden() {
    let Some(s) = stage("live_text_secrets").await else { return };
    let ghp = format!("{}{}", "gh", "p_ABCDEFGHIJKLMNOPQRSTUVWX0123456789ab");
    let patterns = |all: &[(&str, &str)]| {
        let all: Vec<Value> =
            all.iter().map(|(n, r)| json!({ "name": n, "regex": r, "enabled": true })).collect();
        json!({ "secretScrubPatterns": all })
    };
    let mut ws = s.listener().await;
    let words = patterns(&[("nest", r"NEST-\d{4}")]);
    let spaced = patterns(&[("nest", r"nest \d{4}")]);
    let off = json!({ "secretScrubEnabled": false });
    let hidden = "[REDACTED:user]";
    let cases: [(&Value, String, String); 7] = [
        (&words, format!("use {ghp} now"), "use [REDACTED:github_token] now".into()),
        (&words, "in NEST-4711 now".into(), "in [REDACTED:nest] now".into()),
        (&spaced, "in nest 4711 now".into(), "in [REDACTED:nest] now".into()),
        (&words, "say <redacted>blue egg</redacted> now".into(), format!("say {hidden} now")),
        (&words, "it was grey feather then".into(), format!("it was {hidden} then")),
        (&off, format!("a <redacted>b c</redacted> {ghp}"), format!("a {hidden} {ghp}")),
        (&words, "the last is NEST-4711".into(), "the last is [REDACTED:nest]".into()),
    ];
    // The user hid it in an earlier turn; the model repeats it without the tags.
    let messages = json!([
        { "role": "user", "content": "it is <redacted>grey feather</redacted>" },
        { "role": "assistant", "content": "ok" },
        { "role": "user", "content": PROMPT },
    ]);
    for (settings, said, want) in cases {
        s.settings(settings.clone()).await;
        for size in [1, 7, said.len()] {
            let mut answer = s.asks(&s.own, messages.clone()).await;
            for piece in said.as_bytes().chunks(size) {
                answer.text(std::str::from_utf8(piece).unwrap());
            }
            answer.stop();
            answer.ends().await;
            let heard = s.heard(&mut ws).await;
            assert_eq!(text_of(&heard), want, "in pieces of {size}");
        }
    }
    s.w.gone().await;
}

/// The socket has to know its owner's patterns before it may show anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_with_a_secret_is_still_known_and_a_side_call_is_not_heard() {
    let Some(s) = stage("live_text_side_calls").await else { return };
    let mut ws = s.listener().await;
    s.echo(&s.own, "open it with [REDACTED:user] please");
    ws.until(|e| matches!(e, ServerEvent::Stream { .. })).await;
    let asked = "open it with <redacted>grey feather</redacted> please";
    let mut main = s.asks(&s.own, json!([{ "role": "user", "content": asked }])).await;
    let mut side = s.asks(&s.own, json!([{ "role": "user", "content": "find a nest" }])).await;
    side.text("a subagent's words ");
    main.text("opened ");
    side.stop();
    main.stop();
    side.ends().await;
    main.ends().await;
    let heard = s.heard(&mut ws).await;
    assert_eq!(text_of(&heard), "opened ", "{heard:?}");
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn text_of_a_daemon_that_streams_itself_is_not_doubled() {
    let Some(s) = stage("live_text_once").await else { return };
    let mut ws = s.listener().await;
    let turn_end = json!({ "type": "turn_end", "ts": 0 });
    for _ in 0..2 {
        let mut answer = s.sings().await;
        for word in ["over ", "the ", "hills "] {
            answer.text(word);
            tokio::time::sleep(Duration::from_millis(40)).await;
            s.daemon_says(word);
        }
        answer.stop();
        answer.ends().await;
        assert_eq!(text_of(&s.heard(&mut ws).await), "over the hills ");
        s.publish(&s.own, turn_end.clone());
    }
    // A turn over another account: the gateway has nothing of its beginning.
    s.daemon_says("far away ");
    assert_eq!(text_of(&s.heard(&mut ws).await), "far away ");
    let mut answer = s.sings().await;
    answer.text("far away ");
    answer.stop();
    answer.ends().await;
    assert_eq!(text_of(&s.heard(&mut ws).await), "", "the one that began goes on");
    s.w.gone().await;
}

/// After lost text half a secret could stand alone, so that answer stays silent.
#[tokio::test]
async fn after_a_gap_the_next_answer_is_heard_again() {
    let Some(s) = stage("live_text_gap").await else { return };
    let mut ws = s.listener().await;
    let bus = &s.w.state.bus;
    let request = |id: &str| VoiceEvent::Request {
        session_id: s.own.clone(),
        request_id: id.into(),
        user_text: PROMPT.into(),
        literals: Vec::new(),
    };
    let delta = |id: &str, delta: &str| VoiceEvent::Delta {
        session_id: s.own.clone(),
        item_id: format!("gw:{id}:1"),
        delta: delta.into(),
    };
    bus.publish_voice(request("a"));
    bus.publish_voice(delta("a", "one "));
    ws.until(is_text).await;
    // More than the bus keeps, before anybody else runs.
    for _ in 0..3000 {
        bus.publish_voice(VoiceEvent::Held { id: Uuid::nil() });
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    bus.publish_voice(delta("a", "two "));
    bus.publish_voice(request("b"));
    bus.publish_voice(delta("b", "three "));
    assert_eq!(text_of(&s.heard(&mut ws).await), "three ");
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_persons_text_has_one_source_and_none_without_a_watch() {
    let Some(s) = stage("live_text_person_source").await else { return };
    let mut ws = s.w.socket(&s.w.person).await.unwrap();
    let mut idle = s.w.socket(&s.w.person).await.unwrap();
    ws.send(json!({ "type": "watch_text", "session_id": s.own, "watch": true })).await;
    s.teed(&s.own, true).await;
    s.echo(&s.own, PROMPT);
    for socket in [&mut ws, &mut idle] {
        socket.until(|e| matches!(e, ServerEvent::Stream { .. })).await;
    }
    s.daemon_says("from the daemon ");
    ws.until(is_text).await;
    let mut answer = s.sings().await;
    answer.text("from the gateway ");
    answer.stop();
    answer.ends().await;
    s.daemon_says("again ");
    let heard = s.heard(&mut ws).await;
    assert_eq!(text_of(&heard), "again ", "{heard:?}");
    let unwatched = idle.until(|e| matches!(e, ServerEvent::Status { .. })).await;
    assert_eq!(text_of(&unwatched), "", "{unwatched:?}");
    drop(ws);
    s.unread().await;
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_reads_along_on_their_own_session_only() {
    let Some(s) = stage("live_text_person").await else { return };
    let hidden = json!({ "name": "nest", "regex": r"NEST-\d{4}", "enabled": true });
    s.settings(json!({ "secretScrubPatterns": [hidden] })).await;
    let (_, stranger) =
        user_with_key(&s.w.pool, &[Scope::Read, Scope::Spawn, Scope::Dispatch]).await;
    let mut ws = s.w.socket(&s.w.person).await.expect("admitted");
    let mut other = s.w.socket(&stranger).await.expect("admitted");
    for socket in [&mut ws, &mut other] {
        socket.send(json!({ "type": "watch_text", "session_id": s.own, "watch": true })).await;
    }
    s.teed(&s.own, true).await;
    s.echo(&s.own, PROMPT);
    ws.until(|e| matches!(e, ServerEvent::Stream { .. })).await;
    let mut answer = s.sings().await;
    answer.text("It sits in NEST-4711 over ");
    let first = text_of(&ws.until(is_text).await);
    assert!(!answer.harness.is_finished(), "the upstream still writes");
    answer.text("the hills");
    answer.stop();
    answer.ends().await;
    let said = first + &text_of(&s.heard(&mut ws).await);
    assert_eq!(said, "It sits in [REDACTED:nest] over the hills");
    let next = tokio::time::timeout(Duration::from_secs(1), other.until(is_text)).await;
    assert!(next.is_err(), "{next:?}");

    // The last page that shows the session is closed.
    drop(ws);
    s.unread().await;
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_comes_back_in_the_middle_gets_what_was_written() {
    let Some(s) = stage("live_text_comes_back").await else { return };
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
    )
    .bind(&s.own)
    .bind(json!({ "role": "user", "text": PROMPT }))
    .execute(&s.w.pool)
    .await
    .unwrap();
    let watch = json!({ "type": "watch_text", "session_id": s.own, "watch": true });
    let mut ws = s.w.socket(&s.w.person).await.unwrap();
    ws.send(watch.clone()).await;
    s.teed(&s.own, true).await;
    drop(ws);
    s.unread().await;

    let mut answer = s.sings().await;
    answer.text("Over the hills ");
    answer.text("and far ");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut ws = s.w.socket(&s.w.person).await.unwrap();
    ws.send(watch).await;
    for _ in 0..500 {
        if !s.w.state.bus.voice_watchers(&s.own).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    answer.text("away ");
    answer.stop();
    answer.ends().await;
    assert_eq!(text_of(&s.heard(&mut ws).await), "Over the hills and far away ");
    drop(ws);
    s.w.gone().await;
}
