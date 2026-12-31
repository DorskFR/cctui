//! The same words over `GET /sessions/{id}/text`, as `curl -N` reads them.

use reqwest::Response;

use super::*;

/// The key is checked every five seconds.
const KEY_ENDS: Duration = Duration::from_secs(7);

struct Reader {
    response: Response,
    rest: Vec<u8>,
}

impl Reader {
    /// The next line, an empty one too; `None` at the end.
    async fn any(&mut self, within: Duration) -> Option<String> {
        let read = async {
            loop {
                if let Some(end) = self.rest.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = self.rest.drain(..=end).collect();
                    return Some(String::from_utf8(line).unwrap().trim_end().to_owned());
                }
                let Some(chunk) = self.response.chunk().await.expect("a whole answer") else {
                    assert!(self.rest.is_empty(), "every line is a whole one");
                    return None;
                };
                self.rest.extend_from_slice(&chunk);
            }
        };
        tokio::time::timeout(within, read).await.expect("a line or the end in time")
    }

    async fn next(&mut self) -> Option<Value> {
        loop {
            let line = self.any(Duration::from_secs(10)).await?;
            if !line.is_empty() {
                return Some(serde_json::from_str(&line).unwrap());
            }
        }
    }

    async fn line(&mut self) -> Value {
        self.next().await.expect("the stream is open")
    }

    /// The lines up to the finished message `mark`, which is published now.
    async fn heard(&mut self, s: &Stage, session: &str) -> Vec<Value> {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let mark = Uuid::new_v4().to_string();
        s.publish(session, json!({ "type": "text", "content": mark, "ts": 0 }));
        let mut seen = Vec::new();
        loop {
            let line = self.line().await;
            if line["data"]["content"] == json!(mark) {
                return seen;
            }
            seen.push(line);
        }
    }

    async fn ends(mut self, within: Duration) -> Vec<String> {
        let mut seen = Vec::new();
        while let Some(line) = self.any(within).await {
            seen.push(line);
        }
        seen.retain(|line| !line.is_empty());
        seen
    }
}

fn words(lines: &[Value]) -> String {
    lines.iter().filter_map(|l| l["delta"].as_str()).collect()
}

impl Stage {
    fn text_url(&self, session: &str) -> String {
        format!("http://{}/api/v1/sessions/{session}/text", self.w.addr)
    }

    async fn asks_text(&self, token: &str, session: &str) -> Response {
        let get = self.w.http.get(self.text_url(session)).bearer_auth(token);
        get.header("accept-encoding", "gzip, br, zstd, deflate").send().await.unwrap()
    }

    async fn opens(&self, session: &str) -> Reader {
        let response = self.asks_text(&self.key.token, session).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut reader = Reader { response, rest: Vec::new() };
        assert_eq!(reader.line().await, json!({ "type": "open", "from": "now" }));
        reader
    }

    /// A stream of the key's own session, the gateway watching, the prompt known.
    async fn reads(&self) -> Reader {
        let reader = self.opens(&self.own).await;
        self.teed(&self.own, true).await;
        self.echo(&self.own, PROMPT);
        reader
    }

    async fn sql(&self, sql: &'static str, id: Uuid) {
        sqlx::query(sql).bind(id).execute(&self.w.pool).await.unwrap();
        self.w.state.auth_config.purge_local(&cctui_server_kernel::auth::CachePurge::All);
    }
}

async fn refusal(response: Response) -> (StatusCode, String) {
    let status = response.status();
    // An open stream has no end to wait for.
    if status == StatusCode::OK {
        return (status, String::new());
    }
    let body: Value = response.json().await.unwrap_or(Value::Null);
    (status, body["error"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn lines_come_one_by_one_over_many_turns() {
    let Some(s) = stage("text_stream_lines").await else { return };
    let mut reader = s.reads().await;
    let header = |name: &str| reader.response.headers().get(name).map(|v| v.to_str().unwrap());
    assert_eq!(header("content-type"), Some("application/x-ndjson"));
    assert_eq!(header("cache-control"), Some("no-store, no-transform"));
    assert_eq!(header("x-accel-buffering"), Some("no"));
    assert_eq!(header("content-encoding"), None);
    for turn in 0..2 {
        let mut answer = s.sings().await;
        answer.delta(0, &json!({ "type": "thinking_delta", "thinking": "a thought " }));
        let mut items = std::collections::BTreeSet::new();
        for word in ["Over ", "the ", "hills "] {
            answer.text(word);
            let line = reader.line().await;
            assert!(!answer.harness.is_finished(), "the upstream still writes");
            items.insert(line["item_id"].as_str().unwrap().to_owned());
            let item = items.first().unwrap();
            let want = json!({ "type": "text_delta", "session_id": s.own, "item_id": item,
                "delta": word });
            assert_eq!(line, want);
        }
        assert_eq!(items.len(), 1);
        answer.stop();
        answer.delta(2, &json!({ "type": "input_json_delta", "partial_json": "{\"a\": 1}" }));
        answer.ends().await;

        for silent in [
            json!({ "type": "text", "content": "a thought", "kind": "thinking", "ts": 0 }),
            json!({ "type": "text", "content": "· a marker", "meta": true, "ts": 0 }),
            json!({ "type": "text", "content": "▷ User: again", "ts": 0 }),
            json!({ "type": "tool_call", "tool": "Bash", "input": { "command": "ls" }, "ts": 0 }),
            json!({ "type": "tool_result", "output_summary": "a file", "ts": 0 }),
            json!({ "type": "turn_summary", "detail": "sang", "ts": 0 }),
        ] {
            s.publish(&s.own, silent);
        }
        s.w.publish_status(&s.own);
        let said = json!({ "type": "text", "content": "Over the hills", "meta": false,
            "message_id": "msg_1", "seq": 7, "ts": turn });
        let replied = json!({ "type": "reply", "content": "Over", "ts": turn });
        let over = json!({ "type": "turn_end", "ts": turn });
        for data in [said, replied, over] {
            s.publish(&s.own, data.clone());
            let want = json!({ "type": "stream", "session_id": s.own, "data": data });
            assert_eq!(reader.line().await, want);
        }
        s.echo(&s.own, PROMPT);
    }
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_over_two_pieces_stays_hidden_in_the_stream() {
    let Some(s) = stage("text_stream_secrets").await else { return };
    s.settings(json!({ "secretScrubPatterns":
        [{ "name": "nest", "regex": r"NEST-\d{4}", "enabled": true }] }))
        .await;
    let mut reader = s.reads().await;
    let (ghp, ghp_rest) = (["gh", "p_ABCDEFGHIJKLM"].concat(), "NOPQRSTUVWX0123456789ab now ");
    for (first, second, want) in [
        (ghp.as_str(), ghp_rest, "[REDACTED:github_token] now "),
        ("in NEST-", "4711 now ", "in [REDACTED:nest] now "),
        ("say <redacted>blue ", "egg</redacted> now ", "say [REDACTED:user] now "),
    ] {
        let mut answer = s.sings().await;
        answer.text(first);
        tokio::time::sleep(Duration::from_millis(60)).await;
        answer.text(second);
        answer.stop();
        answer.ends().await;
        assert_eq!(words(&reader.heard(&s, &s.own).await), want);
    }
    s.w.gone().await;
}

/// Refused as on the other session routes, one that is not there no other way.
#[tokio::test(flavor = "multi_thread")]
async fn no_other_session_opens_or_is_heard() {
    let Some(mut s) = stage("text_stream_others").await else { return };
    let other_key = s.w.client().await;
    let (others, _) = s.w.started(&other_key).await;
    let persons = s.w.others().await;
    let (second, _) = s.w.started(&s.key).await;
    for foreign in [&others, &persons, &"nope".to_owned()] {
        let plain = format!("http://{}/api/v1/sessions/{foreign}", s.w.addr);
        let plain = s.w.http.get(plain).bearer_auth(&s.key.token).send().await.unwrap();
        let plain = refusal(plain).await;
        assert_eq!(plain.0, StatusCode::FORBIDDEN);
        assert_eq!(refusal(s.asks_text(&s.key.token, foreign).await).await, plain, "{foreign}");
    }
    let mut reader = s.reads().await;
    // The key's other session has a reader of its own, theirs somebody else.
    let mut beside = s.opens(&second).await;
    s.echo(&second, PROMPT);
    for session in [&others, &persons, &second] {
        let (session_id, watcher) = (session.clone(), Uuid::new_v4());
        s.w.state.bus.publish_voice(VoiceEvent::Watch {
            session_id,
            watcher,
            on: true,
            lingers: false,
        });
        s.echo(session, PROMPT);
        let mut answer = s.asks(session, json!([{ "role": "user", "content": PROMPT }])).await;
        answer.text("not this one ");
        answer.stop();
        answer.ends().await;
        s.publish(session, json!({ "type": "text", "content": "nor this", "ts": 0 }));
        s.publish(session, json!({ "type": "turn_end", "ts": 0 }));
        assert_eq!(reader.heard(&s, &s.own).await, Vec::<Value>::new(), "{session}");
    }
    assert_eq!(words(&beside.heard(&s, &second).await), "not this one ");
    s.w.gone().await;
}

/// The open stream does not let text through: whose the session is, is asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_stops_being_the_keys_is_silent_in_the_stream() {
    let Some(s) = stage("text_stream_disowned").await else { return };
    let mut reader = s.opens(&s.own).await;
    s.teed(&s.own, true).await;
    sqlx::query("DELETE FROM client_sessions WHERE session_id = $1")
        .bind(&s.own)
        .execute(&s.w.pool)
        .await
        .unwrap();
    s.echo(&s.own, PROMPT);
    let mut answer = s.sings().await;
    answer.text("la ");
    s.publish(&s.own, json!({ "type": "text", "content": "la", "ts": 0 }));
    answer.ends().await;
    let next = tokio::time::timeout(Duration::from_secs(2), reader.line()).await;
    assert!(next.is_err(), "{next:?}");
    s.w.gone().await;
}

#[tokio::test]
async fn only_a_client_key_in_the_header_opens_a_stream() {
    let Some(s) = stage("text_stream_keys").await else { return };
    let machine = user_token(&mint_secret());
    let new = NewKey {
        user_id: s.w.user,
        key_hash: &sha256_hex(&machine),
        key_preview: None,
        label: Some("machine"),
        kind: "machine",
        machine_id: Some(s.w.machine),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = Grant::fixture([Scope::Read, Scope::Spawn], None);
    register_key(&s.w.pool, new, grant).await.unwrap();
    let plugin = user_token(&mint_secret());
    key_of_kind(&s.w.pool, s.w.user, &plugin, "plugin", &[Scope::Read]).await;
    for (who, token) in [("person", &s.w.person), ("machine", &machine), ("plugin", &plugin)] {
        let (code, error) = refusal(s.asks_text(token, &s.own).await).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{who}");
        assert!(who == "plugin" || error.contains("client key"), "{who}: {error}");
    }
    let url = s.text_url(&s.own);
    let key = &s.key.token;
    for address in [url.clone(), format!("{url}?token={key}"), format!("{url}?key={key}")] {
        let response = s.w.http.get(&address).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    let cookie = format!("{}={key}", cctui_server_kernel::auth::AUTH_COOKIE);
    let response = s.w.http.get(&url).header("cookie", cookie).send().await.unwrap();
    let (code, error) = refusal(response).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    assert!(error.contains("Authorization header"), "{error}");
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_ends_closes_its_stream() {
    let Some(s) = stage("text_stream_key_ends").await else { return };
    for sql in [
        "UPDATE auth_keys SET revoked_at = now() WHERE id = $1",
        "UPDATE auth_keys SET revoked_at = NULL, expires_at = now() WHERE id = $1",
    ] {
        let mut reader = s.reads().await;
        let mut answer = s.sings().await;
        answer.text("la ");
        assert_eq!(reader.line().await["delta"], "la ");
        s.sql(sql, s.key.id).await;
        assert_eq!(reader.ends(KEY_ENDS).await, Vec::<String>::new(), "the session is not over");
        s.teed(&s.own, false).await;
        answer.ends().await;
        let again = s.asks_text(&s.key.token, &s.own).await;
        assert_eq!(again.status(), StatusCode::UNAUTHORIZED);
        s.sql(
            "UPDATE auth_keys SET revoked_at = NULL, expires_at = now() + interval '1 day' \
             WHERE id = $1",
            s.key.id,
        )
        .await;
    }
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_session_closes_its_stream() {
    use cctui_proto::adapter::EndReason;
    use cctui_server_kernel::events::{Actor, Event, kind, record_now};
    let Some(mut s) = stage("text_stream_session_ends").await else { return };
    let ended = |id: &str, reason: &str| {
        json!({ "type": "ended", "session_id": id, "reason": reason }).to_string()
    };
    let (other, _) = s.w.started(&s.key).await;

    let mut lost = s.reads().await;
    let event = |id: &str| {
        let event = Event::new(kind::SESSION_ENDED, Actor::System);
        event.session(id).detail(json!({ "end_reason": "machine_offline" }))
    };
    record_now(&s.w.pool, &s.w.state.bus, event(&other)).await.unwrap();
    assert!(lost.heard(&s, &s.own).await.is_empty(), "another session's end is not its own");
    record_now(&s.w.pool, &s.w.state.bus, event(&s.own)).await.unwrap();
    assert_eq!(lost.ends(Duration::from_secs(3)).await, [ended(&s.own, "machine_offline")]);
    s.teed(&s.own, false).await;

    // Only the daemon's own word of it, as an older record of it is not written again.
    let told = s.reads().await;
    s.w.state.bus.publish_server(ServerEvent::SessionEnded {
        session_id: s.own.clone(),
        reason: cctui_proto::models::SessionEndReason::Crashed,
        detail: None,
    });
    assert_eq!(told.ends(Duration::from_secs(3)).await, [ended(&s.own, "crashed")]);

    let completed = s.reads().await;
    cctui_server_sessions::routes::daemon::events::session::on_session_event(
        &s.w.state,
        s.w.machine,
        s.w.user,
        "claude-code",
        AdapterEvent::SessionEnded { local_id: s.own.clone(), reason: EndReason::Completed },
    )
    .await
    .unwrap();
    assert_eq!(completed.ends(Duration::from_secs(3)).await, [ended(&s.own, "completed")]);

    // A message wakes it, so a reader may be there first.
    let mut early = s.opens(&s.own).await;
    record_now(&s.w.pool, &s.w.state.bus, event(&s.own)).await.unwrap();
    assert!(early.heard(&s, &s.own).await.is_empty(), "the record of the end before it");
    let mut again = s.opens(&s.own).await;
    assert!(again.heard(&s, &s.own).await.is_empty());
    s.sql("UPDATE sessions SET ended_at = now() WHERE machine_uuid = $1", s.w.machine).await;
    record_now(&s.w.pool, &s.w.state.bus, event(&s.own)).await.unwrap();
    assert_eq!(again.ends(Duration::from_secs(3)).await, [ended(&s.own, "machine_offline")]);
    early.ends(Duration::from_secs(3)).await;
    let early = s.opens(&s.own).await;
    let path = format!("/api/v1/sessions/{}/archive", s.own);
    let (code, _) = s.w.call(&s.key.token, Method::POST, &path, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert_eq!(early.ends(Duration::from_secs(3)).await, [ended(&s.own, "archived")]);
    let late = s.opens(&s.own).await;
    assert_eq!(late.ends(Duration::from_secs(3)).await, [ended(&s.own, "archived")]);
    s.teed(&s.own, false).await;
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_breaks_off_releases_its_watch() {
    let Some(s) = stage("text_stream_breaks_off").await else { return };
    let reader = s.reads().await;
    assert!(!s.w.state.bus.text_watch_inc(&s.own), "the daemon is asked for its text too");
    drop(reader);
    // Nothing is said meanwhile, so no write fails.
    s.teed(&s.own, false).await;
    assert!(s.w.state.bus.text_watch_dec(&s.own), "only this test's own watch was left");
    s.w.gone().await;
}

/// 24 MB, more than the buffers on the way to a reader that takes nothing can hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_reader_is_dropped_and_holds_nobody_up() {
    let Some(s) = stage("text_stream_stuck").await else { return };
    let line = "la ".repeat(40_000);
    let mut took = Vec::new();
    for stuck in [false, true] {
        let hanging = if stuck { Some(s.reads().await) } else { None };
        let mut good = s.reads().await;
        let good = tokio::spawn(async move {
            let mut bytes = 0;
            while bytes < 200 * 120_000 {
                bytes += good.line().await["delta"].as_str().map_or(0, str::len);
            }
        });
        let mut answer = s.sings().await;
        for _ in 0..200 {
            answer.text(&line);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        took.push(answer.ends().await);
        tokio::time::timeout(Duration::from_secs(10), good).await.expect("all of it").unwrap();
        if let Some(mut hanging) = hanging {
            // Its watch is the last one, and it reads nothing of the 24 MB.
            let from = Instant::now();
            while s.w.state.bus.voice_watched(&s.own) {
                assert!(from.elapsed() < Duration::from_secs(14), "the stuck reader is kept");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut bytes = 0;
            while let Some(line) = hanging.next().await {
                bytes += line["delta"].as_str().map_or(0, str::len);
            }
            assert!(bytes < 200 * 120_000, "it was cut off");
        } else {
            s.teed(&s.own, false).await;
        }
    }
    println!("{took:?}");
    assert!(took[1] < took[0] * 2, "{took:?}");
    s.w.gone().await;
}

/// The end of the session could be among what was lost.
#[tokio::test]
async fn a_stream_that_lost_lines_closes() {
    let Some(s) = stage("text_stream_lag").await else { return };
    let reader = s.reads().await;
    // More than the bus keeps, before anybody else runs.
    for _ in 0..600 {
        s.w.publish_status("somebody");
    }
    assert_eq!(reader.ends(Duration::from_secs(3)).await, Vec::<String>::new());
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_has_four_streams_at_most() {
    let Some(mut s) = stage("text_stream_limit").await else { return };
    let other_key = s.w.client().await;
    let (others, _) = s.w.started(&other_key).await;
    let first = s.opens(&s.own).await;
    let _rest = (s.opens(&s.own).await, s.opens(&s.own).await, s.opens(&s.own).await);
    let (code, error) = refusal(s.asks_text(&s.key.token, &s.own).await).await;
    assert_eq!(code, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(error, "this key already has 4 text streams open; close one first");
    let another = s.asks_text(&other_key.token, &others).await;
    assert_eq!(another.status(), StatusCode::OK, "each key has its own four");
    drop(first);
    let from = Instant::now();
    while s.asks_text(&s.key.token, &s.own).await.status() != StatusCode::OK {
        assert!(from.elapsed() < Duration::from_secs(3), "a closed one makes room");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    s.w.gone().await;
}

#[tokio::test]
async fn a_silent_stream_sends_empty_lines() {
    let Some(s) = stage("text_stream_blank").await else { return };
    let mut reader = s.opens(&s.own).await;
    let from = Instant::now();
    assert_eq!(reader.any(Duration::from_secs(17)).await.as_deref(), Some(""));
    assert!(from.elapsed() > Duration::from_secs(13), "{:?}", from.elapsed());
    s.w.gone().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_stream_does_not_hold_the_servers_stop() {
    let Some(mut s) = stage("text_stream_stop").await else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    s.w.addr = listener.local_addr().unwrap();
    let app = crate::build_app(&s.w.state, &s.w.state.config, &s.w.state.auth_config);
    let (stop, stops) = tokio::sync::oneshot::channel::<()>();
    let bus = s.w.state.bus.clone();
    let signal = async move {
        let _ = stops.await;
        bus.close_streams();
    };
    let server = tokio::spawn(crate::serve_until(listener, app, signal, Duration::from_secs(20)));
    let reader = s.opens(&s.own).await;
    stop.send(()).unwrap();
    assert_eq!(reader.ends(Duration::from_secs(3)).await, Vec::<String>::new());
    let stopped = tokio::time::timeout(Duration::from_secs(8), server).await;
    assert!(matches!(stopped, Ok(Ok(Ok(())))), "the drain waits for it");
    s.w.gone().await;
}

/// What `"from":"now"` says.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_in_the_middle_of_an_answer_hears_the_next_one() {
    let Some(s) = stage("text_stream_middle").await else { return };
    // The gateway reads this answer already, for a reader that was there before.
    let mut before = s.reads().await;
    let mut answer = s.sings().await;
    answer.text("Over ");
    assert_eq!(before.line().await["delta"], "Over ");
    let mut reader = s.opens(&s.own).await;
    s.echo(&s.own, PROMPT);
    answer.text("the hills ");
    answer.stop();
    answer.ends().await;
    assert_eq!(words(&before.heard(&s, &s.own).await), "the hills ");
    // Its finished message comes: the mark of `before` is one.
    let lines = reader.heard(&s, &s.own).await;
    assert_eq!(words(&lines), "", "{lines:?}");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let mut answer = s.sings().await;
    answer.text("and far ");
    assert_eq!(reader.line().await["delta"], "and far ");
    answer.ends().await;
    s.w.gone().await;
}
