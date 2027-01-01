//! Deleting the sessions of a client key for good, over the real router and with
//! a daemon that takes what it is sent. Each test has a database of its own: a
//! sweep goes over all keys.

use std::collections::{BTreeMap, BTreeSet};

use cctui_proto::adapter::{PurgeKept, PurgeOutcome};
use cctui_server_kernel::test_support::with_isolated_database;
use cctui_server_sessions::client_purge as purge;
use cctui_server_sessions::routes::daemon::bumps::Bumps;
use cctui_server_sessions::routes::daemon::events;
use cctui_server_sessions::routes::daemon::ingest::Stored;

use super::*;

const DONE: PurgeOutcome = PurgeOutcome::Done { files: 3, bytes: 99 };
const HOURS: u32 = 24;

fn isolated<F, Fut>(name: &'static str, test: F) -> std::pin::Pin<Box<dyn Future<Output = ()>>>
where
    F: FnOnce(World) -> Fut + 'static,
    Fut: Future<Output = ()> + 'static,
{
    Box::pin(with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let mut conn = cctui_server_kernel::schema::migration_connection(&pool).await.unwrap();
        crate::schema::provision(&mut conn, true).await.unwrap();
        drop(conn);
        let world = world_on(pool).await;
        run(&world.pool, "UPDATE machines SET session_purge = TRUE").await;
        test(world).await;
    }))
}

async fn run(pool: &PgPool, sql: &str) -> u64 {
    match sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned())).execute(pool).await {
        Ok(done) => done.rows_affected(),
        Err(e) => panic!("{sql}: {e}"),
    }
}

async fn ids(pool: &PgPool, sql: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned())).fetch_all(pool).await.unwrap()
}

impl World {
    fn purge_path(&self, key: &Minted) -> String {
        format!("{}/{}/purge", self.keys(), key.id)
    }

    /// A key whose sessions go after a day; `armed` once a person confirmed it.
    async fn purging(&self, armed: bool) -> Minted {
        let profile = self.profile(json!({})).await;
        let binding = json!({ "profile_id": profile, "machine_id": self.machine,
            "working_dir": FOLDER, "delete_after_hours": HOURS });
        let (code, made) = self.mint_as(&self.person, json!({ "client": binding })).await;
        assert_eq!(code, StatusCode::OK, "{made}");
        let key = Minted {
            id: made["id"].as_str().unwrap().parse().unwrap(),
            token: made["key"].as_str().unwrap().to_owned(),
            profile,
        };
        self.long_ago(&key).await;
        if armed {
            self.confirm(&key).await;
        }
        key
    }

    async fn confirm(&self, key: &Minted) {
        let path = format!("{}/confirm", self.purge_path(key));
        let body = json!({ "delete_after_hours": HOURS });
        let (code, res) = self.call(&self.person, Method::POST, &path, Some(body)).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{res}");
    }

    /// The key has been as it is for a month.
    async fn long_ago(&self, key: &Minted) {
        run(
            &self.pool,
            &format!(
                "UPDATE client_keys SET purge_changed_at = now() - interval '30 days' \
                  WHERE key_id = '{}'",
                key.id
            ),
        )
        .await;
    }

    async fn event(&self, id: &str, event: AdapterEvent) {
        self.event_from(self.machine, id, event).await;
    }

    async fn event_from(&self, machine: Uuid, id: &str, event: AdapterEvent) {
        let bumps = Bumps::default();
        let adapter = "claude-code";
        events::handle_event(
            &self.state,
            &bumps,
            machine,
            self.user,
            adapter,
            event,
            Stored::Pending,
        )
        .await
        .unwrap_or_else(|e| panic!("{id}: {e}"));
    }

    async fn turn(&self, id: &str, role: &str, text: &str) {
        let line = Uuid::new_v4();
        let payload = json!({ "role": role, "text": text, "meta": false, "line_id": line });
        let event = AdapterEvent::Message { local_id: id.to_owned(), payload, turn_id: None };
        self.event(id, event).await;
    }

    /// The last line claude writes into a transcript, as the daemon passes it on.
    async fn exit_line(&self, id: &str) {
        let payload = json!({ "role": "system_marker", "marker": "cost-state",
            "text": "cost: $0.11 (+0/-0)", "cost_usd": 0.11 });
        let event = AdapterEvent::Message { local_id: id.to_owned(), payload, turn_id: None };
        self.event(id, event).await;
    }

    /// Everything known of the session is two days older than it was.
    async fn age(&self, id: &str) {
        for sql in [
            "UPDATE sessions SET registered_at = registered_at - interval '2 days', \
                last_tool_at = NULL, ended_at = ended_at - interval '2 days', \
                archived_at = archived_at - interval '2 days', tempo = 'idle', \
                transcript_offset = 77 WHERE id = $1",
            "UPDATE stream_events SET created_at = created_at - interval '2 days' \
              WHERE session_id = $1",
            "UPDATE session_token_usage SET created_at = created_at - interval '2 days' \
              WHERE session_id = $1",
            "UPDATE events SET occurred_at = occurred_at - interval '2 days' WHERE session_id = $1",
            "UPDATE client_messages SET sent_at = sent_at - interval '2 days' \
              WHERE session_id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&self.pool).await.unwrap();
        }
    }

    /// A session of `key` with one turn, quiet for two days.
    async fn quiet(&mut self, key: &Minted) -> String {
        self.told().await;
        let (id, _) = self.started(key).await;
        self.over(&id).await;
        id
    }

    /// [`Self::quiet`] without the second a start over HTTP waits for a refusal.
    async fn quiet_at_once(&self, key: &Minted) -> String {
        let id = Uuid::new_v4().to_string();
        let store = cctui_server_kernel::store::client_keys::record(&self.pool, key.id, &id);
        store.await.unwrap();
        cctui_server_kernel::store::client_purge::record(&self.pool, &id, Uuid::new_v4(), "hello")
            .await
            .unwrap();
        self.registers(&id, None).await;
        self.over(&id).await;
        id
    }

    async fn over(&self, id: &str) {
        self.turn(id, "user", "hello").await;
        self.turn(id, "assistant", "good morning").await;
        // Its events are written off to the side.
        for _ in 0..100 {
            let sql = format!("SELECT kind FROM events WHERE session_id = '{id}'");
            if !ids(&self.pool, &sql).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.age(id).await;
    }

    async fn sweep(&self) {
        assert!(purge::pass(&self.state).await.unwrap(), "no other server sweeps here");
    }

    /// Nothing waits for its next try any longer, and no command is on its way.
    async fn hours_pass(&self) {
        run(
            &self.pool,
            "UPDATE session_purges SET next_try_at = now(), sent_at = sent_at - interval '1 hour'",
        )
        .await;
    }

    /// The deletions the daemon was sent so far, by session.
    async fn told(&mut self) -> BTreeMap<String, Uuid> {
        // The daemon hands on what it got on a task of its own.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut out = BTreeMap::new();
        while let Ok(command) = self.commands.try_recv() {
            if let AdapterCommand::Purge { local_id, command_id, .. } = command {
                assert_eq!(out.insert(local_id, command_id), None, "told twice in one go");
            }
        }
        out
    }

    async fn answers(&self, id: &str, command_id: Uuid, outcome: PurgeOutcome) {
        let local_id = id.to_owned();
        self.event(id, AdapterEvent::Purged { local_id, command_id, outcome }).await;
    }

    async fn exists(&self, id: &str) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1)")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn survey(&self, key: &Minted) -> Value {
        let (code, seen) = self.call(&self.person, Method::GET, &self.purge_path(key), None).await;
        assert_eq!(code, StatusCode::OK, "{seen}");
        seen
    }

    /// `(state, reason)` of one session in the key's list.
    async fn listed(&self, key: &Minted, id: &str) -> (String, String) {
        let seen = self.survey(key).await;
        let all = seen["sessions"].as_array().unwrap();
        let one = all.iter().find(|s| s["session_id"] == id).unwrap_or_else(|| panic!("{seen}"));
        let word = |field: &str| one[field].as_str().unwrap_or_default().to_owned();
        (word("state"), word("reason"))
    }

    /// The deletion of a session from the first word to the last.
    async fn goes(&mut self, id: &str) {
        self.sweep().await;
        let told = self.told().await;
        let command = told.get(id).unwrap_or_else(|| panic!("{id} is not in {told:?}"));
        self.answers(id, *command, DONE).await;
        self.sweep().await;
        assert!(!self.exists(id).await);
    }
}

#[tokio::test]
async fn a_quiet_session_goes_once_a_person_confirmed_it_and_only_that_one() {
    isolated("purge_whole_way", |mut w| async move {
        let key = w.purging(false).await;
        let other = w.client().await;
        let id = w.quiet(&key).await;
        let theirs = w.quiet(&other).await;
        let own = w.others().await;
        w.age(&own).await;
        let busy = w.started(&key).await.0;

        let seen = w.survey(&key).await;
        assert_eq!((&seen["due"], &seen["kept"], &seen["confirmed_at"]), (&json!(1), &json!(1), &Value::Null));
        assert_eq!(w.listed(&key, &id).await, ("due".into(), String::new()));
        assert_eq!(seen["sessions"].as_array().unwrap().len(), 2, "nobody else's: {seen}");
        w.sweep().await;
        assert!(w.told().await.is_empty(), "an unconfirmed key only lists");

        w.confirm(&key).await;
        w.sweep().await;
        let AdapterCommand::Purge { local_id, command_id, working_dir, quiet_secs, seen_bytes, expires_at } =
            w.command().await
        else {
            panic!("a purge")
        };
        assert_eq!((local_id.as_str(), working_dir.as_str()), (id.as_str(), FOLDER));
        assert_eq!((quiet_secs, seen_bytes), (u64::from(HOURS) * 3600, 77));
        assert!(expires_at < chrono::Utc::now() + chrono::Duration::minutes(3));
        assert!(w.exists(&id).await, "nothing goes here before the machine has said done");
        w.sweep().await;
        assert!(w.exists(&id).await && w.told().await.is_empty());
        assert_eq!(w.listed(&key, &id).await, ("deleting".into(), String::new()));

        let path = format!("/api/v1/sessions/{id}/message");
        for token in [&key.token, &w.person] {
            let say = json!({ "content": "still there?" });
            let (code, res) = w.call(token, Method::POST, &path, Some(say)).await;
            assert_eq!(code, StatusCode::CONFLICT, "{res}");
        }
        // The person's try counts as their hand in it; without that it goes on.
        run(&w.pool, "UPDATE client_sessions SET person_at = NULL").await;

        // Ending its worker is part of the deletion, no sign of life, nor is what claude writes then.
        w.exit_line(&id).await;
        w.ended(&id).await;
        w.answers(&id, command_id, DONE).await;
        w.sweep().await;
        assert!(!w.exists(&id).await);
        for kept in [&theirs, &own, &busy] {
            assert!(w.exists(kept).await);
        }
        let said: Vec<(Option<String>, Option<Uuid>, String, Value)> = sqlx::query_as(
            "SELECT session_id, user_id, summary, detail FROM events WHERE kind = 'session.deleted'",
        )
        .fetch_all(&w.pool)
        .await
        .unwrap();
        assert_eq!(said.len(), 1);
        let (session, user, summary, detail) = &said[0];
        assert_eq!((session, user), (&None, &Some(w.user)));
        assert_eq!(*detail, json!({ "deleted_session": id, "messages": 3, "pictures": 0, "files": 3,
            "client_key": { "id": key.id, "label": "Kestrel" } }));
        assert!(!summary.contains("hello") && !detail.to_string().contains("hello"));

        // A late word of its daemon does not bring it back.
        w.ended(&id).await;
        assert!(!w.exists(&id).await);
    })
    .await;
}

impl World {
    async fn ended(&self, id: &str) {
        let reason = cctui_proto::adapter::EndReason::Killed;
        let ended = AdapterEvent::SessionEnded { local_id: id.to_owned(), reason };
        let _ = events::handle_event(
            &self.state,
            &Bumps::default(),
            self.machine,
            self.user,
            "claude-code",
            ended,
            Stored::Pending,
        )
        .await;
    }
}

#[tokio::test]
async fn only_a_person_sets_and_confirms_the_hours() {
    isolated("purge_who_sets", |mut w| async move {
        let key = w.client().await;
        let (_, stranger) = user_with_key(&w.pool, &[Scope::Read, Scope::Spawn]).await;
        let path = w.purge_path(&key);
        let confirm = format!("{path}/confirm");
        let day = json!({ "delete_after_hours": HOURS });
        let machine_token = user_token(&mint_secret());
        key_of_kind(&w.pool, w.user, &machine_token, "machine", &[Scope::Read]).await;
        let reader = user_token(&mint_secret());
        key_of_kind(&w.pool, w.user, &reader, "user", &[Scope::Read]).await;
        for (method, path) in [(Method::PUT, &path), (Method::POST, &confirm)] {
            let (code, res) = w.call(&reader, method, path, Some(day.clone())).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "a key that only reads: {res}");
        }
        for token in [&key.token, &stranger, &machine_token] {
            for (method, path) in [(Method::PUT, &path), (Method::POST, &confirm)] {
                let (code, res) = w.call(token, method.clone(), path, Some(day.clone())).await;
                assert!(
                    code == StatusCode::FORBIDDEN || code == StatusCode::UNAUTHORIZED,
                    "{method}: {code} {res}"
                );
            }
            let (code, res) = w.call(token, Method::GET, &path, None).await;
            assert!(
                code == StatusCode::FORBIDDEN || code == StatusCode::UNAUTHORIZED,
                "{code} {res}"
            );
        }
        let put = |hours: Value| json!({ "delete_after_hours": hours });
        let person = w.person.clone();
        for bad in [json!(0), json!(8761), json!(-1), json!("x")] {
            let (code, _) = w.call(&person, Method::PUT, &path, Some(put(bad.clone()))).await;
            assert!(code.is_client_error(), "{bad}");
        }
        assert_eq!(
            w.call(&person, Method::POST, &confirm, Some(day.clone())).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            w.call(&person, Method::PUT, &path, Some(day.clone())).await.0,
            StatusCode::NO_CONTENT
        );
        let other = Some(put(json!(HOURS + 1)));
        assert_eq!(
            w.call(&person, Method::POST, &confirm, other.clone()).await.0,
            StatusCode::CONFLICT,
            "only what was looked at is confirmed"
        );
        w.confirm(&key).await;
        w.long_ago(&key).await;
        let id = w.quiet(&key).await;
        assert_eq!(w.listed(&key, &id).await.0, "due");

        // The same value again changes nothing, another one takes it all back.
        assert_eq!(w.call(&person, Method::PUT, &path, Some(day)).await.0, StatusCode::NO_CONTENT);
        assert_ne!(w.survey(&key).await["confirmed_at"], Value::Null);
        assert_eq!(w.call(&person, Method::PUT, &path, other).await.0, StatusCode::NO_CONTENT);
        assert_eq!(w.survey(&key).await["confirmed_at"], Value::Null);
        assert_eq!(w.listed(&key, &id).await, ("kept".into(), "key_changed".into()));
        w.sweep().await;
        assert!(w.told().await.is_empty());
        let (_, keys) = w.call(&person, Method::GET, &w.keys(), None).await;
        let row =
            keys.as_array().unwrap().iter().find(|k| k["id"] == json!(key.id)).unwrap().clone();
        assert_eq!(
            (&row["client"]["delete_after_hours"], &row["client"]["delete_confirmed"]),
            (&json!(HOURS + 1), &json!(false))
        );
    })
    .await;
}

// `ID`: the session, `KEY`: its key, `USER`, `HOST`: its owner and machine.
const REASONS: &[(&str, &str, &str)] = &[
    (
        "a message today",
        "not_quiet",
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ('ID', 'message', '{\"role\":\"assistant\"}')",
    ),
    (
        "a tool today",
        "not_quiet",
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ('ID', 'tool_use', '{\"tool\":\"Bash\"}')",
    ),
    (
        "metered today",
        "not_quiet",
        "INSERT INTO session_token_usage (session_id, message_id, input_tokens) VALUES ('ID', 'm', 1)",
    ),
    (
        "an event today",
        "not_quiet",
        "INSERT INTO events (kind, session_id, actor, summary) VALUES ('session.renamed', 'ID', 'x', 'x')",
    ),
    (
        "a message on its way",
        "not_quiet",
        "INSERT INTO client_messages (session_id, turn, digest) VALUES ('ID', gen_random_uuid(), 'x')",
    ),
    ("a turn under way", "running", "UPDATE sessions SET tempo = 'active' WHERE id = 'ID'"),
    ("blocked", "running", "UPDATE sessions SET tempo = 'blocked' WHERE id = 'ID'"),
    (
        "a state nobody knows",
        "running",
        "UPDATE sessions SET tempo = NULL, agent_state = NULL WHERE id = 'ID'",
    ),
    (
        "an open prompt",
        "open_prompt",
        "INSERT INTO open_prompts (session_id, kind, request_id, event) VALUES ('ID', 'question', '', '{}')",
    ),
    (
        "a person's message",
        "person_wrote",
        "UPDATE client_sessions SET person_at = now() - interval '2 days' WHERE session_id = 'ID'",
    ),
    (
        "typed in the terminal",
        "person_wrote",
        "INSERT INTO stream_events (session_id, event_type, payload, created_at) VALUES ('ID', 'message', '{\"role\":\"user\",\"text\":\"mine\"}', now() - interval '2 days')",
    ),
    (
        "a question a person answered",
        "person_wrote",
        "INSERT INTO stream_events (session_id, event_type, payload, created_at) VALUES ('ID', 'tool_use', '{\"tool\":\"AskUserQuestion\"}', now() - interval '2 days')",
    ),
    (
        "from before the record",
        "not_recorded",
        "UPDATE client_sessions SET sends_recorded = FALSE WHERE session_id = 'ID'",
    ),
    ("pinned", "pinned", "UPDATE sessions SET pinned = TRUE WHERE id = 'ID'"),
    (
        "a child",
        "offspring",
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, parent_id) VALUES ('kid-ID', 'h', 'HOST', 'USER', '/w', 'ID')",
    ),
    (
        "a later one of its thread",
        "offspring",
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, thread_root_id) VALUES ('next-ID', 'h', 'HOST', 'USER', '/w', 'ID')",
    ),
    (
        "a follow-up",
        "offspring",
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir) VALUES ('up-ID', 'h', 'HOST', 'USER', '/w'); INSERT INTO session_followup_ops (id, source_session_id, idempotency_key, reason, instruction, archive_source, command_id, state, settled_at, target_session_id) VALUES (gen_random_uuid(), 'ID', 'k-ID', 'manual', 'x', FALSE, gen_random_uuid(), 'registered', now(), 'up-ID')",
    ),
    (
        "a follow-up being made",
        "offspring",
        "INSERT INTO session_followup_intents (spawn_key, parent_session_id) VALUES ('s-ID', 'ID')",
    ),
    (
        "a parent that is not the key's",
        "in_use",
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir) VALUES ('up-ID', 'h', 'HOST', 'USER', '/w'); UPDATE sessions SET parent_id = 'up-ID' WHERE id = 'ID'",
    ),
    ("a revoked key", "key_ended", "UPDATE auth_keys SET revoked_at = now() WHERE id = 'KEY'"),
    (
        "a key past its time",
        "key_ended",
        "UPDATE auth_keys SET expires_at = now() WHERE id = 'KEY'",
    ),
    ("an owner who is out", "key_ended", "UPDATE users SET disabled_at = now() WHERE id = 'USER'"),
    (
        "a new folder",
        "key_changed",
        "UPDATE client_keys SET working_dir = '/elsewhere' WHERE key_id = 'KEY'; UPDATE client_keys SET purge_armed_at = now() WHERE key_id = 'KEY'",
    ),
    (
        "other hours",
        "key_changed",
        "UPDATE client_keys SET delete_after_hours = 2 WHERE key_id = 'KEY'; UPDATE client_keys SET purge_armed_at = now() WHERE key_id = 'KEY'",
    ),
    (
        "a change nobody dated",
        "key_changed",
        "UPDATE client_keys SET purge_changed_at = NULL WHERE key_id = 'KEY'",
    ),
    (
        "no hours",
        "not_wanted",
        "UPDATE client_keys SET delete_after_hours = NULL WHERE key_id = 'KEY'",
    ),
    ("an old daemon", "old_daemon", "UPDATE machines SET session_purge = NULL WHERE id = 'HOST'"),
    (
        "a daemon that says no",
        "old_daemon",
        "UPDATE machines SET session_purge = FALSE WHERE id = 'HOST'",
    ),
    (
        "a revoked machine",
        "other_machine",
        "UPDATE machines SET revoked_at = now() WHERE id = 'HOST'",
    ),
    ("another machine", "other_machine", "UPDATE sessions SET machine_uuid = NULL WHERE id = 'ID'"),
    (
        "another harness",
        "other_harness",
        "UPDATE sessions SET adapter_id = 'codex' WHERE id = 'ID'",
    ),
];

/// One reason to stay at a time, each on a session that would go without it.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn whatever_speaks_for_a_session_keeps_it() {
    isolated("purge_never", |mut w| async move {
        // What ends a key, its owner or its machine is tried on one of its own;
        // the rest shares a key and a sweep.
        let shared = w.purging(true).await;
        let mut alone = Vec::new();
        let mut together = Vec::new();
        for case @ (what, _, sql) in REASONS {
            if sql.contains("WHERE id = 'USER'") || sql.contains("WHERE id = 'HOST'") {
                alone.push(case);
                continue;
            }
            let own = sql.contains("KEY");
            let key = if own { w.purging(true).await } else { shared.clone() };
            together.push((*what, w.quiet_at_once(&key).await, key, case));
        }
        let mut wrong = Vec::new();
        for (what, id, key, (_, reason, sql)) in &together {
            assert_eq!(client_survey(&w, key, id).await.0, "due", "{what}: due without it");
            w.apply(sql, id, key).await;
            let got = client_survey(&w, key, id).await;
            if got != ("kept".to_owned(), (*reason).to_owned()) {
                wrong.push(format!("{what}: listed as {got:?}"));
            }
        }
        w.sweep().await;
        let told = w.told().await;
        for (what, id, ..) in &together {
            if told.contains_key(id) {
                wrong.push(format!("{what}: the machine was told to delete it"));
            }
            assert!(w.exists(id).await);
        }
        run(&w.pool, "DELETE FROM session_purges; DELETE FROM client_keys").await;
        for (what, reason, sql) in alone {
            let key = w.purging(true).await;
            let id = w.quiet_at_once(&key).await;
            assert_eq!(client_survey(&w, &key, &id).await.0, "due", "{what}: due without it");
            w.apply(sql, &id, &key).await;
            let got = client_survey(&w, &key, &id).await;
            if got != ("kept".to_owned(), (*reason).to_owned()) {
                wrong.push(format!("{what}: listed as {got:?}"));
            }
            w.sweep().await;
            if w.told().await.contains_key(&id) {
                wrong.push(format!("{what}: the machine was told to delete it"));
            }
            assert!(w.exists(&id).await);
            // The next one starts on a clean slate.
            let undo = "DELETE FROM session_purges; DELETE FROM client_keys; \
                UPDATE users SET disabled_at = NULL; \
                UPDATE machines SET session_purge = TRUE, revoked_at = NULL";
            run(&w.pool, undo).await;
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    })
    .await;
}

impl World {
    async fn apply(&self, sql: &str, id: &str, key: &Minted) {
        let sql = sql
            .replace("ID", id)
            .replace("KEY", &key.id.to_string())
            .replace("USER", &self.user.to_string())
            .replace("HOST", &self.machine.to_string());
        run(&self.pool, &sql).await;
    }
}

/// As the page sees it, but past the sign-in: some reasons end the owner's.
async fn client_survey(w: &World, key: &Minted, id: &str) -> (String, String) {
    let seen = cctui_server_kernel::store::client_purge::survey(&w.pool, w.user, key.id)
        .await
        .unwrap()
        .expect("the key is there");
    let one = seen.sessions.iter().find(|s| s.session_id == id).expect("listed");
    let state = serde_json::to_value(one.state).unwrap();
    (state.as_str().unwrap().to_owned(), one.reason.clone().unwrap_or_default())
}

/// What others hold on to: a row in any of these tables is enough.
#[tokio::test]
async fn a_session_somebody_else_uses_stays() {
    isolated("purge_in_use", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let held: Vec<(&str, &str)> = DECIDED
            .iter()
            .filter_map(|(table, way)| match way {
                Way::Keeps(columns) => Some((*table, *columns)),
                _ => None,
            })
            .flat_map(|(table, columns)| columns.split(',').map(move |c| (table, c)))
            .collect();
        assert!(held.len() > 20);
        for (table, column) in held {
            assert_eq!(blocker(&w.pool, &id).await, None, "before {table}");
            fill(&w.pool, table, &[(column, &id)]).await;
            assert_eq!(blocker(&w.pool, &id).await.as_deref(), Some("in_use"), "{table}.{column}");
            run(&w.pool, &format!("DELETE FROM {table} WHERE {column} = '{id}'")).await;
        }
    })
    .await;
}

async fn blocker(pool: &PgPool, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT session_purge_blocker($1)").bind(id).fetch_one(pool).await.unwrap()
}

#[tokio::test]
async fn a_person_who_writes_in_a_session_keeps_it() {
    isolated("purge_person_writes", |mut w| async move {
        let key = w.purging(true).await;
        let say = json!({ "content": "hello" });
        // Over HTTP and over the socket, and with the very words the key used.
        let http = w.quiet(&key).await;
        let path = format!("/api/v1/sessions/{http}/message");
        assert_eq!(w.call(&w.person, Method::POST, &path, Some(say.clone())).await.0, StatusCode::ACCEPTED);
        let ws = w.quiet(&key).await;
        let mut socket = w.socket(&w.person).await.unwrap();
        socket.send(json!({ "type": "message", "session_id": ws, "content": "hello", "client_msg_id": "m1" })).await;
        socket.until(|e| matches!(e, ServerEvent::MessageAck { ok: true, .. })).await;
        let typed = w.quiet(&key).await;
        w.turn(&typed, "user", "hello").await;

        // The key's own second message, both ways, is no reason to stay.
        let own = w.quiet(&key).await;
        let path = format!("/api/v1/sessions/{own}/message");
        assert_eq!(w.call(&key.token, Method::POST, &path, Some(json!({ "content": "two" }))).await.0, StatusCode::ACCEPTED);
        let mut socket = w.socket(&key.token).await.unwrap();
        socket.send(json!({ "type": "message", "session_id": own, "content": "three", "client_msg_id": "m2" })).await;
        socket.until(|e| matches!(e, ServerEvent::MessageAck { ok: true, .. })).await;
        w.turn(&own, "user", "two").await;
        w.turn(&own, "user", "three\n").await;

        for id in [&http, &ws, &typed, &own] {
            w.age(id).await;
            run(&w.pool, "UPDATE client_sessions SET person_at = person_at - interval '2 days'").await;
        }
        w.sweep().await;
        assert_eq!(w.told().await.into_keys().collect::<Vec<_>>(), [own]);
        for id in [&http, &ws, &typed] {
            assert_eq!(w.listed(&key, id).await, ("kept".into(), "person_wrote".into()));
        }
    })
    .await;
}

#[tokio::test]
async fn children_go_before_their_parent_and_a_child_that_stays_keeps_it() {
    isolated("purge_offspring", |mut w| async move {
        let key = w.purging(true).await;
        let (top, mid, leaf) = (w.quiet(&key).await, w.quiet(&key).await, w.quiet(&key).await);
        run(
            &w.pool,
            &format!(
                "UPDATE sessions SET parent_id = '{top}' WHERE id = '{mid}'; \
            UPDATE sessions SET parent_id = '{mid}' WHERE id = '{leaf}'; \
            UPDATE sessions SET pinned = TRUE WHERE id = '{leaf}'"
            ),
        )
        .await;
        w.sweep().await;
        assert!(w.told().await.is_empty());
        for id in [&top, &mid] {
            assert_eq!(w.listed(&key, id).await, ("kept".into(), "offspring".into()));
        }
        run(&w.pool, "UPDATE sessions SET pinned = FALSE").await;
        assert_eq!(w.survey(&key).await["due"], json!(3), "all of one key and equally due");
        for id in [&leaf, &mid, &top] {
            w.goes(id).await;
        }
    })
    .await;
}

/// The words of the database itself, with no server code in between.
#[tokio::test]
async fn the_database_refuses_to_delete_any_other_session() {
    isolated("purge_db_guard", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let own = w.others().await;
        w.age(&own).await;
        let refused = |id: String| {
            let pool = w.pool.clone();
            async move {
                let done: Result<Value, _> =
                    sqlx::query_scalar("SELECT purge_session($1)").bind(&id).fetch_one(&pool).await;
                done.expect_err("refused").to_string()
            }
        };
        let not_done = "has not said";
        assert!(refused("no such".into()).await.contains(not_done));
        assert!(refused(own.clone()).await.contains(not_done));
        assert!(refused(id.clone()).await.contains(not_done));
        let row = |id: &str, state: &str| {
            format!("INSERT INTO session_purges (session_id, key_id, machine_id, state, command_id, next_try_at) \
                VALUES ('{id}', '{}', '{}', '{state}', gen_random_uuid(), now())", key.id, w.machine)
        };
        run(&w.pool, &row(&id, "asked")).await;
        assert!(refused(id.clone()).await.contains(not_done));
        run(&w.pool, "UPDATE session_purges SET state = 'kept'").await;
        assert!(refused(id.clone()).await.contains(not_done));
        run(&w.pool, "UPDATE session_purges SET state = 'machine_done'").await;

        // A normal session, even with a forged word of its machine.
        run(&w.pool, &row(&own, "machine_done")).await;
        assert!(refused(own.clone()).await.contains("not_of_a_key"));

        let other = w.purging(true).await;
        for (undo, sql, why) in [
            ("UPDATE client_keys SET delete_after_hours = 24; UPDATE client_keys SET purge_armed_at = now(), purge_changed_at = now() - interval '30 days'",
             "UPDATE client_keys SET delete_after_hours = NULL", "not_wanted"),
            ("UPDATE client_keys SET purge_armed_at = now()",
             "UPDATE client_keys SET purge_armed_at = NULL", "not_confirmed"),
            ("UPDATE sessions SET pinned = FALSE", "UPDATE sessions SET pinned = TRUE", "pinned"),
            ("DELETE FROM sessions WHERE id = 'kid'",
             "INSERT INTO sessions (id, machine_id, working_dir, parent_id) VALUES ('kid', 'h', '/w', 'ID')", "offspring"),
            ("UPDATE session_purges SET key_id = 'KEY'", "UPDATE session_purges SET key_id = 'OTHER'", "not_of_a_key"),
            ("SELECT 1", "UPDATE sessions SET last_tool_at = now()", "not_quiet"),
        ] {
            let text = |sql: &str| {
                sql.replace("ID'", &format!("{id}'")).replace("KEY", &key.id.to_string())
                    .replace("OTHER", &other.id.to_string())
            };
            run(&w.pool, &text(sql)).await;
            let said = refused(id.clone()).await;
            assert!(said.contains(&format!("is kept: {why}")), "{why}: {said}");
            run(&w.pool, &text(undo)).await;
        }
        run(&w.pool, "UPDATE sessions SET last_tool_at = NULL").await;
        assert!(w.exists(&own).await && w.exists(&id).await);
        w.sweep().await;
        assert!(w.exists(&own).await && !w.exists(&id).await, "it was the reasons that held it");
    })
    .await;
}

#[tokio::test]
async fn a_machine_that_is_away_is_asked_again_and_then_called_silent() {
    isolated("purge_machine_away", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        // A server no daemon is connected to.
        w.state = AppState::for_test(w.pool.clone());
        let mut pauses = Vec::new();
        for _ in 0..12 {
            w.hours_pass().await;
            w.sweep().await;
            assert!(w.exists(&id).await);
            pauses.push(sqlx::query_scalar::<_, i32>(
                "SELECT round(extract(epoch FROM next_try_at - now()) / 60)::int FROM session_purges",
            ).fetch_one(&w.pool).await.unwrap());
        }
        assert_eq!(pauses, [5, 10, 20, 40, 80, 160, 320, 640, 720, 720, 720, 720]);
        w.sweep().await;
        let attempts = ids(&w.pool, "SELECT attempts::text FROM session_purges").await;
        assert_eq!(attempts, ["12"], "not before its time");
        cctui_server_sessions::client_purge::refuse_while_deleting(&w.pool, &id)
            .await
            .expect("a machine that heard nothing deletes nothing: messages go on");
        assert_eq!(w.listed(&key, &id).await.0, "deleting");
        run(&w.pool, "UPDATE session_purges SET first_asked_at = now() - interval '8 days'").await;
        assert_eq!(w.listed(&key, &id).await.0, "silent");
        let seen = w.survey(&key).await;
        assert!(seen["sessions"][0]["asked_at"].is_string() && seen["silent"] == json!(1), "{seen}");

        w.commands = daemon(&w.state, w.machine);
        w.hours_pass().await;
        w.goes(&id).await;
    })
    .await;
}

#[tokio::test]
async fn what_the_machine_keeps_stays_here_with_its_reason() {
    isolated("purge_machine_keeps", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        for why in [
            PurgeKept::NotSupported,
            PurgeKept::Late,
            PurgeKept::BadId,
            PurgeKept::NotFound,
            PurgeKept::OtherId,
            PurgeKept::Busy,
            PurgeKept::Unread,
            PurgeKept::Link,
            PurgeKept::ForeignJob,
            PurgeKept::Failed,
            PurgeKept::Unknown,
        ] {
            w.hours_pass().await;
            w.sweep().await;
            let command = w.told().await[&id];
            w.answers(&id, command, PurgeOutcome::Kept { why }).await;
            w.sweep().await;
            assert!(w.exists(&id).await && w.told().await.is_empty());
            assert_eq!(w.listed(&key, &id).await, ("kept".into(), why.as_str().into()));
        }
        // An answer to an older command says nothing about this one.
        w.hours_pass().await;
        w.sweep().await;
        let command = w.told().await[&id];
        w.answers(&id, Uuid::new_v4(), PurgeOutcome::Kept { why: PurgeKept::Busy }).await;
        assert_eq!(w.listed(&key, &id).await.0, "deleting");
        w.answers(&id, command, DONE).await;
        w.sweep().await;
        assert!(!w.exists(&id).await);
    })
    .await;
}

#[tokio::test]
async fn another_machine_cannot_say_that_the_files_are_gone() {
    isolated("purge_foreign_machine", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let own = w.others().await;
        w.sweep().await;
        let command = w.told().await[&id];
        let stranger = machine_of(&w.pool, w.user).await;
        for (machine, session) in [(stranger, &id), (w.machine, &own)] {
            let said = AdapterEvent::Purged {
                local_id: session.clone(),
                command_id: command,
                outcome: DONE,
            };
            w.event_from(machine, session, said).await;
        }
        let kept = AdapterEvent::Purged {
            local_id: id.clone(),
            command_id: command,
            outcome: PurgeOutcome::Kept { why: PurgeKept::Busy },
        };
        w.event_from(stranger, &id, kept).await;
        assert_eq!(
            ids(&w.pool, "SELECT session_id || ' ' || state FROM session_purges").await,
            [format!("{id} asked")]
        );
        w.sweep().await;
        assert!(w.exists(&id).await && w.exists(&own).await);
    })
    .await;
}

/// The server dies after each step and another one, with nothing but the
/// database, goes on.
#[tokio::test]
async fn a_server_that_dies_between_two_steps_is_carried_on() {
    isolated("purge_crash", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let restart = |w: &mut World| {
            w.state = AppState::for_test(w.pool.clone());
            w.commands = daemon(&w.state, w.machine);
        };
        // Noted, and dead before the machine heard of it.
        run(&w.pool, &format!("INSERT INTO session_purges (session_id, key_id, machine_id, state, command_id, next_try_at) \
            VALUES ('{id}', '{}', '{}', 'asked', gen_random_uuid(), now() + interval '5 minutes')", key.id, w.machine)).await;
        restart(&mut w);
        w.sweep().await;
        assert!(w.told().await.is_empty() && w.exists(&id).await);
        w.hours_pass().await;
        w.sweep().await;
        let first = w.told().await[&id];

        // Told, and dead before the answer: the machine is told again and says the same.
        restart(&mut w);
        w.hours_pass().await;
        w.sweep().await;
        let second = w.told().await[&id];
        assert_ne!(first, second);
        w.answers(&id, first, DONE).await;

        // Answered, and dead in the middle of the deletion here: nothing of it stays done.
        let before = rows(&w.pool).await;
        let mut tx = w.pool.begin().await.unwrap();
        let _: Value = sqlx::query_scalar("SELECT purge_session($1)").bind(&id).fetch_one(&mut *tx).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(rows(&w.pool).await, before);
        restart(&mut w);
        w.sweep().await;
        assert!(!w.exists(&id).await);

        // Deleted, and the second answer comes only now.
        w.answers(&id, second, DONE).await;
        w.sweep().await;
        assert!(ids(&w.pool, "SELECT session_id FROM session_purges").await.is_empty());
        assert_eq!(ids(&w.pool, "SELECT kind FROM events WHERE kind = 'session.deleted'").await.len(), 1);
    })
    .await;
}

/// A table nobody decided about, and a write that fails for one session only.
#[tokio::test]
async fn one_session_the_database_will_not_let_through_stops_no_other() {
    isolated("purge_one_bad", |mut w| async move {
        let key = w.purging(true).await;
        let (bad, good) = (w.quiet(&key).await, w.quiet(&key).await);
        run(&w.pool, "CREATE FUNCTION no_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
            RAISE EXCEPTION 'broken' USING ERRCODE = 'XX000'; END $$").await;
        run(&w.pool, &format!("CREATE TRIGGER no_note BEFORE INSERT ON session_purges FOR EACH ROW \
            WHEN (NEW.session_id = '{bad}') EXECUTE FUNCTION no_note()")).await;
        w.sweep().await;
        assert_eq!(w.told().await.into_keys().collect::<Vec<_>>(), std::slice::from_ref(&good));

        run(&w.pool, "DROP TRIGGER no_note ON session_purges").await;
        run(&w.pool, "DELETE FROM session_purges").await;
        run(&w.pool, "CREATE TABLE notes (session_id text REFERENCES sessions (id))").await;
        run(&w.pool, &format!("INSERT INTO notes VALUES ('{bad}')")).await;
        w.sweep().await;
        let told = w.told().await;
        for id in [&bad, &good] {
            w.answers(id, told[id], DONE).await;
        }
        run(&w.pool, &format!("UPDATE session_purges SET next_try_at = next_try_at - interval '1 day' WHERE session_id = '{bad}'")).await;
        w.sweep().await;
        assert!(w.exists(&bad).await && !w.exists(&good).await);

        run(&w.pool, "DROP TABLE notes").await;
        w.sweep().await;
        assert!(w.exists(&bad).await, "it waits before it is tried again");
        w.hours_pass().await;
        w.sweep().await;
        assert!(!w.exists(&bad).await);
    })
    .await;
}

#[tokio::test]
async fn a_session_that_is_wanted_again_meanwhile_stays_here() {
    isolated("purge_wanted_again", |mut w| async move {
        let key = w.purging(true).await;
        let (gone, asked) = (w.quiet(&key).await, w.quiet(&key).await);
        w.sweep().await;
        let told = w.told().await;
        w.answers(&gone, told[&gone], DONE).await;
        run(&w.pool, "UPDATE sessions SET pinned = TRUE").await;
        w.sweep().await;
        assert!(w.exists(&gone).await);
        assert_eq!(w.listed(&key, &gone).await, ("kept".into(), "pinned".into()));

        // A command that may still be answered is not forgotten; an old one is,
        // and its answer is taken all the same.
        assert_eq!(ids(&w.pool, "SELECT session_id FROM session_purges").await.len(), 2);
        w.hours_pass().await;
        w.sweep().await;
        assert_eq!(
            ids(&w.pool, "SELECT session_id FROM session_purges").await,
            std::slice::from_ref(&gone)
        );
        w.answers(&asked, told[&asked], DONE).await;
        run(&w.pool, "UPDATE sessions SET pinned = FALSE").await;
        w.hours_pass().await;
        w.sweep().await;
        assert!(!w.exists(&gone).await && !w.exists(&asked).await);
    })
    .await;
}

#[tokio::test]
async fn work_after_the_machine_was_asked_keeps_the_session_and_so_does_a_cost_line_before() {
    isolated("purge_late_work", |mut w| async move {
        let key = w.purging(true).await;
        let (working, fresh) = (w.quiet(&key).await, w.quiet(&key).await);
        w.exit_line(&fresh).await;
        w.sweep().await;
        let told = w.told().await;
        assert!(!told.contains_key(&fresh), "its last line is of this very hour");
        w.turn(&working, "assistant", "still at it").await;
        w.answers(&working, told[&working], DONE).await;
        w.sweep().await;
        assert!(w.exists(&working).await && w.exists(&fresh).await);
        assert_eq!(w.listed(&key, &working).await, ("kept".into(), "not_quiet".into()));
    })
    .await;
}

#[tokio::test]
async fn a_turn_that_comes_with_the_last_answer_keeps_the_session_here() {
    isolated("purge_late_turn", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        w.sweep().await;
        let command = w.told().await[&id];
        w.turn(&id, "user", "typed in the terminal").await;
        w.age(&id).await;
        w.answers(&id, command, DONE).await;
        w.sweep().await;
        assert!(w.exists(&id).await);
        assert_eq!(w.listed(&key, &id).await, ("kept".into(), "person_wrote".into()));
    })
    .await;
}

#[tokio::test]
async fn two_servers_ask_once_and_delete_once() {
    isolated("purge_two_servers", |mut w| async move {
        let key = w.purging(true).await;
        let mut all = BTreeSet::new();
        for _ in 0..4 {
            all.insert(w.quiet(&key).await);
        }
        let second = AppState::for_test(w.pool.clone());
        let mut second_told = daemon(&second, w.machine);
        let mut holder = w.pool.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('client_session_purge'))").execute(&mut *holder).await.unwrap();
        assert!(!purge::pass(&w.state).await.unwrap(), "another server is at it");
        assert!(w.told().await.is_empty());
        holder.rollback().await.unwrap();

        let (a, b) = tokio::join!(purge::pass(&w.state), purge::pass(&second));
        assert!(a.unwrap() | b.unwrap());
        let mut told = w.told().await;
        while let Ok(AdapterCommand::Purge { local_id, command_id, .. }) = second_told.try_recv() {
            assert_eq!(told.insert(local_id, command_id), None, "asked by both");
        }
        assert_eq!(told.keys().cloned().collect::<BTreeSet<_>>(), all);
        for (id, command) in &told {
            w.answers(id, *command, DONE).await;
        }
        let (a, b) = tokio::join!(purge::pass(&w.state), purge::pass(&second));
        assert!(a.unwrap() | b.unwrap());
        assert_eq!(ids(&w.pool, "SELECT detail->>'deleted_session' FROM events WHERE kind = 'session.deleted' ORDER BY 1").await,
            all.into_iter().collect::<Vec<_>>());
    })
    .await;
}

#[tokio::test]
async fn a_picture_another_session_shows_stays_and_its_own_goes() {
    use cctui_server_blobs::blob_store::{BlobStore, SweepCursor, sweep_unreferenced_with};
    isolated("purge_pictures", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let own = w.others().await;
        let (alone, shared) = ("a".repeat(64), "b".repeat(64));
        for hash in [&alone, &shared] {
            fill(&w.pool, "daemon_blobs", &[("hash", hash)]).await;
            run(&w.pool, &format!("INSERT INTO session_blob_links (session_id, hash) VALUES ('{id}', '{hash}')")).await;
        }
        run(&w.pool, &format!("UPDATE daemon_blobs SET created_at = now() - interval '9 days', file_stored = FALSE; \
            INSERT INTO session_blob_links (session_id, hash) VALUES ('{own}', '{shared}')")).await;
        w.age(&id).await;
        assert_eq!(w.survey(&key).await["sessions"][0]["pictures"], json!(2));
        w.goes(&id).await;
        let grace = Duration::from_secs(1);
        sweep_unreferenced_with(&w.pool, &BlobStore::Postgres, grace, &SweepCursor::default()).await.unwrap();
        assert_eq!(ids(&w.pool, "SELECT hash FROM daemon_blobs").await, [shared]);
    })
    .await;
}

/// Of every account: what its page, its limits, the overview and the metrics say.
async fn figures(w: &World, accounts: &[Uuid]) -> Value {
    use cctui_server_accounts::gateway::usage::{local_window, window_tallies};
    let mut out = Vec::new();
    for account in accounts {
        let info = cctui_server_accounts::accounts::fetch_provider_info(&w.pool, *account)
            .await
            .unwrap()
            .unwrap();
        let info = serde_json::to_value(info).unwrap();
        let mut tallies: Vec<String> = Vec::new();
        for window in ["5 hours", "7 days", "30 days"] {
            let mut of: Vec<String> = window_tallies(&w.pool, *account, window)
                .await
                .iter()
                .map(|t| format!("{window} {t:?}"))
                .collect();
            of.sort();
            tallies.extend(of);
            let one = local_window(&w.state, *account, window, 1_000_000).await.unwrap();
            tallies.push(format!("{window} {}", one["utilization"]));
        }
        out.push(json!({ "tokens": info["total_tokens"], "usd": info["est_cost_usd"], "tallies": tallies }));
    }
    let (_, windows) =
        w.call(&w.person, Method::GET, "/api/v1/sessions/stats/tokens?tz_offset=-330", None).await;
    let mut usage = Vec::new();
    for query in ["days=2&tz_offset=-345", "days=30&tz_offset=210", "days=30&tz_offset=0"] {
        let (code, one) = w
            .call(&w.person, Method::GET, &format!("/api/v1/sessions/stats/usage?{query}"), None)
            .await;
        assert_eq!(code, StatusCode::OK, "{one}");
        usage.push(sorted(one));
    }
    let scraped: Vec<String> = crate::metrics::snapshot(&w.state, Some(w.user))
        .await
        .providers
        .iter()
        .map(|p| format!("{:?}", p.row))
        .collect();
    json!({ "accounts": out, "windows": windows, "usage": usage, "metrics": scraped })
}

/// Rows of equal weight come in any order.
fn sorted(mut usage: Value) -> Value {
    for list in ["models", "heatmap", "buckets"] {
        if let Some(rows) = usage[list].as_array_mut() {
            for row in rows.iter_mut() {
                if let Some(usd) = row["cost_usd"].as_f64() {
                    row["cost_usd"] = json!(format!("{usd:.9}"));
                }
            }
            rows.sort_by_key(ToString::to_string);
        }
    }
    usage
}

#[tokio::test]
async fn totals_and_limits_of_every_account_are_the_same_afterwards() {
    isolated("purge_usage", |mut w| async move {
        let key = w.purging(true).await;
        let own = w.others().await;
        let (first, moved, plain) = (w.quiet(&key).await, w.quiet(&key).await, w.quiet(&key).await);
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let models = json!([{ "model": "fw-a", "price_input_per_mtok": 3.0,
            "price_cached_input_per_mtok": 0.3, "price_output_per_mtok": 15.0 }]);
        for (id, name, family) in [(a, "one", "fireworks"), (b, "two", "anthropic")] {
            run(&w.pool, &format!(
                "INSERT INTO accounts (id, user_id, name) VALUES ('{id}', '{0}', '{name}'); \
                 INSERT INTO account_providers (id, account_id, user_id, provider, encrypted_access_token, auth_scheme, models) \
                 VALUES ('{id}', '{id}', '{0}', '{family}', 'x', 'api_key', '{models}')", w.user)).await;
        }
        // `moved` went from one account to the other; `plain` has usage no
        // account is known for, and a request without a model.
        for (n, (session, account)) in [(&first, a), (&moved, a), (&moved, b), (&own, a), (&own, b)].iter().enumerate() {
            run(&w.pool, &format!("INSERT INTO session_tokens (token_hash, session_id, account_id, created_at) \
                VALUES ('h{n}', '{session}', '{account}', now() - interval '3 days' + interval '{n} hours')")).await;
        }
        let day = |hours: f64| format!("now() - interval '{hours} hours'");
        let mut m = 0;
        for (session, model, provider, hours) in [
            (&first, "'fw-a'", Some(a), 26.0), (&first, "'fw-a'", Some(a), 26.1), (&first, "'fw-b'", None, 30.0),
            (&moved, "'fw-a'", Some(a), 50.0), (&moved, "'fw-a'", Some(b), 27.0), (&moved, "NULL", None, 28.0),
            (&plain, "''", None, 29.0), (&own, "'fw-a'", Some(a), 26.0), (&own, "'fw-a'", None, 1.0),
        ] {
            m += 1;
            let provider = provider.map_or_else(|| "NULL".to_owned(), |p| format!("'{p}'"));
            run(&w.pool, &format!("INSERT INTO session_token_usage (session_id, message_id, model, provider_id, \
                input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, created_at) VALUES \
                ('{session}', 'm{m}', {model}, {provider}, {}, {}, {}, {}, {})", 1000 * m, 100 * m, 10_000 * m, 7 * m, day(hours))).await;
        }
        run(&w.pool, "UPDATE sessions SET model = 'fw-a'").await;

        let before = figures(&w, &[a, b]).await;
        assert!(before["accounts"][0]["tokens"].as_i64().unwrap() > 10_000, "{before}");
        assert!(before["windows"]["week"]["input"].as_i64().unwrap() > 10_000, "{before}");
        for id in [&first, &moved, &plain] {
            w.goes(id).await;
            w.hours_pass().await;
        }
        assert_eq!(figures(&w, &[a, b]).await, before);
        assert!(w.exists(&own).await);
        let kept = ids(&w.pool, "SELECT to_jsonb(p)::text FROM purged_usage p").await.join("\n");
        for id in [&first, &moved, &plain] {
            assert!(!kept.contains(id.as_str()), "{kept}");
        }
    })
    .await;
}

/// What a deletion does with the rows of a table that names a session.
enum Way {
    /// Goes with the row of `sessions`.
    Cascade,
    /// Deleted by `purge_session`.
    Deleted,
    /// A row in one of these columns keeps the session.
    Keeps(&'static str),
    /// Keeps it only in some states, else it goes with the row of `sessions`.
    KeepsWhile,
    /// Not touched, for this reason.
    Stays(&'static str),
}

/// A table that names a session and is not in here has not been thought about:
/// decide what a deletion does with it, and write that into `purge_session` or
/// `session_purge_blocker` in a new migration.
const DECIDED: &[(&str, Way)] = &[
    ("archive_index", Way::Keeps("session_id")),
    ("archive_manifest", Way::Keeps("session_id")),
    ("auth_keys", Way::Keeps("session_id")),
    ("bookmarks", Way::Keeps("session_id")),
    ("cctuiverse_links", Way::Keeps("session_id")),
    ("client_messages", Way::Deleted),
    ("client_sessions", Way::Deleted),
    ("cold_holds", Way::Keeps("target_session_id,sender_session_id")),
    ("commands", Way::Cascade),
    ("context_item_revisions", Way::Stays("what the session saved is the user's; an id only")),
    ("context_items", Way::Stays("what the session saved is the user's; an id only")),
    ("context_tool_saves", Way::Deleted),
    ("dispatch_handles", Way::Keeps("session_id")),
    ("dispatch_identities", Way::Keeps("session_id")),
    ("dispatch_pending", Way::Keeps("session_id")),
    ("dispatch_policy_uses", Way::Keeps("session_id")),
    ("dispatch_record_dismissals", Way::Keeps("session_id")),
    ("dispatch_records", Way::Keeps("session_id")),
    ("dispatched_turns", Way::Cascade),
    ("events", Way::Deleted),
    ("execution_stops", Way::Deleted),
    ("gateway_blocks", Way::Deleted),
    ("guard_steps", Way::Cascade),
    ("inbox_events", Way::Keeps("delivered_session_id,parent_session_id")),
    ("inbox_lanes", Way::Keeps("session_id")),
    ("machine_launches", Way::Deleted),
    ("notifications", Way::Cascade),
    ("open_loans", Way::Cascade),
    ("open_prompts", Way::KeepsWhile),
    ("owed_stops", Way::Cascade),
    ("previews", Way::Deleted),
    ("privacy_scan_jobs", Way::Stays("ids of what a person had searched, with masked samples")),
    ("room_messages", Way::Keeps("sender_session_id")),
    ("schedule_proposals", Way::Keeps("session_id")),
    ("scheduled_turns", Way::Keeps("session_id")),
    ("search_chunks", Way::Cascade),
    ("service_token_usage", Way::Stays("the id of a service token, never a session")),
    ("session_account_rebinds", Way::Deleted),
    ("session_attachments", Way::Deleted),
    ("session_auto_archive", Way::Deleted),
    ("session_auto_followup_intents", Way::Deleted),
    ("session_auto_resume", Way::Cascade),
    ("session_blob_links", Way::Cascade),
    ("session_context", Way::Deleted),
    ("session_detach_intents", Way::Deleted),
    ("session_file_links", Way::Cascade),
    ("session_followup_intents", Way::Deleted),
    ("session_followup_ops", Way::Cascade),
    ("session_hook_policies", Way::Deleted),
    ("session_images", Way::Cascade),
    ("session_label_intents", Way::Deleted),
    ("session_labels", Way::Cascade),
    ("session_message_pins", Way::Keeps("session_id")),
    ("session_outcomes", Way::Cascade),
    ("session_overrides", Way::Deleted),
    ("session_profiles", Way::Stays("a preset of the user, no session")),
    ("session_purges", Way::Deleted),
    ("session_reads", Way::Cascade),
    ("session_room_intents", Way::Deleted),
    ("session_rooms", Way::Keeps("session_id")),
    ("session_runs", Way::Deleted),
    ("session_runs_backfill", Way::Stays("a mark of a migration, no session")),
    ("session_short_cache", Way::Deleted),
    ("session_spawn_capabilities", Way::Deleted),
    ("session_spawner_intents", Way::Deleted),
    ("session_timers", Way::KeepsWhile),
    ("session_token_usage", Way::Cascade),
    ("session_tokens", Way::Deleted),
    ("session_transcript", Way::Cascade),
    ("session_usage_totals", Way::Cascade),
    ("session_user_actions", Way::KeepsWhile),
    ("session_viewers", Way::Deleted),
    ("session_voice_notes", Way::Cascade),
    ("session_webhooks", Way::Deleted),
    ("sessions", Way::Deleted),
    ("spawn_tree_grants", Way::Keeps("root_id,parent_id,child_id")),
    ("storage_lifecycle_originals", Way::Deleted),
    ("stream_events", Way::Cascade),
    ("usage_notice_steps", Way::Cascade),
    ("voice_handovers", Way::Keeps("session_id")),
];

#[tokio::test]
async fn every_table_that_names_a_session_is_decided() {
    isolated("purge_decided", |w| async move {
        let named = ids(
            &w.pool,
            "SELECT DISTINCT c.table_name::text FROM information_schema.columns c \
            JOIN pg_tables t ON t.schemaname = 'public' AND t.tablename = c.table_name \
            WHERE c.table_schema = 'public' AND (c.table_name ~ 'session|spawn' \
              OR c.column_name ~ 'session|spawn_key|local_id') ORDER BY 1",
        )
        .await;
        // These name one in a column that is only a name.
        let elsewhere = ["machines", "purged_usage"];
        let named: BTreeSet<&str> =
            named.iter().map(String::as_str).filter(|t| !elsewhere.contains(t)).collect();
        let decided: BTreeSet<&str> = DECIDED.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            named.difference(&decided).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "nobody decided"
        );
        assert_eq!(
            decided.difference(&named).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "not there any more"
        );
        let cascading: BTreeSet<String> = ids(
            &w.pool,
            "SELECT DISTINCT conrelid::regclass::text FROM pg_constraint \
            WHERE contype = 'f' AND confrelid = 'sessions'::regclass AND confdeltype = 'c'",
        )
        .await
        .into_iter()
        .collect();
        for (table, way) in DECIDED {
            if matches!(way, Way::Cascade | Way::KeepsWhile) {
                assert!(cascading.contains(*table), "{table} does not go with its session");
            }
            if let Way::Stays(why) = way {
                assert!(!why.is_empty() && !cascading.contains(*table), "{table}");
            }
        }
    })
    .await;
}

/// Every row there is, by table: its text once per row.
async fn rows(pool: &PgPool) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for table in
        ids(pool, "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' ORDER BY 1")
            .await
    {
        let sql = format!("SELECT to_jsonb(t)::text FROM {table} t ORDER BY 1");
        out.insert(table, ids(pool, &sql).await);
    }
    out
}

/// One row in `table` with `given`, and something of the right type in every
/// other column that needs a value. Neither keys nor triggers are asked.
async fn fill(pool: &PgPool, table: &str, given: &[(&str, &str)]) {
    let columns: Vec<(String, String, bool, bool)> = sqlx::query_as(
        "SELECT attname::text, format_type(atttypid, NULL), attnotnull, atthasdef FROM pg_attribute \
          WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped AND attgenerated = '' \
            AND attidentity <> 'a'",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap();
    let checks: String = ids(
        pool,
        &format!(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
        WHERE contype = 'c' AND conrelid = '{table}'::regclass"
        ),
    )
    .await
    .join("\n");
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (name, kind, required, default) in &columns {
        let value = if let Some((_, value)) = given.iter().find(|(n, _)| n == name) {
            if kind == "text[]" { format!("ARRAY['{value}']") } else { format!("'{value}'") }
        } else if !required || *default {
            continue;
        } else {
            // The first value a check on this column names.
            let allowed = checks
                .lines()
                .find(|c| c.contains(&format!("({name} = ANY")))
                .and_then(|c| c.split('\'').nth(1));
            match (kind.as_str(), allowed) {
                (_, Some(word)) => format!("'{word}'"),
                ("text", _) => format!("'x-{}'", Uuid::new_v4()),
                ("uuid", _) => "gen_random_uuid()".to_owned(),
                ("jsonb", _) => "'{}'".to_owned(),
                ("bytea", _) => "decode(repeat('ab', 32), 'hex')".to_owned(),
                ("boolean", _) => "FALSE".to_owned(),
                ("timestamp with time zone", _) => "now() - interval '3 days'".to_owned(),
                (array, _) if array.ends_with("[]") => "'{}'".to_owned(),
                _ => "1".to_owned(),
            }
        };
        names.push(name.as_str());
        values.push(value);
    }
    let insert = format!(
        "BEGIN; SET LOCAL session_replication_role = replica; INSERT INTO {table} ({}) VALUES ({}) ON CONFLICT DO NOTHING; COMMIT",
        names.join(", "),
        values.join(", ")
    );
    run(pool, &insert).await;
}

/// On a database where every table that can name a session names this one and
/// one beside it.
#[tokio::test]
async fn only_the_rows_of_the_session_go_from_a_full_database() {
    isolated("purge_all_tables", |mut w| async move {
        let key = w.purging(true).await;
        let id = w.quiet(&key).await;
        let beside = w.others().await;
        w.age(&beside).await;
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT c.table_name::text, c.column_name::text FROM information_schema.columns c \
              WHERE c.table_schema = 'public' AND c.data_type = 'text' \
                AND (c.column_name ~ 'session_id|spawn_key|session_key' OR c.table_name = 'spawn_tree_grants' AND c.column_name ~ '_id')",
        )
        .fetch_all(&w.pool)
        .await
        .unwrap();
        let has: BTreeSet<(&str, String)> = ["sessions", "client_sessions", "client_messages", "session_purges"]
            .into_iter().flat_map(|t| [(t, id.clone()), (t, beside.clone())]).collect();
        let mut filled = BTreeSet::new();
        for (table, column) in &columns {
            let Some((name, way)) = DECIDED.iter().find(|(t, _)| t == table) else { continue };
            let ours = match way {
                Way::Cascade | Way::Deleted => true,
                Way::Keeps(_) | Way::KeepsWhile | Way::Stays(_) => false,
            };
            let source = *name == "session_followup_ops" && column != "source_session_id"
                || *name == "session_followup_intents" && column != "spawn_key";
            for session in [&id, &beside] {
                if has.contains(&(*name, session.clone())) || source || session == &id && !ours {
                    continue;
                }
                let mut given = vec![(column.as_str(), session.as_str())];
                let done = "2026-01-01";
                if *name == "session_followup_ops" {
                    given.push(("settled_at", done));
                }
                fill(&w.pool, table, &given).await;
                filled.insert(*name);
            }
        }
        assert!(filled.len() > 60, "{filled:?}");
        // Notes that are over keep nothing.
        for table in ["session_timers", "session_user_actions"] {
            fill(&w.pool, table, &[("session_id", &id)]).await;
        }
        run(&w.pool, "UPDATE session_user_actions SET status = 'done'").await;
        w.age(&id).await;
        run(&w.pool, "UPDATE commands SET issued_at = now() - interval '3 days'; UPDATE sessions SET last_keepalive_at = NULL").await;

        w.sweep().await;
        let command = *w.told().await.get(&id).unwrap_or_else(|| panic!("due"));
        w.answers(&id, command, DONE).await;
        let before = rows(&w.pool).await;
        w.sweep().await;
        assert!(!w.exists(&id).await, "{:?}", blocker(&w.pool, &id).await);
        let after = rows(&w.pool).await;

        let mut gone = BTreeSet::new();
        for (table, had) in &before {
            let has = &after[table];
            let (lost, new): (Vec<_>, Vec<_>) = (
                had.iter().filter(|r| !has.contains(r)).collect(),
                has.iter().filter(|r| !had.contains(r)).collect(),
            );
            if !lost.is_empty() {
                gone.insert(table.as_str());
            }
            match table.as_str() {
                "purged_usage" => assert!(lost.is_empty() && !new.is_empty()),
                "events" => assert_eq!(new.len(), 1, "{new:?}"),
                _ => assert!(new.is_empty(), "{table} has gained {new:?}"),
            }
            for row in lost {
                assert!(row.contains(&id) && !row.contains(&beside), "{table} has lost {row}");
            }
            if !matches!(table.as_str(), "events" | "privacy_scan_jobs") {
                assert!(!has.iter().any(|r| r.contains(&id)), "{table} still names it: {has:?}");
            }
        }
        let decided: BTreeSet<&str> = DECIDED.iter()
            .filter(|(t, way)| matches!(way, Way::Cascade | Way::Deleted) || matches!(*t, "session_timers" | "session_user_actions"))
            .map(|(t, _)| *t)
            .collect();
        assert_eq!(gone, decided);
    })
    .await;
}

#[tokio::test]
async fn a_follow_up_the_server_made_goes_like_its_source() {
    isolated("purge_follow_up", |mut w| async move {
        let key = w.purging(true).await;
        let source = w.quiet(&key).await;
        let path = format!("/api/v1/sessions/{source}/message");
        assert_eq!(w.call(&key.token, Method::POST, &path, Some(json!({ "content": "go on" }))).await.0, StatusCode::ACCEPTED);
        let command = Uuid::new_v4();
        run(&w.pool, &format!("INSERT INTO session_followup_ops (id, source_session_id, idempotency_key, reason, instruction, \
            archive_source, command_id, state, settled_at) VALUES (gen_random_uuid(), '{source}', 'k', 'manual', 'go on', \
            FALSE, '{command}', 'registered', now())")).await;
        let next = Uuid::new_v4().to_string();
        cctui_server_kernel::store::client_keys::follow(&w.pool, &next, command, w.machine).await;
        w.registers(&next, None).await;
        run(&w.pool, &format!("UPDATE session_followup_ops SET target_session_id = '{next}'")).await;
        w.turn(&next, "user", "<cctui-previous-conversation session=\"x\">\nhello\n</cctui-previous-conversation>\n\ngo on").await;
        w.turn(&next, "assistant", "yes").await;
        w.age(&next).await;
        w.age(&source).await;
        w.told().await;
        w.goes(&next).await;
        w.goes(&source).await;
    })
    .await;
}
