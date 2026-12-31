//! Presets and webhooks start sessions for weeks, so only a person writes them:
//! an agent can read the key of the machine it runs on.

use axum::http::{Method, StatusCode};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::key_authority::Grant;
use cctui_server_sessions::presets::test_support::seed_owner;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::enroll_authority::{USER, call, cleanup, key, set_ceiling, state};

struct World {
    pool: PgPool,
    state: crate::state::AppState,
    user: Uuid,
    machine: Uuid,
    dispatcher: Uuid,
    preset: Uuid,
    draft: String,
}

impl World {
    async fn new(name: &str) -> Option<Self> {
        let (pool, state) = state(name).await?;
        let owner = seed_owner(&pool, "by-a-person").await;
        set_ceiling(&pool, owner.user, &USER).await;
        let preset = sqlx::query_scalar(
            "INSERT INTO presets (user_id, name, prompt, machine_id, working_dir, adapter_id) \
             VALUES ($1, 'nightly', 'triage', $2, '/w', 'claude-code') RETURNING id",
        )
        .bind(owner.user)
        .bind(owner.machine)
        .fetch_one(&pool)
        .await
        .unwrap();
        let draft = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/w', 'draft')",
        )
        .bind(&draft)
        .bind(owner.machine)
        .bind(owner.user)
        .execute(&pool)
        .await
        .unwrap();
        let (user, machine, dispatcher) = (owner.user, owner.machine, owner.dispatcher);
        Some(Self { pool, state, user, machine, dispatcher, preset, draft })
    }

    /// A key of `kind` with every scope a person's has.
    async fn token(&self, kind: &str) -> String {
        if kind == "person" {
            return key(&self.pool, self.user, &USER, None).await.token;
        }
        let token = user_token(&mint_secret());
        let new = NewKey {
            user_id: self.user,
            key_hash: &sha256_hex(&token),
            key_preview: None,
            label: Some(if kind == "plugin" { "plugin:tonbo" } else { kind }),
            kind: if kind == "worker" { "ephemeral" } else { kind },
            machine_id: (kind == "machine").then_some(self.machine),
            dispatcher_id: (kind == "dispatcher").then_some(self.dispatcher),
            session_id: None,
            passkey_id: None,
        };
        let ends = chrono::Utc::now() + chrono::Duration::hours(1);
        let id = register_key(
            &self.pool,
            new,
            Grant::fixture([Scope::Read, Scope::Spawn, Scope::Dispatch], Some(ends)),
        )
        .await
        .unwrap();
        if kind == "client" {
            sqlx::query(
                "WITH p AS (INSERT INTO session_profiles (user_id, name) VALUES ($1, 'p') RETURNING id) \
                 INSERT INTO client_keys (key_id, profile_id, machine_id, working_dir) \
                 SELECT $2, id, $3, '/w' FROM p",
            )
            .bind(self.user)
            .bind(id)
            .bind(self.machine)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        token
    }

    fn writes(&self) -> Vec<(Method, String)> {
        let (preset, hook) = (self.preset, Uuid::new_v4());
        vec![
            (Method::POST, "/presets".into()),
            (Method::PUT, format!("/presets/{preset}")),
            (Method::PUT, format!("/presets/{preset}/attachments")),
            (Method::DELETE, format!("/presets/{preset}")),
            (Method::POST, format!("/sessions/{}/schedule-repeat", self.draft)),
            (Method::POST, "/webhooks".into()),
            (Method::PUT, format!("/webhooks/{hook}")),
            (Method::DELETE, format!("/webhooks/{hook}")),
            (Method::POST, format!("/webhooks/{hook}/secret")),
        ]
    }

    async fn refuses(&self, kind: &str) {
        let token = self.token(kind).await;
        let mut open = Vec::new();
        for (method, uri) in self.writes() {
            let body = Some(json!({}));
            let (code, said) = call(&self.state, &token, method.clone(), &uri, body).await;
            let why = said["error"].as_str().unwrap_or_default();
            if code != StatusCode::FORBIDDEN || !why.contains("CctuiSchedule") {
                open.push(format!("{method} {uri}: {code} {why}"));
            }
        }
        assert!(open.is_empty(), "{kind}: {open:#?}");
        let list = call(&self.state, &token, Method::GET, "/presets", None).await;
        assert_eq!((list.0, list.1.as_array().map(Vec::len)), (StatusCode::OK, Some(1)), "{kind}");
    }

    async fn runs(&self, kind: &str) {
        let token = self.token(kind).await;
        let uri = format!("/presets/{}/run", self.preset);
        let (code, said) = call(&self.state, &token, Method::POST, &uri, None).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{kind}: {said}");
    }

    async fn runs_in(&self, mode: Option<&str>) {
        sqlx::query("UPDATE presets SET permission_mode = $2 WHERE id = $1")
            .bind(self.preset)
            .bind(mode)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn event(&self, token: &str, event: Value) -> (StatusCode, String) {
        let body = Some(event);
        let (code, said) = call(&self.state, token, Method::POST, "/inbox/events", body).await;
        (code, said.to_string())
    }
}

#[tokio::test]
async fn a_person_writes_schedules_and_webhooks() {
    let Some(w) = World::new("schedules_person").await else { return };
    let token = w.token("person").await;
    for (method, uri) in w.writes() {
        let (code, said) = call(&w.state, &token, method.clone(), &uri, Some(json!({}))).await;
        assert_ne!(code, StatusCode::FORBIDDEN, "{method} {uri}: {said}");
    }
    let gone = call(&w.state, &token, Method::GET, "/presets", None).await.1;
    assert_eq!(gone, json!([]), "the delete went through");
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn a_machine_key_reads_and_runs_schedules_but_writes_none() {
    let Some(w) = World::new("schedules_machine").await else { return };
    w.refuses("machine").await;
    w.runs_in(Some("ask")).await;
    w.runs("machine").await;
    cleanup(&w.pool, &[w.user]).await;
}

/// A preset without a mode takes a default that may be freer.
#[tokio::test]
async fn a_machine_key_runs_no_schedule_that_is_freer_than_ask() {
    let Some(w) = World::new("schedules_machine_freer").await else { return };
    let token = w.token("machine").await;
    let run = format!("/presets/{}/run", w.preset);
    let event = json!({ "preset": w.preset, "source": "timer", "body": "now do this" });
    for mode in [None, Some("auto"), Some("yolo")] {
        w.runs_in(mode).await;
        let (code, said) = call(&w.state, &token, Method::POST, &run, None).await;
        let by_event = w.event(&token, event.clone()).await;
        for (code, said) in [(code, said.to_string()), by_event] {
            assert!(code == StatusCode::FORBIDDEN && said.contains("ask mode"), "{mode:?}: {said}");
        }
    }
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM inbox_events WHERE user_id = $1")
        .bind(w.user)
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
    w.runs_in(Some("ask")).await;
    let (code, said) = w.event(&token, event.clone()).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{said}");
    w.runs_in(Some("yolo")).await;
    let (code, said) = w.event(&w.token("dispatcher").await, event).await;
    assert_eq!(code, StatusCode::ACCEPTED, "a dispatcher's key as before: {said}");
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn only_a_persons_key_sends_an_event_as_a_person() {
    let Some(w) = World::new("events_as_a_person").await else { return };
    let from = |source: &str| -> Value {
        json!({ "session_id": w.draft, "source": source, "source_id": "e-1", "body": "go on" })
    };
    for kind in ["person", "machine", "dispatcher"] {
        let token = w.token(kind).await;
        for source in ["human", "approval"] {
            let (code, said) = w.event(&token, from(source)).await;
            if kind == "person" {
                assert_eq!(code, StatusCode::ACCEPTED, "{source}: {said}");
            } else {
                assert_eq!(code, StatusCode::FORBIDDEN, "{kind} {source}: {said}");
                assert!(said.contains("a person's key"), "{kind} {source}: {said}");
            }
        }
        let (code, said) = w.event(&token, from("webhook")).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{kind} under its own name: {said}");
    }
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn a_dispatcher_key_reads_and_runs_schedules_but_writes_none() {
    let Some(w) = World::new("schedules_dispatcher").await else { return };
    w.refuses("dispatcher").await;
    w.runs("dispatcher").await;
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn a_worker_key_writes_no_schedules() {
    let Some(w) = World::new("schedules_worker").await else { return };
    w.refuses("worker").await;
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn a_plugin_key_writes_no_schedules() {
    let Some(w) = World::new("schedules_plugin").await else { return };
    w.refuses("plugin").await;
    cleanup(&w.pool, &[w.user]).await;
}

#[tokio::test]
async fn a_client_key_writes_no_schedules() {
    let Some(w) = World::new("schedules_client").await else { return };
    w.refuses("client").await;
    cleanup(&w.pool, &[w.user]).await;
}
