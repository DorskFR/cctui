//! Localhost HTTP server exposing the workflow guard over axum.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::dialect::{DIALECT_HEADER, Dialect};
use crate::engine::WorkflowEngine;
use crate::exec::why::{WhyRing, render};

type Engine = Arc<WorkflowEngine>;

/// Build the axum router for the guard daemon.
pub fn router(engine: Engine) -> Router {
    router_with_why(engine, Arc::default())
}

/// [`router`], with `GET /why` serving the exec notifier's recent denials.
pub fn router_with_why(engine: Engine, why: Arc<WhyRing>) -> Router {
    Router::new()
        .route("/state", get(get_state).post(post_state))
        .route("/health", get(health))
        .route("/check", post(check))
        .route("/calls", get(get_calls))
        .route("/transition", post(transition))
        .with_state(Arc::clone(&engine))
        .merge(Router::new().route("/why", get(get_why)).with_state((engine, why)))
}

async fn get_why(State((engine, why)): State<(Engine, Arc<WhyRing>)>) -> impl IntoResponse {
    let header =
        tokio::task::spawn_blocking(move || engine.why_header()).await.unwrap_or_else(|e| {
            tracing::error!("guard why task failed: {e}");
            String::new()
        });
    ([("Content-Type", "text/plain; charset=utf-8")], render(&header, &why.recent()))
}

async fn health() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

/// Which harnesses ask the guard, what was refused, and the lists that refused it.
async fn get_calls(State(engine): State<Engine>) -> impl IntoResponse {
    Json(engine.calls())
}

async fn get_state(State(engine): State<Engine>) -> impl IntoResponse {
    let state = tokio::task::spawn_blocking(move || engine.get_state()).await.unwrap_or_else(|e| {
        tracing::error!("guard state task failed: {e}");
        json!({ "error": "internal guard error" })
    });
    Json(state)
}

/// `SessionStart`/compact hook — returns context text for re-injection. Always
/// carries the authoritative step prompt body so a long or compacted session
/// re-anchors on trusted instructions rather than its own drifting summary
/// summary; the compact-context directive is included only for steps that
/// opt in via `[compact]`.
async fn post_state(State(engine): State<Engine>) -> impl IntoResponse {
    let body = tokio::task::spawn_blocking(move || {
        let state = engine.get_state();
        let step_num = state.get("step").and_then(Value::as_i64).unwrap_or(0);
        let allowed = state.get("allowed").and_then(Value::as_str).unwrap_or("").to_owned();
        let disallowed = state.get("disallowed").and_then(Value::as_str).unwrap_or("").to_owned();
        let reinject = u32::try_from(step_num).map(|n| engine.reinjection(n)).unwrap_or_default();
        format!(
            "{reinject}\n\n\
             Allowed: {allowed}\n\
             Disallowed: {disallowed}\n\
             To transition steps: curl -s -X POST http://127.0.0.1:9999/transition \
             -H \"Content-Type: application/json\" -d '{{\"step\": N}}'\n\
             To check current state: curl -s http://127.0.0.1:9999/state"
        )
    })
    .await
    .unwrap_or_else(|e| {
        tracing::error!("guard state task failed: {e}");
        String::new()
    });
    ([("Content-Type", "text/plain")], body)
}

/// Pre-tool check, answered in the caller's dialect.
///
/// `?mode=watch` comes from a harness that will run the call in any case.
/// The dialect is named by `?dialect=` or the `X-Guard-Dialect` header; with
/// neither it is Claude Code's, which is what deployed hooks expect. The body
/// is parsed by hand so an unreadable request still yields a deny in that
/// dialect instead of an extractor rejection.
async fn check(
    State(engine): State<Engine>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let dialect = Dialect::resolve(
        query.get("dialect").map(String::as_str),
        headers.get(DIALECT_HEADER).and_then(|v| v.to_str().ok()),
    );
    let watched = query.get("mode").is_some_and(|mode| mode == "watch");
    engine.tally().asked(dialect, watched);
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return Json(dialect.fail_closed("malformed /check body — failing closed"));
    };
    let tool = data.get("tool_name").and_then(Value::as_str).unwrap_or("").to_owned();
    let tool_input = data.get("tool_input").cloned().unwrap_or_else(|| json!({}));
    let from = data.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    let judge = move || engine.judge(from.as_deref(), &tool, &tool_input, watched);
    let decision = tokio::task::spawn_blocking(judge).await.map_or_else(
        |e| {
            tracing::error!("guard check task failed: {e}");
            dialect.fail_closed("internal guard error (check task failed) — failing closed")
        },
        |verdict| dialect.render(&verdict),
    );
    Json(decision)
}

async fn transition(State(engine): State<Engine>, Json(data): Json<Value>) -> impl IntoResponse {
    let target = data.get("step").cloned().unwrap_or_else(|| json!(""));
    let result =
        tokio::task::spawn_blocking(move || engine.transition(&target)).await.unwrap_or_else(|e| {
            tracing::error!("guard transition task failed: {e}");
            json!({
                "ok": false,
                "error": "internal guard error (transition task failed) — failing closed",
            })
        });
    Json(result)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::*;
    use crate::exec::why::{Denial, fetch};

    /// A harness may name a file from its own folder, and Codex names them in a patch.
    #[tokio::test]
    async fn a_forbidden_file_is_found_from_the_folder_of_the_call() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let key = root.join("secret/key").to_string_lossy().into_owned();
        let text = format!("# Step 1\n[disallowed]: {key}\n");
        let engine = Arc::new(WorkflowEngine::new(
            crate::ir::Workflow::compile(&text).unwrap().into_steps(),
            HashMap::new(),
            dir.path().join("state"),
            dir.path().join("none/policy.json"),
            vec![],
            dir.path().to_path_buf(),
            None,
            false,
        ));
        let folder = root.join("repo").to_string_lossy().into_owned();
        let patch =
            |line: &str| json!({ "command": format!("*** Begin Patch\n{line}\n*** End Patch\n") });
        let file = |path: &str| json!({ "file_path": path });
        let mut wrong = Vec::new();
        for (tool, input, runs) in [
            ("Write", file("../secret/key"), false),
            ("Write", file("../secret/other"), true),
            ("apply_patch", patch("*** Update File: ../secret/key"), false),
            ("apply_patch", patch(&format!("*** Delete File: {key}")), false),
            ("apply_patch", patch("*** Update File: a\n*** Move to: ../secret/key"), false),
            ("apply_patch", patch("*** Add File: b\n+x\n*** Add File: ../secret/key"), false),
            ("apply_patch", patch("*** Add File: b\n+*** Add File: ../secret/key"), true),
            ("apply_patch", patch("*** Update File: key"), true),
            ("apply_patch", json!({ "patchText": "*** Delete File: ../secret/key" }), false),
            ("apply_patch", json!({ "patchText": "*** Delete File: key" }), true),
            ("apply_patch", patch("--- a/key\n+++ b/key"), false),
            ("apply_patch", json!({ "diff": "*** Update File: key" }), false),
            ("apply_patch", json!({}), false),
        ] {
            let body = json!({ "tool_name": tool, "tool_input": input, "cwd": folder });
            let query = HashMap::from([("dialect".to_owned(), "codex".to_owned())]);
            let asked = Bytes::from(body.to_string());
            let answer = check(State(engine.clone()), Query(query), HeaderMap::new(), asked).await;
            let answer = axum::body::to_bytes(answer.into_response().into_body(), 4096).await;
            let answer: Value = serde_json::from_slice(&answer.unwrap()).unwrap();
            if (answer["decision"] == "allow") != runs {
                wrong.push(format!("{body} -> {answer}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_patch_without_a_readable_file_runs_where_no_path_is_forbidden() {
        let call = json!({ "diff": "*** Update File: key" });
        let forbids = |kw: &str| [kw.to_owned()];
        assert!(crate::rules::check_rules("apply_patch", &call, &[], &[]).0);
        assert!(crate::rules::check_rules("apply_patch", &call, &[], &forbids("git push")).0);
    }

    #[tokio::test]
    async fn why_route_serves_recent_exec_denials() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Arc::new(WorkflowEngine::new(
            BTreeMap::new(),
            HashMap::new(),
            dir.path().join("state"),
            dir.path().join("policy.json"),
            vec![],
            dir.path().to_path_buf(),
            None,
            false,
        ));
        let why = Arc::new(WhyRing::default());
        why.push(Denial {
            pid: 42,
            command: "git push".into(),
            reason: "[Step 1] 'git push' is disallowed in this step".into(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, router_with_why(engine, why)).await });
        let body = tokio::task::spawn_blocking(move || fetch(&addr)).await.unwrap().unwrap();
        assert_eq!(
            body,
            "no active step: every exec is allowed\ndenied `git push` (pid 42) — [Step 1] 'git \
             push' is disallowed in this step\n"
        );
    }
}
