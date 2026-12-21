use std::collections::BTreeSet;

use axum::Extension;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{ListParams, list_sessions};
use crate::state::AppState;
use cctui_server_kernel::auth::{AuthContext, Scope};

async fn owner_with_machine(pool: &sqlx::PgPool) -> (Uuid, Uuid) {
    let (user, machine) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(user)
        .bind(format!("u-{user}"))
        .bind(format!("k-{user}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
        .bind(machine)
        .bind(user)
        .bind(format!("m-{machine}"))
        .bind(format!("mk-{machine}"))
        .execute(pool)
        .await
        .unwrap();
    (user, machine)
}

async fn session(pool: &sqlx::PgPool, owner: Uuid, machine: Uuid, adapter: &str) -> String {
    let id = format!("preview-{adapter}-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
                               adapter_id) \
         VALUES ($1, $2, $2, $3, '/w', 'active', $4)",
    )
    .bind(&id)
    .bind(machine)
    .bind(owner)
    .bind(adapter)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Rows land one second apart, oldest first, so the newest is unambiguous.
async fn messages(pool: &sqlx::PgPool, sid: &str, payloads: &[Value]) {
    let n = i32::try_from(payloads.len()).unwrap();
    for (i, payload) in (0..n).zip(payloads) {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
             VALUES ($1, 'message', $2, now() - make_interval(secs => $3))",
        )
        .bind(sid)
        .bind(payload)
        .bind(f64::from(n - i))
        .execute(pool)
        .await
        .unwrap();
    }
}

async fn previews(state: &AppState, owner: Uuid) -> Value {
    let ctx = AuthContext {
        user_id: owner,
        key_id: Uuid::new_v4(),
        machine_id: None,
        scopes: BTreeSet::from([Scope::Read]),
        expires_at: None,
    };
    let response = list_sessions(
        State(state.clone()),
        Extension(ctx),
        None,
        Query(ListParams { include_archived: false }),
        HeaderMap::new(),
    )
    .await
    .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

fn preview_of<'a>(list: &'a Value, sid: &str) -> Option<&'a str> {
    list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == sid)
        .unwrap_or_else(|| panic!("{sid} missing from the list"))["last_message_text"]
        .as_str()
}

fn notice(method: &str, role: Option<&str>) -> Value {
    let mut payload = json!({
        "type": "codexNotice", "level": "info", "method": method, "text": method, "params": {},
    });
    if let Some(role) = role {
        payload["role"] = json!(role);
    }
    payload
}

#[tokio::test]
async fn codex_notice_after_a_message_does_not_become_the_list_preview() {
    let test = "codex_notice_after_a_message_does_not_become_the_list_preview";
    let Some(url) = cctui_server_kernel::test_support::db_url(test) else {
        return;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (owner, machine) = owner_with_machine(&pool).await;

    let legacy = session(&pool, owner, machine, "codex").await;
    messages(
        &pool,
        &legacy,
        &[
            json!({"id": "c1", "type": "agentMessage", "text": "the codex reply"}),
            notice("hook/started", None),
            notice("hook/completed", None),
        ],
    )
    .await;

    let tagged = session(&pool, owner, machine, "codex").await;
    messages(
        &pool,
        &tagged,
        &[
            json!({"id": "c2", "type": "agentMessage", "text": "tagged reply"}),
            notice("hook/started", Some("system_marker")),
        ],
    )
    .await;

    let claude = session(&pool, owner, machine, "claude-code").await;
    messages(
        &pool,
        &claude,
        &[
            json!({"role": "assistant", "text": "claude reply"}),
            json!({"role": "system_marker", "marker": "permission-mode", "text": "mode: normal"}),
        ],
    )
    .await;

    let list = previews(&state, owner).await;
    assert_eq!(preview_of(&list, &legacy), Some("the codex reply"), "role-less notice rows");
    assert_eq!(preview_of(&list, &tagged), Some("tagged reply"), "system_marker notice rows");
    assert_eq!(preview_of(&list, &claude), Some("claude reply"), "claude previews unchanged");

    for sid in [&legacy, &tagged, &claude] {
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(sid).execute(&pool).await.unwrap();
    }
}
