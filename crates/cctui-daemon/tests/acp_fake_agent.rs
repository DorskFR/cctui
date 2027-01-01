//! End-to-end scenarios for the ACP adapter against a fake stdio ACP agent.
//!
//! `harness = false`: this binary is both the test runner and, when
//! `FAKE_ACP_AGENT` is set in its environment, the agent itself. The adapter
//! spawns `current_exe()` as the agent, so nothing extra ships or installs.
//!
//! The fake speaks the ACP v1 wire directly (newline JSON-RPC), scripted by
//! the JSON in `FAKE_ACP_SCRIPT`, and can stream every update variant,
//! request a permission, stall, refuse to start without a login, and leave a
//! grandchild behind to prove the kill reaches the whole process group.
//!
//! A re-attached agent gets no spawn env (env is never persisted), so a row
//! can carry the role and script in argv instead: `--fake-acp-agent
//! --script <json>`.
//!
//! `cargo test -p cctui-daemon --test acp_fake_agent -- --ignored` runs the
//! real-agent probes against `opencode acp` instead.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use cctui_daemon::adapter_runtime::{Adapter, AdapterCtx};
use cctui_daemon::adapters::acp::AcpAdapter;
use cctui_daemon::adapters::acp::modes::{GEMINI_STYLE, ModeTable};
use cctui_daemon::adapters::acp::persist::SessionStore;
use cctui_daemon::adapters::acp::rows::AgentRow;
use cctui_daemon::client::ServerClient;
use cctui_proto::adapter::{
    AdapterCommand, AdapterEvent, AdapterId, EndReason, PermissionMode, SessionSpec,
};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const AGENT_ENV: &str = "FAKE_ACP_AGENT";
const AGENT_ARG: &str = "--fake-acp-agent";
const SCRIPT_ARG: &str = "--script";
const SCRIPT_ENV: &str = "FAKE_ACP_SCRIPT";
const SPAWN: Uuid = Uuid::from_u128(0x51);
const REPLY: Uuid = Uuid::from_u128(0x52);
const INTERRUPT: Uuid = Uuid::from_u128(0x53);
const DIAGNOSE: Uuid = Uuid::from_u128(0x54);
const MACHINE_KEY: &str = "test-machine-key";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "mcp-agent") {
        let flag = |name: &str| args.iter().skip_while(|a| *a != name).nth(1).cloned();
        let (Some(session), Some(sock)) = (flag("--session"), flag("--sock")) else {
            std::process::exit(2);
        };
        cctui_daemon::mcp::run(&session, std::path::Path::new(&sock)).unwrap();
        return;
    }
    if std::env::var_os(AGENT_ENV).is_some() || args.iter().any(|a| a == AGENT_ARG) {
        fake_agent::main();
        return;
    }
    if args.iter().any(|a| a == "--list") {
        for (name, _) in scenarios::ALL {
            println!("{name}: test");
        }
        return;
    }
    let runtime_dir = isolate_runtime_dir();
    let ignored = args.iter().any(|a| a == "--ignored" || a == "--include-ignored");
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let failures = rt.block_on(async {
        let mut failures = 0;
        if ignored {
            report(
                "real_opencode_agent_prompts_reports_usage_and_ends_its_turn",
                real_agent::run().await,
                &mut failures,
            );
            report(
                "real_opencode_agent_resumes_in_a_fresh_process_after_a_reexec",
                real_agent::resume().await,
                &mut failures,
            );
        } else {
            for (name, run) in scenarios::ALL {
                if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
                    continue;
                }
                let outcome = tokio::time::timeout(Duration::from_secs(90), run())
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out after 90s")));
                report(name, outcome, &mut failures);
            }
        }
        failures
    });
    drop(runtime_dir);
    if failures > 0 {
        eprintln!("\n{failures} scenario(s) failed");
        std::process::exit(1);
    }
    println!("\nall acp scenarios passed");
}

/// The `CctuiAgent` socket lives in the runtime dir; a scenario serving it
/// must never bind over the socket of a daemon running on this machine.
#[allow(unsafe_code)]
fn isolate_runtime_dir() -> tempfile::TempDir {
    let dir = tempfile::Builder::new().prefix("cctui-acp-test-").tempdir().unwrap();
    // SAFETY: called from `main` before the runtime or any other thread exists.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", dir.path()) };
    dir
}

fn report(name: &str, outcome: anyhow::Result<()>, failures: &mut u32) {
    match outcome {
        Ok(()) => println!("test {name} ... ok"),
        Err(err) => {
            *failures += 1;
            println!("test {name} ... FAILED\n    {err:#}");
        }
    }
}

// ---------------------------------------------------------------------------
// The fake agent
// ---------------------------------------------------------------------------

mod fake_agent {
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::mpsc;

    use super::{SCRIPT_ARG, SCRIPT_ENV};

    #[derive(Clone)]
    struct Script(Value);

    impl Script {
        fn get(&self, key: &str) -> Option<&Value> {
            self.0.get(key).filter(|v| !v.is_null())
        }
        fn flag(&self, key: &str) -> bool {
            self.get(key).and_then(Value::as_bool) == Some(true)
        }
        fn turn(&self) -> String {
            self.get("turn").and_then(Value::as_str).unwrap_or("full").to_owned()
        }
    }

    enum Inbound {
        Line(String),
        Eof,
    }

    pub fn main() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(run());
    }

    async fn run() {
        let from_argv = std::env::args().skip_while(|a| a != SCRIPT_ARG).nth(1);
        let script = Script(
            std::env::var(SCRIPT_ENV)
                .ok()
                .or(from_argv)
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(Value::Object(serde_json::Map::new())),
        );
        eprintln!("fake-acp: starting");
        let (tx, mut rx) = mpsc::unbounded_channel::<Inbound>();
        tokio::spawn(async move {
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            loop {
                let Ok(Some(line)) = lines.next_line().await else {
                    let _ = tx.send(Inbound::Eof);
                    return;
                };
                if tx.send(Inbound::Line(line)).is_err() {
                    return;
                }
            }
        });
        let mut agent = Agent {
            relay: None,
            script,
            out: tokio::io::stdout(),
            next_id: 1000,
            message_id: String::new(),
            pending_prompt: None,
            pending_permission: None,
            config_options: Vec::new(),
            current_mode: None,
        };
        agent.config_options = agent
            .script
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        agent.current_mode = agent
            .script
            .get("modes")
            .and_then(|m| m.get("currentModeId"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(path) = agent.script.get("orphanPidFile").and_then(Value::as_str) {
            // Left running on purpose: the kill must reach it through the process
            // group, which the scenario checks by pid.
            let child = tokio::process::Command::new("sleep").arg("300").spawn().expect("sleep");
            std::fs::write(path, child.id().expect("pid").to_string()).unwrap();
            std::mem::forget(child);
        }
        while let Some(inbound) = rx.recv().await {
            match inbound {
                Inbound::Eof => {
                    eprintln!("fake-acp: stdin closed");
                    return;
                }
                Inbound::Line(line) => {
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                    if !agent.on_message(&msg).await {
                        return;
                    }
                }
            }
        }
    }

    struct Relay {
        stdin: tokio::process::ChildStdin,
        lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        _child: tokio::process::Child,
        next_id: u64,
    }

    impl Relay {
        /// Start the stdio MCP server the client declared, as a real agent does
        /// when it opens the session.
        async fn launch(server: &Value) -> Option<Self> {
            let args: Vec<&str> =
                server["args"].as_array()?.iter().filter_map(Value::as_str).collect();
            let mut child = tokio::process::Command::new(server["command"].as_str()?)
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .ok()?;
            let stdin = child.stdin.take()?;
            let lines = BufReader::new(child.stdout.take()?).lines();
            let mut relay = Self { stdin, lines, _child: child, next_id: 1 };
            relay
                .call("initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {} }))
                .await?;
            relay.write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
            Some(relay)
        }

        async fn write(&mut self, msg: Value) {
            let mut line = msg.to_string();
            line.push('\n');
            let _ = self.stdin.write_all(line.as_bytes()).await;
            let _ = self.stdin.flush().await;
        }

        async fn call(&mut self, method: &str, params: Value) -> Option<Value> {
            let id = self.next_id;
            self.next_id += 1;
            self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
                .await;
            while let Ok(Some(line)) = self.lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                if msg["id"] == id {
                    return Some(msg);
                }
            }
            None
        }
    }

    struct Agent {
        relay: Option<Relay>,
        script: Script,
        out: tokio::io::Stdout,
        next_id: u64,
        message_id: String,
        pending_prompt: Option<(Value, String)>,
        pending_permission: Option<(u64, Value, String)>,
        config_options: Vec<Value>,
        current_mode: Option<String>,
    }

    impl Agent {
        async fn send(&mut self, msg: Value) {
            let mut line = msg.to_string();
            line.push('\n');
            let _ = self.out.write_all(line.as_bytes()).await;
            let _ = self.out.flush().await;
        }

        async fn respond(&mut self, id: Value, result: Value) {
            self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result })).await;
        }

        async fn respond_error(&mut self, id: Value, code: i64, message: &str) {
            self.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
                .await;
        }

        async fn update(&mut self, session_id: &str, update: Value) {
            let mut params = json!({ "sessionId": session_id, "update": update });
            if let Some(quota) = self.script.get("quota").cloned() {
                params["_meta"] = json!({ "quota": quota });
            }
            self.send(json!({ "jsonrpc": "2.0", "method": "session/update", "params": params }))
                .await;
        }

        /// `false` once the agent should exit.
        async fn on_message(&mut self, msg: &Value) -> bool {
            if msg.get("method").is_none() {
                return self.on_response(msg).await;
            }
            let method = msg["method"].as_str().unwrap_or_default().to_owned();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let Some(id) = msg.get("id").cloned() else {
                if method == "session/cancel"
                    && let Some((prompt_id, _)) = self.pending_prompt.take()
                {
                    self.respond(prompt_id, json!({ "stopReason": "cancelled" })).await;
                }
                return true;
            };
            self.on_request(id, &method, &params).await
        }

        async fn authenticate_agy(&mut self, id: Value, params: &Value) {
            let args: Vec<_> = std::env::args().skip(1).collect();
            if *params == json!({ "methodId": "gemini-api-key" })
                && args == ["acp", "--app-data-dir", "cctui-antigravity"]
            {
                self.script.0["authRequired"] = json!(false);
                self.respond(id, json!({})).await;
            } else {
                self.respond_error(id, -32602, "Unexpected auth request or argv").await;
            }
        }

        async fn on_request(&mut self, id: Value, method: &str, params: &Value) -> bool {
            match method {
                "initialize" => {
                    let caps = self.script.get("capabilities").cloned().unwrap_or(json!({}));
                    let agent = self
                        .script
                        .get("agent")
                        .cloned()
                        .unwrap_or(json!({ "name": "fake-acp", "version": "9.9.9" }));
                    let mut result = json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": caps.get("loadSession").and_then(Value::as_bool).unwrap_or(false),
                            "promptCapabilities": { "image": caps.get("image").and_then(Value::as_bool).unwrap_or(true) },
                            "sessionCapabilities": {},
                        },
                        "agentInfo": agent,
                    });
                    if caps.get("close").and_then(Value::as_bool).unwrap_or(true) {
                        result["agentCapabilities"]["sessionCapabilities"]["close"] = json!({});
                    }
                    if caps.get("resume").and_then(Value::as_bool) == Some(true) {
                        result["agentCapabilities"]["sessionCapabilities"]["resume"] = json!({});
                    }
                    if self.script.flag("agyKey") {
                        result["authMethods"] = json!([{ "id": "gemini-api-key" }]);
                    }
                    self.respond(id, result).await;
                }
                "authenticate" if self.script.flag("agyKey") => {
                    self.authenticate_agy(id, params).await;
                }
                "session/new" => {
                    if self.script.flag("authRequired") {
                        self.respond_error(id, -32000, "Authentication required").await;
                        return true;
                    }
                    self.open_relay(params).await;
                    let mut result = self.session_state();
                    result["sessionId"] = json!("fake-session-1");
                    self.respond(id, result).await;
                }
                "session/resume" => {
                    self.open_relay(params).await;
                    let result = self.session_state();
                    self.respond(id, result).await;
                }
                "session/load" => {
                    let session_id = params["sessionId"].as_str().unwrap_or_default().to_owned();
                    self.replay(&session_id).await;
                    let result = self.session_state();
                    self.respond(id, result).await;
                }
                "session/set_mode" => {
                    let mode = params["modeId"].as_str().unwrap_or_default().to_owned();
                    self.current_mode = Some(mode.clone());
                    self.respond(id, json!({})).await;
                    self.update(
                        "fake-session-1",
                        json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode }),
                    )
                    .await;
                }
                "session/set_config_option" => {
                    let config_id = params["configId"].as_str().unwrap_or_default();
                    let value = params["value"].clone();
                    for option in &mut self.config_options {
                        if option["id"] == config_id {
                            option["currentValue"] = value.clone();
                        }
                    }
                    self.respond(id, json!({ "configOptions": self.config_options })).await;
                }
                "session/set_model" => {
                    if self.script.get("models").is_some() {
                        self.respond(id, json!({})).await;
                    } else {
                        self.respond_error(id, -32601, "Method not found").await;
                    }
                }
                "session/close" => {
                    self.respond(id, json!({})).await;
                    return !self.script.flag("ignoreClose");
                }
                "session/prompt" => {
                    let session_id =
                        params["sessionId"].as_str().unwrap_or("fake-session-1").to_owned();
                    let text = params["prompt"][0]["text"].as_str().unwrap_or_default().to_owned();
                    self.on_prompt(id, &session_id, &text).await;
                }
                _ => self.respond_error(id, -32601, "Method not found").await,
            }
            true
        }

        async fn open_relay(&mut self, params: &Value) {
            let declared = params["mcpServers"]
                .as_array()
                .and_then(|servers| servers.iter().find(|s| s["name"] == "cctui"));
            if let Some(server) = declared {
                self.relay = Relay::launch(server).await;
            }
        }

        /// One `CctuiAgent` call through the relay; the answer becomes the
        /// turn's whole reply.
        async fn relay_turn(&mut self, id: Value, session_id: &str) {
            let answer = match self.relay.as_mut() {
                Some(relay) => relay
                    .call(
                        "tools/call",
                        json!({
                            "name": "CctuiAgent",
                            "arguments": {
                                "prompt": "hello child",
                                "model": "claude-opus-5-5",
                                "adapter": "claude-code",
                            },
                        }),
                    )
                    .await
                    .map_or_else(|| "relay closed".to_owned(), |r| r["result"].to_string()),
                None => "no relay declared".to_owned(),
            };
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("relay: {answer}") },
                    "messageId": format!("relay-{}", self.next_id),
                }),
            )
            .await;
            self.next_id += 1;
            self.respond(id, json!({ "stopReason": "end_turn" })).await;
        }

        fn session_state(&self) -> Value {
            let mut result = json!({});
            if let Some(modes) = self.script.get("modes") {
                result["modes"] = modes.clone();
            }
            if let Some(models) = self.script.get("models") {
                result["models"] = models.clone();
            }
            if !self.config_options.is_empty() {
                result["configOptions"] = Value::Array(self.config_options.clone());
            }
            result
        }

        /// What `session/load` streams back before answering: the earlier
        /// conversation, as the agent stored it.
        async fn replay(&mut self, session_id: &str) {
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "user_message_chunk",
                    "content": { "type": "text", "text": "replayed ping" },
                    "messageId": "replay-user",
                }),
            )
            .await;
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "replayed answer" },
                    "messageId": "replay-agent",
                }),
            )
            .await;
        }

        #[allow(clippy::too_many_lines)]
        async fn on_prompt(&mut self, id: Value, session_id: &str, text: &str) {
            let turn = self.script.turn();
            if turn == "relay" {
                self.relay_turn(id, session_id).await;
                return;
            }
            self.message_id = format!(
                "msg-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let message_id = self.message_id.clone();
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello " },
                    "messageId": message_id,
                }),
            )
            .await;
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("world: {text}") },
                    "messageId": message_id,
                }),
            )
            .await;
            if let Some(keys) = self.script.get("echoEnv").and_then(Value::as_array) {
                let seen: Vec<String> = keys
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|k| format!("{k}={}", std::env::var(k).unwrap_or_default()))
                    .collect();
                self.update(
                    session_id,
                    json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": format!(" env: {}", seen.join(";")) },
                        "messageId": message_id,
                    }),
                )
                .await;
            }
            if turn == "stall" {
                self.pending_prompt = Some((id, session_id.to_owned()));
                return;
            }
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "thinking about it" },
                    "messageId": message_id,
                }),
            )
            .await;
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-1",
                    "title": "List files",
                    "name": "list_directory",
                    "kind": "read",
                    "status": "pending",
                    "rawInput": { "path": "." },
                }),
            )
            .await;
            if turn == "permission" && self.current_mode.as_deref() == Some("yolo") {
                self.finish_turn(id, session_id, false).await;
                return;
            }
            if turn == "permission" {
                let request_id = self.next_id;
                self.next_id += 1;
                let tool_call = self.script.get("permissionToolCall").cloned().unwrap_or_else(|| {
                    json!({ "toolCallId": "call-1", "title": "List files", "kind": "read", "rawInput": { "path": "." } })
                });
                self.send(json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": session_id,
                        "toolCall": tool_call,
                        "options": [
                            { "optionId": "allow-always", "name": "Always", "kind": "allow_always" },
                            { "optionId": "allow-once", "name": "Once", "kind": "allow_once" },
                            { "optionId": "reject-once", "name": "No", "kind": "reject_once" },
                        ],
                    },
                })).await;
                self.pending_permission = Some((request_id, id, session_id.to_owned()));
                return;
            }
            if turn == "elicit" {
                let request_id = self.next_id;
                self.next_id += 1;
                self.send(json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "method": "elicitation/create",
                    "params": {
                        "mode": "form",
                        "sessionId": session_id,
                        "message": "Deploy settings",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {
                                "env": { "type": "string", "title": "Environment",
                                         "oneOf": [{ "const": "stg", "title": "Staging" }, { "const": "prd", "title": "Production" }] },
                                "replicas": { "type": "integer", "title": "Replicas" },
                                "verbose": { "type": "boolean", "title": "Verbose" },
                            },
                            "required": ["env", "replicas"],
                        },
                    },
                })).await;
                self.pending_permission = Some((request_id, id, session_id.to_owned()));
                return;
            }
            self.finish_turn(id, session_id, false).await;
        }

        async fn finish_turn(&mut self, id: Value, session_id: &str, rejected: bool) {
            self.update(session_id, json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": if rejected { "failed" } else { "completed" },
                "content": [{ "type": "content", "content": { "type": "text", "text": if rejected { "permission denied" } else { "Cargo.toml\nsrc/" } } }],
            })).await;
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "plan",
                    "entries": [
                        { "content": "Look around", "priority": "high", "status": "completed" },
                        { "content": "Answer", "priority": "medium", "status": "in_progress" },
                    ],
                }),
            )
            .await;
            self.update(
                session_id,
                json!({
                    "sessionUpdate": "usage_update",
                    "used": 1234,
                    "size": 100_000,
                    "cost": { "amount": 0.0042, "currency": "USD" },
                }),
            )
            .await;
            self.respond(id, json!({
                "stopReason": "end_turn",
                "usage": { "totalTokens": 130, "inputTokens": 100, "outputTokens": 30, "cachedReadTokens": 10 },
            })).await;
        }

        async fn on_response(&mut self, msg: &Value) -> bool {
            let Some((request_id, prompt_id, session_id)) = self.pending_permission.take() else {
                return true;
            };
            if msg.get("id").and_then(Value::as_u64) != Some(request_id) {
                self.pending_permission = Some((request_id, prompt_id, session_id));
                return true;
            }
            let result = msg.get("result").cloned().unwrap_or(Value::Null);
            self.update(
                &session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("answered: {result}") },
                    "messageId": "answer",
                }),
            )
            .await;
            let rejected = result
                .pointer("/outcome/optionId")
                .and_then(Value::as_str)
                .is_some_and(|picked| !picked.starts_with("allow"))
                || result.pointer("/outcome/outcome").is_some_and(|o| o == "cancelled");
            self.finish_turn(prompt_id, &session_id, rejected).await;
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Driving the adapter
// ---------------------------------------------------------------------------

struct Harness {
    events: mpsc::Receiver<AdapterEvent>,
    commands: mpsc::Sender<AdapterCommand>,
    shutdown: CancellationToken,
    _connected: broadcast::Sender<()>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    tmp: tempfile::TempDir,
    cwd: String,
    row: &'static AgentRow,
    bin: String,
    store: Arc<SessionStore>,
    reexec: CancellationToken,
    server: Option<ServerClient>,
}

static YOLO_ONLY_ROW: AgentRow =
    AgentRow { modes: ModeTable { ask: None, auto: None, ..GEMINI_STYLE }, ..FAKE_ROW };

static FAKE_ROW: AgentRow = AgentRow {
    id: "fake-acp",
    label: "Fake ACP agent",
    bin: "fake-acp-agent",
    login: "fake-acp-agent",
    args: &[],
    update: None,
    modes: GEMINI_STYLE,
    legacy_models: false,
    context_file: "",
    auth_env: &[],
    model_env: None,
};

fn start(row: &'static AgentRow, bin: &str) -> Harness {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
    start_in(row, bin, tmp, store, None)
}

fn start_in(
    row: &'static AgentRow,
    bin: &str,
    tmp: tempfile::TempDir,
    store: Arc<SessionStore>,
    server: Option<ServerClient>,
) -> Harness {
    let cwd = tmp.path().display().to_string();
    let (events_tx, events) = mpsc::channel(512);
    let (commands, commands_rx) = mpsc::channel(64);
    let (connected_tx, connected) = broadcast::channel(4);
    let shutdown = CancellationToken::new();
    let ctx = AdapterCtx {
        events: events_tx,
        commands: commands_rx,
        pty_watch: None,
        interrupts: None,
        shutdown: shutdown.clone(),
        config: json!({ "bin": bin }),
        server: server.clone(),
        machine_key: server.as_ref().map(|_| MACHINE_KEY.to_owned()),
        connected,
    };
    let reexec = CancellationToken::new();
    let adapter = AcpAdapter::new(row).with_store(Arc::clone(&store)).with_reexec(reexec.clone());
    let task = tokio::spawn(async move { adapter.start(ctx).await });
    Harness {
        events,
        commands,
        shutdown,
        _connected: connected_tx,
        task,
        tmp,
        cwd,
        row,
        bin: bin.to_owned(),
        store,
        reexec,
        server,
    }
}

/// A row that makes `current_exe()` the fake agent through argv alone, as a
/// re-attach launches it with no spawn env.
fn argv_row(script: &Value) -> &'static AgentRow {
    let args: Vec<&'static str> =
        vec![AGENT_ARG, SCRIPT_ARG, Box::leak(script.to_string().into_boxed_str())];
    Box::leak(Box::new(AgentRow { args: Box::leak(args.into_boxed_slice()), ..FAKE_ROW }))
}

impl Harness {
    fn spec(&self, script: &Value, mode: Option<PermissionMode>, prompt: &str) -> SessionSpec {
        let mut env = BTreeMap::new();
        env.insert(AGENT_ENV.to_owned(), "1".to_owned());
        env.insert(SCRIPT_ENV.to_owned(), script.to_string());
        SessionSpec {
            adapter_id: AdapterId::new(FAKE_ROW.id),
            working_dir: Some(self.cwd.clone()),
            prompt: Some(prompt.to_owned()),
            name: None,
            permission_mode: mode,
            effort: None,
            model: None,
            service_tier: None,
            env,
            bootstrap: Value::Null,
            parent_local_id: None,
            hook_policy: None,
        }
    }

    async fn spawn(&self, script: &Value, mode: Option<PermissionMode>, prompt: &str) {
        let spec = self.spec(script, mode, prompt);
        self.commands
            .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
            .await
            .unwrap();
    }

    async fn spawn_guarded(
        &self,
        script: &Value,
        mode: Option<PermissionMode>,
        prompt: &str,
        guard_url: &str,
    ) {
        let mut spec = self.spec(script, mode, prompt);
        spec.env.insert(cctui_daemon::guardwatch::URL_ENV.to_owned(), guard_url.to_owned());
        self.commands
            .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
            .await
            .unwrap();
    }

    async fn send(&self, cmd: AdapterCommand) {
        self.commands.send(cmd).await.unwrap();
    }

    /// Events until `stop` matches (inclusive), or the timeout.
    async fn until(
        &mut self,
        stop: impl Fn(&AdapterEvent) -> bool,
        timeout: Duration,
    ) -> anyhow::Result<Vec<AdapterEvent>> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut out = Vec::new();
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(evt)) => {
                    let done = stop(&evt);
                    out.push(evt);
                    if done {
                        return Ok(out);
                    }
                }
                Ok(None) => anyhow::bail!("event channel closed; got {out:#?}"),
                Err(_) => anyhow::bail!("timed out waiting; got {out:#?}"),
            }
        }
    }

    async fn finish(self) {
        self.shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
    }

    /// What a daemon self-update does: the re-exec warning, then this
    /// process gone, then a fresh adapter over the same state file.
    async fn restart(self, agent_pid: u32) -> anyhow::Result<Self> {
        self.reexec.cancel();
        let pid = i32::try_from(agent_pid)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while pid_alive(pid) {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "agent {pid} outlived the re-exec"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let Self { shutdown, task, tmp, row, bin, store, events, server, .. } = self;
        shutdown.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
        drop(events);
        Ok(start_in(row, &bin, tmp, store, server))
    }

    async fn agent_pid(&mut self, local_id: &str) -> anyhow::Result<u32> {
        let report = self.diagnose(local_id).await?;
        report
            .acp
            .as_ref()
            .and_then(|a| a.agent_pid)
            .ok_or_else(|| anyhow::anyhow!("no agent pid in {report:#?}"))
    }

    async fn diagnose(
        &mut self,
        local_id: &str,
    ) -> anyhow::Result<Box<cctui_proto::diagnose::SessionDiagnose>> {
        self.send(AdapterCommand::Diagnose { local_id: local_id.to_owned(), request_id: DIAGNOSE })
            .await;
        let diag = self
            .until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
            .await?;
        let Some(AdapterEvent::Diagnose { report, .. }) = diag.into_iter().last() else {
            unreachable!()
        };
        Ok(report)
    }

    async fn reply(&self, local_id: &str, text: &str) {
        self.send(AdapterCommand::Reply {
            local_id: local_id.to_owned(),
            recover_auth: false,
            text: text.to_owned(),
            ask_picks: None,
            env: BTreeMap::new(),
            command_id: Some(REPLY),
            turn_id: None,
            prompt_id: None,
        })
        .await;
    }
}

fn is_idle(evt: &AdapterEvent) -> bool {
    matches!(evt, AdapterEvent::Status { tempo: Some(t), .. } if t == "idle")
}

fn started(events: &[AdapterEvent]) -> Option<&str> {
    events.iter().find_map(|e| match e {
        AdapterEvent::SessionStarted { local_id, .. } => Some(local_id.as_str()),
        _ => None,
    })
}

fn messages<'a>(events: &'a [AdapterEvent], role: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::Message { payload, .. } if payload["role"] == role => Some(payload),
            _ => None,
        })
        .collect()
}

fn tool_uses<'a>(events: &'a [AdapterEvent], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter_map(|e| match e {
            AdapterEvent::ToolUse { payload, .. } if payload["type"] == kind => Some(payload),
            _ => None,
        })
        .collect()
}

fn command_result(events: &[AdapterEvent], id: Uuid) -> Option<(bool, Option<String>)> {
    events.iter().find_map(|e| match e {
        AdapterEvent::CommandResult { command_id, ok, error } if *command_id == id => {
            Some((*ok, error.clone()))
        }
        _ => None,
    })
}

fn pid_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid)
        .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

fn full_script() -> Value {
    json!({
        "modes": {
            "currentModeId": "default",
            "availableModes": [
                { "id": "default", "name": "Default" },
                { "id": "autoEdit", "name": "Auto edit" },
                { "id": "yolo", "name": "YOLO" },
            ],
        },
    })
}

/// A `cctui-guard` stand-in: answers every request with one verdict and
/// records the request line and JSON body it was asked.
mod fake_guard {
    use std::sync::{Arc, Mutex};

    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    pub struct FakeGuard {
        pub url: String,
        seen: Arc<Mutex<Vec<(String, Value)>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeGuard {
        pub fn seen(&self) -> Vec<(String, Value)> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    pub async fn serve(verdict: Value) -> anyhow::Result<FakeGuard> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (log, verdict) = (Arc::clone(&log), verdict.clone());
                tokio::spawn(async move {
                    let _ = answer(stream, &verdict, &log).await;
                });
            }
        });
        Ok(FakeGuard { url, seen, task })
    }

    /// A port nothing listens on.
    pub async fn dead_url() -> anyhow::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        drop(listener);
        Ok(url)
    }

    async fn answer(
        mut stream: TcpStream,
        verdict: &Value,
        log: &Mutex<Vec<(String, Value)>>,
    ) -> anyhow::Result<()> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            let n = stream.read(&mut chunk).await?;
            anyhow::ensure!(n > 0, "request ended before its headers");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let length = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        while buf.len() < head_end + length {
            let n = stream.read(&mut chunk).await?;
            anyhow::ensure!(n > 0, "request ended before its body");
            buf.extend_from_slice(&chunk[..n]);
        }
        let body = serde_json::from_slice(&buf[head_end..head_end + length])?;
        // Logged before the reply: the daemon acts on the verdict as soon as it arrives.
        log.lock().unwrap().push((head.lines().next().unwrap_or_default().to_owned(), body));
        let reply = verdict.to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .as_bytes(),
            )
            .await?;
        stream.shutdown().await?;
        Ok(())
    }
}

mod scenarios {
    use super::{
        AdapterCommand, AdapterEvent, DIAGNOSE, Duration, EndReason, FAKE_ROW, INTERRUPT,
        PermissionMode, SPAWN, Value, YOLO_ONLY_ROW, catalog_scenarios, command_result,
        full_script, is_idle, json, messages, pid_alive, start, started, tool_uses,
    };

    type Run =
        fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send>>;

    macro_rules! scenario {
        ($name:ident) => {
            (stringify!($name), (|| Box::pin($name())) as Run)
        };
    }

    pub const ALL: &[(&str, Run)] = &[
        scenario!(spawn_streams_every_update_variant_then_ends_the_turn),
        scenario!(kill_takes_the_agent_and_its_grandchild_down),
        scenario!(a_permission_request_is_answered_from_the_ui_path),
        scenario!(a_rejected_permission_fails_the_tool),
        scenario!(yolo_answers_permissions_itself),
        scenario!(antigravity_distinguishes_ask_auto_and_yolo_and_records_prompts),
        scenario!(antigravity_authenticates_keys_without_falling_back_to_the_owner),
        scenario!(an_allow_always_pick_round_trips_its_option_id),
        scenario!(an_elicitation_form_is_answered_with_typed_values),
        scenario!(an_inexpressible_mode_is_refused_before_spawn),
        scenario!(a_yolo_only_agent_refuses_ask_before_spawn_and_runs_yolo_without_asking),
        scenario!(a_missing_login_is_an_actionable_spawn_failure),
        scenario!(interrupt_cancels_a_stalled_turn),
        scenario!(an_interrupt_right_behind_a_prompt_still_cancels_it),
        scenario!(diagnose_carries_agent_info_and_the_rings),
        scenario!(config_options_populate_the_catalog_and_set_model_round_trips),
        scenario!(legacy_models_populate_the_catalog_and_set_model_round_trips),
        scenario!(a_reexec_reattaches_through_session_resume),
        scenario!(a_reexec_reattaches_through_session_load_without_replaying_rows),
        scenario!(an_agent_that_cannot_resume_ends_the_session_as_not_resumable),
        scenario!(the_agent_calls_cctui_agent_through_the_declared_relay),
        scenario!(a_reattached_session_redeclares_the_relay),
        scenario!(interrupt_answers_an_open_permission_request_cancelled),
        scenario!(a_kill_mid_turn_flushes_the_buffered_assistant_text),
        scenario!(concurrent_resumes_of_one_session_start_one_agent),
        scenario!(a_resume_after_the_end_keeps_the_permission_mode),
        scenario!(a_hung_server_does_not_hold_commands_behind_restores),
        scenario!(an_account_bound_launch_with_no_gateway_env_fails_closed),
        scenario!(an_account_bound_goose_launch_gets_its_provider_env_aliased),
        scenario!(an_unbound_google_agent_gets_the_vertex_settings),
        scenario!(a_one_shot_dispatch_ends_on_the_stop_reason),
        scenario!(a_guard_deny_reaches_the_agent_as_reject_once_with_the_reason),
        scenario!(a_guard_allow_leaves_the_permission_flow_unchanged),
        scenario!(an_unreachable_guard_fails_closed),
        scenario!(a_guarded_yolo_session_puts_the_agent_in_its_asking_mode_and_the_guard_rejects_a_disallowed_command),
        scenario!(an_unguarded_yolo_session_keeps_the_agents_yolo_mode),
        scenario!(a_guarded_auto_session_auto_allows_edits_and_asks_a_human_for_the_rest),
    ];

    /// The dispatch path: the core session in one-shot mode runs the one
    /// prompt, ends itself on the agent's `stopReason`, and the verdict
    /// carries the answer, the reason and the usage; every event is also
    /// forwarded under the agent's id for the transcript.
    pub async fn a_one_shot_dispatch_ends_on_the_stop_reason() -> anyhow::Result<()> {
        use cctui_daemon::adapters::acp::oneshot::OneShot;
        let tmp = tempfile::tempdir()?;
        let mut env = std::collections::BTreeMap::new();
        env.insert(super::AGENT_ENV.to_owned(), "1".to_owned());
        env.insert(super::SCRIPT_ENV.to_owned(), full_script().to_string());
        let one = OneShot {
            row: &FAKE_ROW,
            bin: exe(),
            key: "dispatch-session-1".to_owned(),
            cwd: tmp.path().display().to_string(),
            env,
            prompt: "ship it".to_owned(),
            model: None,
            effort: None,
            timeout: Duration::from_mins(1),
            agent_mcp: None,
            context: Vec::new(),
        };
        let (sink, mut forwarded) = tokio::sync::mpsc::channel(512);
        let outcome = one.run(Some(sink)).await;
        anyhow::ensure!(outcome.status == "success", "{outcome:?}");
        anyhow::ensure!(outcome.error.is_none(), "{outcome:?}");
        anyhow::ensure!(outcome.stop_reason.as_deref() == Some("end_turn"), "{outcome:?}");
        anyhow::ensure!(
            outcome.message.starts_with("Hello world: ") && outcome.message.contains("ship it"),
            "the final answer is the agent's text: {outcome:?}"
        );
        anyhow::ensure!(
            outcome.usage.as_ref().and_then(|u| u["input_tokens"].as_u64()) == Some(100),
            "{outcome:?}"
        );
        let mut events = Vec::new();
        while let Ok((adapter_id, evt)) = forwarded.try_recv() {
            anyhow::ensure!(
                adapter_id == FAKE_ROW.id,
                "forwarded under the agent id: {adapter_id}"
            );
            events.push(evt);
        }
        anyhow::ensure!(started(&events).is_some(), "SessionStarted forwarded: {events:#?}");
        anyhow::ensure!(
            matches!(
                events.last(),
                Some(AdapterEvent::SessionEnded { reason: EndReason::Completed, .. })
            ),
            "the session ends itself after the turn: {events:#?}"
        );
        anyhow::ensure!(
            events.iter().any(|e| matches!(e, AdapterEvent::ToolUse { .. })),
            "the turn's tool calls are in the transcript: {events:#?}"
        );
        Ok(())
    }

    pub async fn an_account_bound_launch_with_no_gateway_env_fails_closed() -> anyhow::Result<()> {
        super::gateway::fails_closed().await
    }

    pub async fn an_account_bound_goose_launch_gets_its_provider_env_aliased() -> anyhow::Result<()>
    {
        super::gateway::goose_aliases().await
    }

    pub async fn an_unbound_google_agent_gets_the_vertex_settings() -> anyhow::Result<()> {
        super::gateway::vertex_settings().await
    }

    pub async fn concurrent_resumes_of_one_session_start_one_agent() -> anyhow::Result<()> {
        super::restores::concurrent_resumes().await
    }

    pub async fn a_resume_after_the_end_keeps_the_permission_mode() -> anyhow::Result<()> {
        super::restores::resumed_mode().await
    }

    pub async fn a_hung_server_does_not_hold_commands_behind_restores() -> anyhow::Result<()> {
        super::restores::hung_server().await
    }

    pub async fn interrupt_answers_an_open_permission_request_cancelled() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Ask), "do it").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::PermissionRequest { .. }), Duration::from_secs(30))
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let Some(AdapterEvent::PermissionRequest { request_id: live_request, .. }) = events.last()
        else {
            unreachable!()
        };
        h.send(AdapterCommand::Interrupt {
            local_id: local_id.clone(),
            command_id: Some(INTERRUPT),
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            command_result(&rest, INTERRUPT) == Some((true, None)),
            "interrupt acked: {rest:#?}"
        );
        anyhow::ensure!(
            rest.iter().any(|e| matches!(e, AdapterEvent::PermissionResolved { request_id, .. } if request_id == live_request)),
            "the permission card drops: {rest:#?}"
        );
        let answer = answered(&rest).ok_or_else(|| anyhow::anyhow!("no echo: {rest:#?}"))?;
        anyhow::ensure!(
            answer == json!({ "outcome": { "outcome": "cancelled" } }),
            "the open request is answered cancelled: {answer}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn a_kill_mid_turn_flushes_the_buffered_assistant_text() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("stall");
        h.spawn(&script, None, "hang").await;
        let events = h
            .until(
                |e| matches!(e, AdapterEvent::Status { tempo: Some(t), .. } if t == "active"),
                Duration::from_secs(30),
            )
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let report = h.diagnose(&local_id).await?;
            let streamed = report.acp.as_ref().map_or(0, |a| {
                a.rpc_tail
                    .iter()
                    .filter(|f| f.label == "session/update" && f.direction == "in")
                    .count()
            });
            if streamed >= 2 {
                break;
            }
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "the agent never streamed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        let rest = h
            .until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        anyhow::ensure!(
            messages(&rest, "assistant").iter().any(|m| m["content"] == "Hello world: hang"),
            "the streamed text reaches the transcript before the end: {rest:#?}"
        );
        h.finish().await;
        Ok(())
    }

    fn exe() -> String {
        std::env::current_exe().unwrap().display().to_string()
    }

    pub async fn the_agent_calls_cctui_agent_through_the_declared_relay() -> anyhow::Result<()> {
        super::relay::run(false).await
    }

    pub async fn a_reattached_session_redeclares_the_relay() -> anyhow::Result<()> {
        super::relay::run(true).await
    }

    pub async fn spawn_streams_every_update_variant_then_ends_the_turn() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        h.spawn(&full_script(), Some(PermissionMode::Ask), "ping").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted: {events:#?}"))?;
        anyhow::ensure!(
            local_id == "fake-session-1",
            "local id is the agent's session id, got {local_id}"
        );
        anyhow::ensure!(
            command_result(&events, SPAWN) == Some((true, None)),
            "spawn must be acked ok: {events:#?}"
        );
        let assistant = messages(&events, "assistant");
        anyhow::ensure!(
            assistant
                .iter()
                .any(|m| m["content"] == "Hello world: ping" && m["text"] == "Hello world: ping"),
            "coalesced assistant message in both dialects: {assistant:#?}"
        );
        anyhow::ensure!(
            messages(&events, "assistant_thinking")
                .iter()
                .any(|m| m["content"] == "thinking about it"),
            "thought chunk: {events:#?}"
        );
        let calls = tool_uses(&events, "tool_call");
        anyhow::ensure!(
            calls.iter().any(|c| c["tool"] == "list_directory" && c["tool_use_id"] == "call-1"),
            "tool call: {calls:#?}"
        );
        anyhow::ensure!(
            calls
                .iter()
                .any(|c| c["tool"] == "update_plan"
                    && c["input"]["plan"][1]["status"] == "in_progress"),
            "plan as update_plan: {calls:#?}"
        );
        let results = tool_uses(&events, "tool_result");
        anyhow::ensure!(
            results.iter().any(|r| r["tool_use_id"] == "call-1"
                && r["is_error"] == false
                && r["output_summary"] == "Cargo.toml\nsrc/"),
            "tool result: {results:#?}"
        );
        anyhow::ensure!(
            events.iter().any(|e| matches!(
                e,
                AdapterEvent::TokenUsage {
                    input_tokens: 100,
                    output_tokens: 30,
                    cache_read_tokens: 10,
                    ..
                }
            )),
            "token usage from the prompt response: {events:#?}"
        );
        anyhow::ensure!(
            events.iter().any(|e| matches!(
                e,
                AdapterEvent::Status { permission_mode: Some(PermissionMode::Ask), .. }
            )),
            "the applied mode is reported as a posture: {events:#?}"
        );
        let idle = events.last().unwrap();
        anyhow::ensure!(
            matches!(idle, AdapterEvent::Status { detail: None, .. }),
            "end_turn carries no detail: {idle:?}"
        );
        h.send(AdapterCommand::Kill { local_id: local_id.to_owned(), signal: None }).await;
        let ended = h
            .until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        anyhow::ensure!(
            matches!(
                ended.last(),
                Some(AdapterEvent::SessionEnded { reason: EndReason::Killed, .. })
            ),
            "{ended:#?}"
        );
        h.finish().await;
        Ok(())
    }

    pub async fn kill_takes_the_agent_and_its_grandchild_down() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let pid_file = std::path::Path::new(&h.cwd).join("orphan.pid");
        let mut script = full_script();
        script["orphanPidFile"] = json!(pid_file.display().to_string());
        h.spawn(&script, None, "ping").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        h.send(AdapterCommand::Diagnose { local_id: local_id.clone(), request_id: DIAGNOSE }).await;
        let diag = h
            .until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
            .await?;
        let Some(AdapterEvent::Diagnose { report, .. }) = diag.last() else { unreachable!() };
        let agent_pid = report
            .acp
            .as_ref()
            .and_then(|a| a.agent_pid)
            .ok_or_else(|| anyhow::anyhow!("no agent pid in {report:#?}"))?;
        let grandchild: i32 = std::fs::read_to_string(&pid_file)?.trim().parse()?;
        anyhow::ensure!(pid_alive(i32::try_from(agent_pid)?), "agent alive before kill");
        anyhow::ensure!(pid_alive(grandchild), "grandchild alive before kill");
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        anyhow::ensure!(!pid_alive(i32::try_from(agent_pid)?), "agent survived the kill");
        anyhow::ensure!(!pid_alive(grandchild), "the grandchild sleep survived the kill: orphan");
        h.finish().await;
        Ok(())
    }

    async fn permission_round_trip(allow: bool) -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Ask), "do it").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::PermissionRequest { .. }), Duration::from_secs(30))
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let Some(AdapterEvent::PermissionRequest { request_id, tool, input, .. }) = events.last()
        else {
            unreachable!()
        };

        anyhow::ensure!(tool == "read", "tool from kind: {tool}");
        anyhow::ensure!(input["path"] == ".", "raw input: {input}");
        h.send(AdapterCommand::PermissionResponse {
            local_id: local_id.clone(),
            request_id: request_id.clone(),
            allow,
            option_id: None,
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            rest.iter().any(|e| matches!(e, AdapterEvent::PermissionResolved { .. })),
            "resolved: {rest:#?}"
        );
        let results = tool_uses(&rest, "tool_result");
        anyhow::ensure!(
            results.iter().any(|r| r["is_error"] == !allow),
            "tool result follows the answer (allow={allow}): {results:#?}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn a_permission_request_is_answered_from_the_ui_path() -> anyhow::Result<()> {
        permission_round_trip(true).await
    }

    pub async fn a_rejected_permission_fails_the_tool() -> anyhow::Result<()> {
        permission_round_trip(false).await
    }

    fn answered(events: &[AdapterEvent]) -> Option<Value> {
        messages(events, "assistant").iter().find_map(|m| {
            m["content"]
                .as_str()?
                .strip_prefix("answered: ")
                .and_then(|j| serde_json::from_str(j).ok())
        })
    }

    const GUARD_REASON: &str = "[Step 2] reading files is disallowed in this step";

    /// A Yolo turn whose one permission request the guard answers: no card,
    /// what the agent was sent, and the folder of the session.
    async fn guarded_yolo_turn(
        guard_url: &str,
    ) -> anyhow::Result<(Vec<AdapterEvent>, Value, String)> {
        let mut script = full_script();
        script["turn"] = json!("permission");
        guarded_yolo_turn_with(guard_url, &script).await
    }

    async fn guarded_yolo_turn_with(
        guard_url: &str,
        script: &Value,
    ) -> anyhow::Result<(Vec<AdapterEvent>, Value, String)> {
        let mut h = start(&FAKE_ROW, &exe());
        let folder = h.cwd.clone();
        h.spawn_guarded(script, Some(PermissionMode::Yolo), "do it", guard_url).await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            !events.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "a guarded yolo turn shows no permission card: {events:#?}"
        );
        let answer =
            answered(&events).ok_or_else(|| anyhow::anyhow!("no answer echoed: {events:#?}"))?;
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok((events, answer, folder))
    }

    fn guard_note(events: &[AdapterEvent], needle: &str) -> bool {
        messages(events, "assistant").iter().any(|m| {
            m["meta"] == true
                && m["content"].as_str().is_some_and(|c| {
                    c.starts_with("cctui-guard blocked List files: ") && c.contains(needle)
                })
        })
    }

    pub async fn a_guard_deny_reaches_the_agent_as_reject_once_with_the_reason()
    -> anyhow::Result<()> {
        let guard = super::fake_guard::serve(json!({
            "outcome": { "outcome": "selected", "optionId": "reject_once" },
            "_meta": { "reason": GUARD_REASON },
        }))
        .await?;
        let (events, answer, folder) = guarded_yolo_turn(&guard.url).await?;
        anyhow::ensure!(
            answer
                == json!({
                    "outcome": { "outcome": "selected", "optionId": "reject-once" },
                    "_meta": { "reason": GUARD_REASON },
                }),
            "the agent gets reject_once with the reason, not the yolo allow: {answer}"
        );
        anyhow::ensure!(
            tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == true),
            "the tool fails: {events:#?}"
        );
        anyhow::ensure!(
            guard_note(&events, GUARD_REASON),
            "the transcript shows the reason: {events:#?}"
        );
        let seen = guard.seen();
        anyhow::ensure!(seen.len() == 1, "one /check per request: {seen:#?}");
        anyhow::ensure!(seen[0].0.starts_with("POST /check?dialect=acp "), "{seen:#?}");
        anyhow::ensure!(
            seen[0].1
                == json!({ "tool_name": "Read", "tool_input": { "path": ".", "file_path": "." }, "cwd": folder }),
            "the guard is asked in its own tool vocabulary: {seen:#?}"
        );
        Ok(())
    }

    pub async fn a_guard_allow_leaves_the_permission_flow_unchanged() -> anyhow::Result<()> {
        let guard = super::fake_guard::serve(json!({
            "outcome": { "outcome": "selected", "optionId": "allow_once" },
        }))
        .await?;
        let (events, answer, _) = guarded_yolo_turn(&guard.url).await?;
        anyhow::ensure!(
            answer == json!({ "outcome": { "outcome": "selected", "optionId": "allow-once" } }),
            "yolo still auto-allows once: {answer}"
        );
        anyhow::ensure!(
            tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == false),
            "the tool runs: {events:#?}"
        );
        anyhow::ensure!(!guard_note(&events, ""), "an allow adds no guard row: {events:#?}");

        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn_guarded(&script, Some(PermissionMode::Ask), "do it", &guard.url).await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::PermissionRequest { .. }), Duration::from_secs(30))
            .await?;
        let local_id = started(&events).unwrap().to_owned();
        let Some(AdapterEvent::PermissionRequest { request_id, .. }) = events.last() else {
            unreachable!()
        };
        h.send(AdapterCommand::PermissionResponse {
            local_id: local_id.clone(),
            request_id: request_id.clone(),
            allow: true,
            option_id: None,
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            tool_uses(&rest, "tool_result").iter().any(|r| r["is_error"] == false),
            "a guard allow still leaves an ask session's card to the human: {rest:#?}"
        );
        anyhow::ensure!(guard.seen().len() == 2, "both requests were checked: {:#?}", guard.seen());
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn an_unreachable_guard_fails_closed() -> anyhow::Result<()> {
        let url = super::fake_guard::dead_url().await?;
        let (events, answer, _) = guarded_yolo_turn(&url).await?;
        anyhow::ensure!(
            answer["outcome"] == json!({ "outcome": "selected", "optionId": "reject-once" }),
            "an unreachable guard rejects: {answer}"
        );
        let reason = answer["_meta"]["reason"].as_str().unwrap_or_default();
        anyhow::ensure!(
            reason.contains(&url) && reason.contains("failing closed"),
            "the reason names the guard and the policy: {reason}"
        );
        anyhow::ensure!(guard_note(&events, "failing closed"), "{events:#?}");
        Ok(())
    }

    /// Every `(agent mode, reported posture)` the session announced.
    fn modes(events: &[AdapterEvent]) -> Vec<(String, Option<PermissionMode>)> {
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::Status { detail: Some(d), permission_mode, .. } => {
                    d.strip_prefix("mode: ").map(|m| (m.to_owned(), *permission_mode))
                }
                _ => None,
            })
            .collect()
    }

    /// The shape gemini-cli sends for its shell tool: no `rawInput`, the
    /// command as the title.
    fn gemini_shell(command: &str) -> Value {
        json!({
            "toolCallId": "call-1", "status": "pending", "title": command,
            "content": [], "locations": [], "kind": "execute",
        })
    }

    pub async fn a_guarded_yolo_session_puts_the_agent_in_its_asking_mode_and_the_guard_rejects_a_disallowed_command()
    -> anyhow::Result<()> {
        let reason = "[Step 2] Bash(git push) is disallowed in this step";
        let guard = super::fake_guard::serve(json!({
            "outcome": { "outcome": "selected", "optionId": "reject_once" },
            "_meta": { "reason": reason },
        }))
        .await?;
        let mut script = full_script();
        script["turn"] = json!("permission");
        script["permissionToolCall"] = gemini_shell("git push origin main");
        let (events, answer, folder) = guarded_yolo_turn_with(&guard.url, &script).await?;
        let modes = modes(&events);
        anyhow::ensure!(
            !modes.is_empty()
                && modes.iter().all(|m| *m == ("default".to_owned(), Some(PermissionMode::Yolo))),
            "the agent runs in its asking mode while the session shows yolo: {modes:?}"
        );
        let seen = guard.seen();
        anyhow::ensure!(
            seen.len() == 1
                && seen[0].1
                    == json!({ "tool_name": "Bash", "tool_input": { "command": "git push origin main" }, "cwd": folder }),
            "the guard sees the command as Bash: {seen:#?}"
        );
        anyhow::ensure!(
            answer
                == json!({
                    "outcome": { "outcome": "selected", "optionId": "reject-once" },
                    "_meta": { "reason": reason },
                }),
            "the guard's reject reaches the agent: {answer}"
        );
        anyhow::ensure!(
            tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == true),
            "the command fails: {events:#?}"
        );
        Ok(())
    }

    pub async fn an_unguarded_yolo_session_keeps_the_agents_yolo_mode() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Yolo), "do it").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let modes = modes(&events);
        anyhow::ensure!(
            modes.last() == Some(&("yolo".to_owned(), Some(PermissionMode::Yolo))),
            "the agent is put in its own yolo mode: {modes:?}"
        );
        anyhow::ensure!(
            answered(&events).is_none()
                && !events.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "a yolo agent asks nothing: {events:#?}"
        );
        anyhow::ensure!(
            tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == false),
            "the tool runs: {events:#?}"
        );
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn a_guarded_auto_session_auto_allows_edits_and_asks_a_human_for_the_rest()
    -> anyhow::Result<()> {
        let guard = super::fake_guard::serve(json!({
            "outcome": { "outcome": "selected", "optionId": "allow_once" },
        }))
        .await?;
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        script["permissionToolCall"] = json!({
            "toolCallId": "call-1", "title": "Edit a.rs", "kind": "edit",
            "rawInput": { "file_path": "/w/a.rs" },
        });
        h.spawn_guarded(&script, Some(PermissionMode::Auto), "edit", &guard.url).await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let modes = modes(&events);
        anyhow::ensure!(
            !modes.is_empty()
                && modes.iter().all(|m| *m == ("default".to_owned(), Some(PermissionMode::Auto))),
            "{modes:?}"
        );
        anyhow::ensure!(
            !events.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "a guard-allowed edit needs no human in auto: {events:#?}"
        );
        anyhow::ensure!(
            answered(&events)
                == Some(json!({ "outcome": { "outcome": "selected", "optionId": "allow-once" } })),
            "{events:#?}"
        );
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;

        let mut h = start(&FAKE_ROW, &exe());
        script["permissionToolCall"] = gemini_shell("cargo build");
        h.spawn_guarded(&script, Some(PermissionMode::Auto), "build", &guard.url).await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::PermissionRequest { .. }), Duration::from_secs(30))
            .await?;
        anyhow::ensure!(guard.seen().len() == 2, "both were checked: {:#?}", guard.seen());
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn an_allow_always_pick_round_trips_its_option_id() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Ask), "do it").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::PermissionRequest { .. }), Duration::from_secs(30))
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let Some(AdapterEvent::PermissionRequest { request_id, options, .. }) = events.last()
        else {
            unreachable!()
        };
        let ids: Vec<(&str, &str, &str)> = options
            .iter()
            .map(|o| (o.option_id.as_str(), o.name.as_str(), o.kind.as_str()))
            .collect();
        anyhow::ensure!(
            ids == [
                ("allow-always", "Always", "allow_always"),
                ("allow-once", "Once", "allow_once"),
                ("reject-once", "No", "reject_once"),
            ],
            "the agent's options reach the clients: {ids:?}"
        );
        h.send(AdapterCommand::PermissionResponse {
            local_id: local_id.clone(),
            request_id: request_id.clone(),
            allow: true,
            option_id: Some("allow-always".to_owned()),
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        let answer = answered(&rest).ok_or_else(|| anyhow::anyhow!("no echo: {rest:#?}"))?;
        anyhow::ensure!(
            answer == json!({ "outcome": { "outcome": "selected", "optionId": "allow-always" } }),
            "the picked option id reaches the agent: {answer}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn an_elicitation_form_is_answered_with_typed_values() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("elicit");
        h.spawn(&script, Some(PermissionMode::Ask), "deploy").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::AskQuestion { .. }), Duration::from_secs(30))
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let Some(AdapterEvent::AskQuestion { question, questions: Some(questions), .. }) =
            events.last()
        else {
            anyhow::bail!("no structured ask: {events:#?}")
        };
        anyhow::ensure!(question == "Deploy settings", "message as the question: {question}");
        let headers: Vec<&str> =
            questions.as_array().unwrap().iter().filter_map(|q| q["header"].as_str()).collect();
        anyhow::ensure!(headers == ["Environment", "Replicas", "Verbose"], "{questions}");
        anyhow::ensure!(questions[0]["options"][1]["label"] == "Production", "{questions}");
        h.send(AdapterCommand::Reply {
            local_id: local_id.clone(),
            recover_auth: false,
            text: "**Environment** — Environment\n→ Production\n\n**Replicas** — Replicas\n→ 3\n\n**Verbose** — Verbose\n→ No".to_owned(),
            ask_picks: None,
            env: std::collections::BTreeMap::new(),
            command_id: None,
            turn_id: None,
            prompt_id: None,
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            rest.iter().any(|e| matches!(e, AdapterEvent::AskResolved { .. })),
            "the form closes: {rest:#?}"
        );
        let answer = answered(&rest).ok_or_else(|| anyhow::anyhow!("no echo: {rest:#?}"))?;
        anyhow::ensure!(
            answer
                == json!({ "action": "accept", "content": { "env": "prd", "replicas": 3, "verbose": false } }),
            "typed values reach the agent: {answer}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn antigravity_distinguishes_ask_auto_and_yolo_and_records_prompts()
    -> anyhow::Result<()> {
        use cctui_daemon::adapters::acp::rows::ANTIGRAVITY;

        for (posture, mode) in [
            (PermissionMode::Ask, "default"),
            (PermissionMode::Auto, "accept-edits"),
            (PermissionMode::Yolo, "default"),
        ] {
            let mut h = start(&ANTIGRAVITY, &exe());
            let script = json!({ "turn": "permission" });
            h.spawn(
                &script,
                Some(posture),
                "<cctui-session-context>rules</cctui-session-context>\n\ndo it",
            )
            .await;
            let events = h
                .until(
                    |e| {
                        is_idle(e)
                            || matches!(
                                e,
                                AdapterEvent::PermissionRequest { .. }
                                    | AdapterEvent::SessionEnded { .. }
                            )
                    },
                    Duration::from_secs(10),
                )
                .await?;
            anyhow::ensure!(
                modes(&events).last() == Some(&(mode.to_owned(), Some(posture))),
                "{events:#?}"
            );
            let user = messages(&events, "user");
            anyhow::ensure!(user.len() == 1 && user[0]["text"] == "do it", "{user:?}");
            if posture == PermissionMode::Yolo {
                anyhow::ensure!(events.last().is_some_and(is_idle), "{events:#?}");
                anyhow::ensure!(
                    tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == false)
                );
            } else {
                anyhow::ensure!(
                    matches!(events.last(), Some(AdapterEvent::PermissionRequest { .. })),
                    "{events:#?}"
                );
            }
            h.finish().await;
        }
        Ok(())
    }

    pub async fn antigravity_authenticates_keys_without_falling_back_to_the_owner()
    -> anyhow::Result<()> {
        use cctui_daemon::adapters::acp::rows::ANTIGRAVITY;

        for supported in [true, false] {
            let mut h = start(&ANTIGRAVITY, &exe());
            let script = json!({ "agyKey": supported, "authRequired": supported });
            let mut spec = h.spec(&script, None, "hello");
            spec.env.insert("GEMINI_API_KEY".to_owned(), "test-key".to_owned());
            spec.env
                .insert("GOOGLE_GEMINI_BASE_URL".to_owned(), "https://gw.test/google".to_owned());
            h.send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None }).await;
            let events = h
                .until(
                    |e| is_idle(e) || matches!(e, AdapterEvent::SessionEnded { .. }),
                    Duration::from_secs(10),
                )
                .await?;
            anyhow::ensure!(started(&events).is_some() == supported, "{events:#?}");
            if !supported {
                let Some((false, Some(detail))) = command_result(&events, SPAWN) else {
                    anyhow::bail!("expected an authentication failure: {events:#?}");
                };
                anyhow::ensure!(detail.contains("gemini-api-key"), "{detail}");
            }
            h.finish().await;
        }
        Ok(())
    }

    pub async fn yolo_answers_permissions_itself() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Yolo), "do it").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(
            !events.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "yolo must not prompt: {events:#?}"
        );
        anyhow::ensure!(
            tool_uses(&events, "tool_result").iter().any(|r| r["is_error"] == false),
            "allow_once was picked: {events:#?}"
        );
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn an_inexpressible_mode_is_refused_before_spawn() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        h.spawn(&full_script(), Some(PermissionMode::Whip), "x").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::CommandResult { .. }), Duration::from_secs(10))
            .await?;
        let (ok, error) = command_result(&events, SPAWN).unwrap();
        anyhow::ensure!(!ok);
        let error = error.unwrap_or_default();
        anyhow::ensure!(error.contains("`whip`") && error.contains("refusing to spawn"), "{error}");
        anyhow::ensure!(started(&events).is_none(), "nothing may start: {events:#?}");
        h.finish().await;
        Ok(())
    }

    pub async fn a_yolo_only_agent_refuses_ask_before_spawn_and_runs_yolo_without_asking()
    -> anyhow::Result<()> {
        let mut h = start(&YOLO_ONLY_ROW, &exe());
        h.spawn(&full_script(), Some(PermissionMode::Ask), "x").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::CommandResult { .. }), Duration::from_secs(10))
            .await?;
        let (ok, error) = command_result(&events, SPAWN).unwrap();
        let error = error.unwrap_or_default();
        anyhow::ensure!(!ok && error.contains("`ask`"), "{error}");
        anyhow::ensure!(started(&events).is_none(), "nothing may start: {events:#?}");

        let mut script = full_script();
        script["turn"] = json!("permission");
        h.spawn(&script, Some(PermissionMode::Yolo), "do it").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let modes = modes(&events);
        anyhow::ensure!(
            modes.last() == Some(&("yolo".to_owned(), Some(PermissionMode::Yolo))),
            "{modes:?}"
        );
        anyhow::ensure!(
            !events.iter().any(|e| matches!(e, AdapterEvent::PermissionRequest { .. })),
            "a yolo-only agent asks nothing: {events:#?}"
        );
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn a_missing_login_is_an_actionable_spawn_failure() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["authRequired"] = json!(true);
        h.spawn(&script, None, "x").await;
        let events = h
            .until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(30))
            .await?;
        let Some(AdapterEvent::SessionEnded { reason: EndReason::SpawnFailed { detail }, .. }) =
            events.last()
        else {
            anyhow::bail!("expected SpawnFailed, got {events:#?}");
        };
        anyhow::ensure!(
            detail.contains("not logged in") && detail.contains("run `fake-acp-agent` once on"),
            "{detail}"
        );
        let (ok, error) =
            command_result(&events, SPAWN).ok_or_else(|| anyhow::anyhow!("no spawn result"))?;
        anyhow::ensure!(!ok && error.as_deref() == Some(detail.as_str()), "{error:?}");
        h.finish().await;
        Ok(())
    }

    /// An Interrupt handled before the turn's `active` status still cancels it.
    ///
    /// That is the window where `session/cancel` could overtake the prompt.
    pub async fn an_interrupt_right_behind_a_prompt_still_cancels_it() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("stall");
        h.spawn(&script, None, "first").await;
        let events = h
            .until(
                |e| matches!(e, AdapterEvent::Status { tempo: Some(t), .. } if t == "active"),
                Duration::from_secs(30),
            )
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let interrupt = |command_id| AdapterCommand::Interrupt {
            local_id: local_id.clone(),
            command_id: Some(command_id),
        };
        h.send(interrupt(INTERRUPT)).await;
        h.until(is_idle, Duration::from_secs(30)).await?;
        for round in 0..5 {
            let id = uuid::Uuid::new_v4();
            h.reply(&local_id, &format!("again {round}")).await;
            h.send(interrupt(id)).await;
            let rest = h.until(is_idle, Duration::from_secs(30)).await?;
            anyhow::ensure!(
                command_result(&rest, id) == Some((true, None)),
                "round {round}: interrupt acked: {rest:#?}"
            );
            anyhow::ensure!(
                matches!(rest.last(), Some(AdapterEvent::Status { detail: Some(d), .. }) if d == "turn interrupted"),
                "round {round}: the prompt it trailed was cancelled: {rest:#?}"
            );
        }
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn interrupt_cancels_a_stalled_turn() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        let mut script = full_script();
        script["turn"] = json!("stall");
        h.spawn(&script, None, "hang").await;
        let events = h
            .until(
                |e| matches!(e, AdapterEvent::Status { tempo: Some(t), .. } if t == "active"),
                Duration::from_secs(30),
            )
            .await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let held = cctui_daemon::selfupdate::BusyTurn::held;
        anyhow::ensure!(held() > 0, "a turn at work holds the daemon update");
        h.send(AdapterCommand::Interrupt {
            local_id: local_id.clone(),
            command_id: Some(INTERRUPT),
        })
        .await;
        let rest = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(held() == 0, "an ended turn lets the daemon update go on");
        anyhow::ensure!(
            command_result(&rest, INTERRUPT) == Some((true, None)),
            "interrupt acked: {rest:#?}"
        );
        anyhow::ensure!(
            matches!(rest.last(), Some(AdapterEvent::Status { detail: Some(d), .. }) if d == "turn interrupted"),
            "cancelled stop reason: {rest:#?}"
        );
        anyhow::ensure!(
            messages(&rest, "assistant").iter().any(|m| m["content"] == "Hello world: hang"),
            "the partial message is flushed at turn end: {rest:#?}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn config_options_populate_the_catalog_and_set_model_round_trips()
    -> anyhow::Result<()> {
        catalog_scenarios::config_options().await
    }

    pub async fn legacy_models_populate_the_catalog_and_set_model_round_trips() -> anyhow::Result<()>
    {
        catalog_scenarios::legacy().await
    }

    pub async fn a_reexec_reattaches_through_session_resume() -> anyhow::Result<()> {
        let mut script = full_script();
        script["capabilities"] = json!({ "resume": true });
        super::durable::reattach(&script, "session/resume").await
    }

    pub async fn a_reexec_reattaches_through_session_load_without_replaying_rows()
    -> anyhow::Result<()> {
        let mut script = full_script();
        script["capabilities"] = json!({ "loadSession": true });
        super::durable::reattach(&script, "session/load").await
    }

    pub async fn an_agent_that_cannot_resume_ends_the_session_as_not_resumable()
    -> anyhow::Result<()> {
        super::durable::not_resumable().await
    }

    pub async fn diagnose_carries_agent_info_and_the_rings() -> anyhow::Result<()> {
        let mut h = start(&FAKE_ROW, &exe());
        h.spawn(&full_script(), Some(PermissionMode::Auto), "ping").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id = started(&events).unwrap().to_owned();
        h.send(AdapterCommand::Diagnose { local_id: local_id.clone(), request_id: DIAGNOSE }).await;
        let diag = h
            .until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
            .await?;
        let Some(AdapterEvent::Diagnose { report, request_id, .. }) = diag.last() else {
            unreachable!()
        };
        anyhow::ensure!(*request_id == DIAGNOSE);
        anyhow::ensure!(report.adapter == "fake-acp");
        let acp = report.acp.as_ref().ok_or_else(|| anyhow::anyhow!("no acp section"))?;
        anyhow::ensure!(acp.agent_version.as_deref() == Some("9.9.9"), "{acp:#?}");
        anyhow::ensure!(acp.agent_name.as_deref() == Some("fake-acp"), "{acp:#?}");
        anyhow::ensure!(acp.live && acp.turn_status == "idle", "{acp:#?}");
        anyhow::ensure!(acp.current_mode.as_deref() == Some("autoEdit"), "{acp:#?}");
        anyhow::ensure!(acp.available_modes == ["default", "autoEdit", "yolo"], "{acp:#?}");
        anyhow::ensure!(acp.last_cost_usd == Some(0.0042), "{acp:#?}");
        anyhow::ensure!(
            acp.rpc_tail.iter().any(|f| f.label == "initialize" && f.direction == "out"),
            "{:#?}",
            acp.rpc_tail
        );
        anyhow::ensure!(
            acp.rpc_tail.iter().any(|f| f.label == "session/update" && f.direction == "in"),
            "{:#?}",
            acp.rpc_tail
        );
        anyhow::ensure!(
            acp.stderr_tail.iter().any(|l| l.line.contains("fake-acp: starting")),
            "{:#?}",
            acp.stderr_tail
        );
        anyhow::ensure!(
            report.permission_mode.value.as_deref() == Some("autoEdit"),
            "{:?}",
            report.permission_mode
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }
}

mod durable {
    use super::{
        AdapterEvent, DIAGNOSE, Duration, EndReason, PermissionMode, REPLY, SPAWN, Value, argv_row,
        command_result, full_script, is_idle, messages, start, started,
    };

    fn spawn_spec(
        h: &super::Harness,
        mode: Option<PermissionMode>,
    ) -> cctui_proto::adapter::SessionSpec {
        let mut spec = h.spec(&Value::Null, mode, "ping");
        spec.env.clear();
        spec
    }

    fn started_at(events: &[AdapterEvent]) -> Option<u64> {
        events.iter().find_map(|e| match e {
            AdapterEvent::SessionStarted { meta, .. } => meta.extra["started_at_ms"].as_u64(),
            _ => None,
        })
    }

    fn texts(events: &[AdapterEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::Message { payload, .. } => {
                    payload["content"].as_str().map(str::to_owned)
                }
                _ => None,
            })
            .collect()
    }

    pub async fn reattach(script: &Value, method: &str) -> anyhow::Result<()> {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let mut h = start(argv_row(script), &exe);
        let spec = spawn_spec(&h, Some(PermissionMode::Auto));
        h.send(cctui_proto::adapter::AdapterCommand::Spawn {
            spec,
            command_id: Some(SPAWN),
            session_id: None,
        })
        .await;
        let first = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id = started(&first)
            .ok_or_else(|| anyhow::anyhow!("no SessionStarted: {first:#?}"))?
            .to_owned();
        let born = started_at(&first).ok_or_else(|| anyhow::anyhow!("no start time"))?;
        let pid = h.agent_pid(&local_id).await?;
        anyhow::ensure!(h.store.get(&local_id).is_some(), "a live session is recorded");

        let mut h = h.restart(pid).await?;
        let mut back = h
            .until(|e| matches!(e, AdapterEvent::SessionStarted { .. }), Duration::from_secs(30))
            .await?;
        anyhow::ensure!(
            started(&back) == Some(local_id.as_str()),
            "same session listed: {back:#?}"
        );
        anyhow::ensure!(started_at(&back) == Some(born), "start time survives: {back:#?}");
        anyhow::ensure!(
            !back.iter().any(|e| matches!(e, AdapterEvent::SessionEnded { .. })),
            "not ended: {back:#?}"
        );
        // The session is listed before the agent has been spoken to.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let report = loop {
            h.send(cctui_proto::adapter::AdapterCommand::Diagnose {
                local_id: local_id.clone(),
                request_id: DIAGNOSE,
            })
            .await;
            back.extend(
                h.until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
                    .await?,
            );
            let Some(AdapterEvent::Diagnose { report, .. }) = back.pop() else { unreachable!() };
            let settled = report.acp.as_ref().is_some_and(|acp| {
                acp.current_mode.as_deref() == Some("autoEdit")
                    && acp.rpc_tail.iter().any(|f| f.label == "session/set_mode")
            });
            if settled || tokio::time::Instant::now() >= deadline {
                break report;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let acp = report.acp.as_ref().ok_or_else(|| anyhow::anyhow!("no acp section"))?;
        anyhow::ensure!(acp.agent_pid.is_some_and(|p| p != pid), "a fresh agent: {acp:#?}");
        anyhow::ensure!(
            acp.rpc_tail.iter().any(|f| f.label == method && f.direction == "out"),
            "re-attached with {method}: {:#?}",
            acp.rpc_tail
        );
        anyhow::ensure!(
            !acp.rpc_tail.iter().any(|f| f.label == "session/new"),
            "no new session: {:#?}",
            acp.rpc_tail
        );
        anyhow::ensure!(
            acp.rpc_tail.iter().any(|f| f.label == "session/set_mode" && f.direction == "out"),
            "the permission mode is re-applied: {:#?}",
            acp.rpc_tail
        );
        anyhow::ensure!(acp.current_mode.as_deref() == Some("autoEdit"), "{acp:#?}");

        h.reply(&local_id, "again").await;
        let second = h.until(is_idle, Duration::from_secs(30)).await?;
        anyhow::ensure!(command_result(&second, REPLY) == Some((true, None)), "{second:#?}");
        let mut rows = texts(&back);
        rows.extend(texts(&second));
        let assistant: Vec<&Value> = messages(&second, "assistant");
        anyhow::ensure!(
            assistant.len() == 1 && assistant[0]["content"] == "Hello world: again",
            "exactly the follow-up's answer: {assistant:#?}"
        );
        anyhow::ensure!(
            !rows.iter().any(|t| t.contains("replayed") || t.contains("ping")),
            "no earlier row re-emitted: {rows:#?}"
        );
        h.send(cctui_proto::adapter::AdapterCommand::Kill {
            local_id: local_id.clone(),
            signal: None,
        })
        .await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        anyhow::ensure!(h.store.get(&local_id).is_none(), "a killed session is forgotten");
        h.finish().await;
        Ok(())
    }

    pub async fn not_resumable() -> anyhow::Result<()> {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let mut h = start(argv_row(&full_script()), &exe);
        let spec = spawn_spec(&h, None);
        h.send(cctui_proto::adapter::AdapterCommand::Spawn {
            spec,
            command_id: Some(SPAWN),
            session_id: None,
        })
        .await;
        let first = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id =
            started(&first).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let pid = h.agent_pid(&local_id).await?;
        let mut h = h.restart(pid).await?;
        let events = h
            .until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(30))
            .await?;
        let Some(AdapterEvent::SessionEnded {
            local_id: ended,
            reason: EndReason::ResumeFailed { detail },
        }) = events.last()
        else {
            anyhow::bail!("expected ResumeFailed: {events:#?}");
        };
        anyhow::ensure!(*ended == local_id, "{ended}");
        anyhow::ensure!(detail.contains("not resumable"), "{detail}");
        anyhow::ensure!(started(&events).is_none(), "never listed again: {events:#?}");
        anyhow::ensure!(h.store.get(&local_id).is_none(), "dropped from the registry");
        h.finish().await;
        Ok(())
    }
}

mod catalog_scenarios {
    use super::{
        AdapterCommand, AdapterEvent, DIAGNOSE, Duration, FAKE_ROW, Uuid, Value, command_result,
        full_script, is_idle, json, start, started,
    };

    const SET_MODEL: Uuid = Uuid::from_u128(0x55);

    fn config_options_json() -> Value {
        json!([
            {
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "flash",
                "options": [
                    { "value": "pro", "name": "Pro" },
                    { "value": "flash", "name": "Flash", "description": "fast" },
                ],
            },
            {
                "id": "thinking", "name": "Thinking level", "category": "thought_level", "type": "select",
                "currentValue": "medium",
                "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }],
            },
        ])
    }

    fn legacy_models() -> Value {
        json!({
            "currentModelId": "gemini-2.5-pro",
            "availableModels": [
                { "modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro" },
                { "modelId": "gemini-2.5-flash", "name": "Gemini 2.5 Flash" },
            ],
        })
    }

    fn catalogs(events: &[AdapterEvent]) -> Vec<&cctui_proto::codex_catalog::CodexModelCatalog> {
        events
            .iter()
            .filter_map(|e| match e {
                AdapterEvent::HarnessModels { adapter_id, catalog }
                    if adapter_id == FAKE_ROW.id =>
                {
                    Some(catalog)
                }
                _ => None,
            })
            .collect()
    }

    pub async fn run(
        script: Value,
        expect_ids: &[&str],
        initial: &str,
        switch_to: &str,
        effort: Option<&str>,
    ) -> anyhow::Result<()> {
        let exe = std::env::current_exe().unwrap().display().to_string();
        let mut h = start(&FAKE_ROW, &exe);
        h.spawn(&script, None, "ping").await;
        let events = h.until(is_idle, Duration::from_secs(30)).await?;
        let local_id =
            started(&events).ok_or_else(|| anyhow::anyhow!("no SessionStarted"))?.to_owned();
        let first = catalogs(&events);
        anyhow::ensure!(!first.is_empty(), "a HarnessModels event at spawn: {events:#?}");
        let ids: Vec<&str> = first[0].models.iter().map(|m| m.id.as_str()).collect();
        anyhow::ensure!(ids == expect_ids, "catalog ids {ids:?} != {expect_ids:?}");
        anyhow::ensure!(
            first[0].models.iter().any(|m| m.is_default && m.id == initial),
            "the current model is the default: {:#?}",
            first[0]
        );
        anyhow::ensure!(
            events
                .iter()
                .any(|e| matches!(e, AdapterEvent::SessionModel { model, .. } if model == initial)),
            "session model reported: {events:#?}"
        );
        h.send(AdapterCommand::SetModel {
            local_id: local_id.clone(),
            model: Some(switch_to.to_owned()),
            effort: effort.map(str::to_owned),
            command_id: Some(SET_MODEL),
        })
        .await;
        let rest = h
            .until(|e| matches!(e, AdapterEvent::CommandResult { command_id, .. } if *command_id == SET_MODEL), Duration::from_secs(15))
            .await?;
        anyhow::ensure!(
            command_result(&rest, SET_MODEL) == Some((true, None)),
            "set_model acked: {rest:#?}"
        );
        anyhow::ensure!(
            rest.iter().any(
                |e| matches!(e, AdapterEvent::Status { model: Some(m), .. } if m == switch_to)
            ),
            "the new model is reported on the card: {rest:#?}"
        );
        let after = catalogs(&rest);
        anyhow::ensure!(
            after
                .last()
                .is_some_and(|c| c.models.iter().any(|m| m.is_default && m.id == switch_to)),
            "the catalog is re-reported with the new default: {after:#?}"
        );
        if let Some(effort) = effort {
            anyhow::ensure!(
                after.last().is_some_and(|c| c.models[0].default_effort == effort),
                "the effort travels with the catalog: {after:#?}"
            );
        }
        h.send(AdapterCommand::Diagnose { local_id: local_id.clone(), request_id: DIAGNOSE }).await;
        let diag = h
            .until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
            .await?;
        let Some(AdapterEvent::Diagnose { report, .. }) = diag.last() else { unreachable!() };
        anyhow::ensure!(
            report.acp.as_ref().and_then(|a| a.model.as_deref()) == Some(switch_to),
            "diagnose shows the switched model: {:#?}",
            report.acp
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    pub async fn config_options() -> anyhow::Result<()> {
        let mut script = full_script();
        script["configOptions"] = config_options_json();
        run(script, &["pro", "flash"], "flash", "pro", Some("high")).await
    }

    pub async fn legacy() -> anyhow::Result<()> {
        let mut script = full_script();
        script["models"] = legacy_models();
        run(
            script,
            &["gemini-2.5-pro", "gemini-2.5-flash"],
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            None,
        )
        .await
    }
}

/// `--ignored`: a real `opencode acp` on a free Zen model. Needs opencode on
/// `PATH` (or `CCTUI_ACP_REAL_BIN`) and a login; `CCTUI_ACP_REAL_MODEL`
/// names the model.
mod real_agent {
    use super::{
        AdapterCommand, AdapterEvent, AgentRow, BTreeMap, DIAGNOSE, Duration, ModeTable, REPLY,
        SPAWN, Value, command_result, is_idle, messages, pid_alive, start, started, tool_uses,
    };

    static OPENCODE_ROW: AgentRow = AgentRow {
        id: "opencode-acp-probe",
        label: "opencode over ACP (probe)",
        bin: "opencode",
        login: "opencode",
        args: &["acp"],
        update: None,
        modes: ModeTable { ask: None, auto: None, yolo: None, whip: None },
        legacy_models: false,
        context_file: "",
        auth_env: &[],
        model_env: None,
    };

    pub async fn run() -> anyhow::Result<()> {
        let bin = std::env::var("CCTUI_ACP_REAL_BIN").unwrap_or_else(|_| "opencode".to_owned());
        let mut h = start(&OPENCODE_ROW, &bin);
        let mut spec = h.spec(&Value::Null, None, "Reply with the single word: pong");
        spec.env.clear();
        spec.model = std::env::var("CCTUI_ACP_REAL_MODEL").ok();
        h.commands
            .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
            .await
            .unwrap();
        let events = h.until(is_idle, Duration::from_mins(3)).await?;
        let local_id = started(&events)
            .ok_or_else(|| anyhow::anyhow!("no SessionStarted: {events:#?}"))?
            .to_owned();
        anyhow::ensure!(
            !messages(&events, "assistant").is_empty(),
            "an assistant message: {events:#?}"
        );
        anyhow::ensure!(
            matches!(events.last(), Some(AdapterEvent::Status { detail: None, .. })),
            "stopReason end_turn: {:?}",
            events.last()
        );
        anyhow::ensure!(
            events.iter().any(|e| matches!(e, AdapterEvent::TokenUsage { .. })),
            "token usage: {events:#?}"
        );
        h.send(AdapterCommand::Diagnose { local_id: local_id.clone(), request_id: DIAGNOSE }).await;
        let diag = h
            .until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(10))
            .await?;
        let Some(AdapterEvent::Diagnose { report, .. }) = diag.last() else { unreachable!() };
        let acp = report.acp.as_ref().ok_or_else(|| anyhow::anyhow!("no acp section"))?;
        anyhow::ensure!(acp.last_cost_usd.is_some(), "a usage_update with cost: {acp:#?}");
        anyhow::ensure!(acp.agent_version.is_some(), "agentInfo.version: {acp:#?}");
        h.send(AdapterCommand::Reply {
            local_id: local_id.clone(),
            recover_auth: false,
            text: "And now: ping".to_owned(),
            ask_picks: None,
            env: BTreeMap::new(),
            command_id: Some(REPLY),
            turn_id: None,
            prompt_id: None,
        })
        .await;
        let second = h.until(is_idle, Duration::from_mins(3)).await?;
        anyhow::ensure!(command_result(&second, REPLY) == Some((true, None)), "{second:#?}");
        std::fs::write(
            std::path::Path::new(&h.cwd).join("secret.txt"),
            "the codeword is MARMALADE\n",
        )?;
        h.send(AdapterCommand::Reply {
            local_id: local_id.clone(),
            recover_auth: false,
            text: "Use your file-read tool on secret.txt in the working directory and tell me the codeword.".to_owned(),
            ask_picks: None,
            env: BTreeMap::new(),
            command_id: None,
            turn_id: None,
            prompt_id: None,
        })
        .await;
        let third = h.until(is_idle, Duration::from_mins(3)).await?;
        anyhow::ensure!(
            tool_uses(&third, "tool_call")
                .iter()
                .any(|t| t["input"].as_object().is_some_and(|m| !m.is_empty())),
            "a tool call with its input: {third:#?}"
        );
        anyhow::ensure!(
            messages(&third, "assistant").iter().any(|m| m.to_string().contains("MARMALADE")),
            "the codeword in the answer: {third:#?}"
        );
        for e in &third {
            if let AdapterEvent::ToolUse { payload, .. } | AdapterEvent::Message { payload, .. } = e
            {
                println!("    {payload}");
            }
        }
        let pid = acp.agent_pid.ok_or_else(|| anyhow::anyhow!("no agent pid: {acp:#?}"))?;
        let pid = i32::try_from(pid)?;
        anyhow::ensure!(pid_alive(pid), "agent alive before kill");
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        anyhow::ensure!(!pid_alive(pid), "agent pid {pid} survived the kill");
        h.finish().await;
        Ok(())
    }
    /// Resume in a fresh agent process continues the conversation: the
    /// codeword only exists in the turn the first process ran.
    pub async fn resume() -> anyhow::Result<()> {
        let bin = std::env::var("CCTUI_ACP_REAL_BIN").unwrap_or_else(|_| "opencode".to_owned());
        let mut h = start(&OPENCODE_ROW, &bin);
        let mut spec = h.spec(
            &Value::Null,
            None,
            "Remember this codeword for later: PAPAYA-42. Reply with just: noted",
        );
        spec.env.clear();
        spec.model = std::env::var("CCTUI_ACP_REAL_MODEL").ok();
        h.send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None }).await;
        let first = h.until(is_idle, Duration::from_mins(3)).await?;
        let local_id = started(&first)
            .ok_or_else(|| anyhow::anyhow!("no SessionStarted: {first:#?}"))?
            .to_owned();
        let pid = h.agent_pid(&local_id).await?;
        let mut h = h.restart(pid).await?;
        let back = h
            .until(
                |e| {
                    matches!(
                        e,
                        AdapterEvent::SessionStarted { .. } | AdapterEvent::SessionEnded { .. }
                    )
                },
                Duration::from_mins(2),
            )
            .await?;
        anyhow::ensure!(started(&back) == Some(local_id.as_str()), "re-attached: {back:#?}");
        let report = h.diagnose(&local_id).await?;
        let acp = report.acp.as_ref().ok_or_else(|| anyhow::anyhow!("no acp section"))?;
        let method = acp
            .rpc_tail
            .iter()
            .find(|f| {
                f.direction == "out" && (f.label == "session/resume" || f.label == "session/load")
            })
            .map(|f| f.label.clone());
        println!("    re-attached through {method:?}");
        h.reply(&local_id, "What was the codeword I asked you to remember? Reply with it only.")
            .await;
        let second = h.until(is_idle, Duration::from_mins(3)).await?;
        anyhow::ensure!(command_result(&second, REPLY) == Some((true, None)), "{second:#?}");
        let answer: Vec<&Value> = messages(&second, "assistant");
        println!("    answer: {answer:?}");
        anyhow::ensure!(
            answer.iter().any(|m| m.to_string().contains("PAPAYA-42")),
            "the resumed session remembers the codeword: {second:#?}"
        );
        anyhow::ensure!(
            !messages(&second, "user")
                .iter()
                .any(|m| m.to_string().contains("Remember this codeword")),
            "the first prompt is not replayed into the transcript: {second:#?}"
        );
        h.send(AdapterCommand::Kill { local_id, signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The CctuiAgent relay, end to end against a recording server
// ---------------------------------------------------------------------------

mod relay {
    use super::{
        Duration, MACHINE_KEY, PermissionMode, SPAWN, ServerClient, SessionStore, Value, argv_row,
        command_result, is_idle, json, messages, start_in, started,
    };
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    const REFUSAL: &str = "refused by the recording server";

    /// A daemon API that grants spawn rights, then records and refuses every
    /// `spawn-child` so the call returns without a child to follow.
    async fn recording_server() -> (String, mpsc::UnboundedReceiver<(String, Value)>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, tx.clone()));
            }
        });
        (url, rx)
    }

    async fn answer(stream: tokio::net::TcpStream, seen: mpsc::UnboundedSender<(String, Value)>) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).await.is_err() {
            return;
        }
        let mut length = 0;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).await.unwrap_or(0) == 0 || header.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body).await;
        let target = request_line.split_whitespace().nth(1).unwrap_or_default();
        let path = target.split('?').next().unwrap_or_default().to_owned();
        let (status, reply) = if path.ends_with("/gateway-env") {
            (
                "200 OK",
                json!({ "account_bound": false, "spawn_capability": { "adapters": ["claude-code"] } }),
            )
        } else if path.ends_with("/spawn-child") {
            ("403 Forbidden", json!({ "error": REFUSAL }))
        } else {
            ("404 Not Found", json!({}))
        };
        let _ = seen.send((path, serde_json::from_slice(&body).unwrap_or(Value::Null)));
        let reply = reply.to_string();
        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = reader.into_inner().write_all(response.as_bytes()).await;
    }

    fn spawn_children(seen: &mut mpsc::UnboundedReceiver<(String, Value)>) -> Vec<(String, Value)> {
        std::iter::from_fn(|| seen.try_recv().ok())
            .filter(|(path, _)| path.ends_with("/spawn-child"))
            .collect()
    }

    fn relayed(events: &[cctui_proto::adapter::AdapterEvent]) -> anyhow::Result<()> {
        let assistant = messages(events, "assistant");
        anyhow::ensure!(
            assistant.iter().any(|m| m["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("relay: ") && t.contains(REFUSAL))),
            "the server's answer travels back through the relay: {assistant:#?}"
        );
        Ok(())
    }

    pub async fn run(reattach: bool) -> anyhow::Result<()> {
        let (url, mut seen) = recording_server().await;
        let server = ServerClient::new(url);
        let stop = CancellationToken::new();
        let sock = cctui_daemon::agenttool::socket_for_launch().to_path_buf();
        let listening = tokio::spawn(cctui_daemon::agenttool::serve(
            sock.clone(),
            server.clone(),
            MACHINE_KEY.to_owned(),
            stop.clone(),
        ));
        // The agent calls as soon as it runs; the socket must be there first.
        tokio::time::timeout(Duration::from_secs(30), async {
            while tokio::net::UnixStream::connect(&sock).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;

        let script = json!({ "turn": "relay", "capabilities": { "resume": true } });
        let exe = std::env::current_exe().unwrap().display().to_string();
        let tmp = tempfile::tempdir()?;
        let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
        let mut h = start_in(argv_row(&script), &exe, tmp, store, Some(server));
        h.spawn(&script, Some(PermissionMode::Auto), "spawn a child").await;
        let events = h.until(is_idle, Duration::from_secs(45)).await?;
        let local_id = started(&events)
            .ok_or_else(|| anyhow::anyhow!("no SessionStarted: {events:#?}"))?
            .to_owned();
        anyhow::ensure!(command_result(&events, SPAWN) == Some((true, None)), "{events:#?}");
        relayed(&events)?;
        let calls = spawn_children(&mut seen);
        anyhow::ensure!(calls.len() == 1, "one spawn-child reached the server: {calls:#?}");
        let (path, body) = &calls[0];
        anyhow::ensure!(
            path == &format!("/api/v1/daemon/sessions/{local_id}/spawn-child"),
            "the launch key resolves onto the agent's session id: {path}"
        );
        anyhow::ensure!(
            body["prompt"] == "hello child" && body["adapter"] == "claude-code",
            "{body:#}"
        );
        anyhow::ensure!(
            h.store.get(&local_id).is_some_and(|r| r.spawn_relay),
            "the record remembers the relay for a re-attach"
        );

        if reattach {
            let pid = h.agent_pid(&local_id).await?;
            h = h.restart(pid).await?;
            h.until(
                |e| matches!(e, cctui_proto::adapter::AdapterEvent::SessionStarted { .. }),
                Duration::from_secs(30),
            )
            .await?;
            h.reply(&local_id, "again").await;
            let events = h.until(is_idle, Duration::from_secs(45)).await?;
            relayed(&events)?;
            let calls = spawn_children(&mut seen);
            anyhow::ensure!(
                calls.len() == 1
                    && calls[0].0 == format!("/api/v1/daemon/sessions/{local_id}/spawn-child"),
                "the re-attached agent reaches the server through a re-declared relay: {calls:#?}"
            );
        }
        h.finish().await;
        stop.cancel();
        // The next test serves the same path: this one must have let go of it.
        let _ = tokio::time::timeout(Duration::from_secs(10), listening).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Restores racing each other and a server that never answers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Gateway binding: the launch env an account-bound ACP agent gets
// ---------------------------------------------------------------------------

mod gateway {
    use super::{
        AdapterCommand, AdapterEvent, AgentRow, Duration, SPAWN, ServerClient, SessionStore, Value,
        argv_row, command_result, is_idle, json, messages, start_in, started,
    };
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A daemon API whose `gateway-env` answer is fixed.
    pub async fn gateway_env_server(reply: Value) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let reply = reply.to_string();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    let mut request_line = String::new();
                    let _ = reader.read_line(&mut request_line).await;
                    let mut line = String::new();
                    while reader.read_line(&mut line).await.unwrap_or(0) > 0
                        && !line.trim().is_empty()
                    {
                        line.clear();
                    }
                    let path = request_line.split_whitespace().nth(1).unwrap_or_default();
                    let (status, body) =
                        if path.split('?').next().unwrap_or_default().ends_with("/gateway-env") {
                            ("200 OK", reply)
                        } else {
                            ("404 Not Found", "{}".to_owned())
                        };
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = reader.into_inner().write_all(response.as_bytes()).await;
                });
            }
        });
        url
    }

    /// The fake agent under a registered row's id, so the gateway alias map
    /// and the model env apply to it.
    fn as_agent(id: &'static str, script: &Value) -> &'static AgentRow {
        let row = argv_row(script);
        let model_env = cctui_daemon::adapters::acp::rows::row(id).and_then(|r| r.model_env);
        Box::leak(Box::new(AgentRow { id, model_env, ..*row }))
    }

    pub async fn fails_closed() -> anyhow::Result<()> {
        let url = gateway_env_server(json!({ "account_bound": true, "env": {} })).await;
        let script = super::full_script();
        let exe = std::env::current_exe().unwrap().display().to_string();
        let tmp = tempfile::tempdir()?;
        let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
        let mut h =
            start_in(as_agent("qwen", &script), &exe, tmp, store, Some(ServerClient::new(url)));
        let spec = h.spec(&script, None, "hello");
        h.commands
            .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
            .await
            .unwrap();
        let events = h
            .until(|e| matches!(e, AdapterEvent::CommandResult { .. }), Duration::from_secs(30))
            .await?;
        let (ok, error) =
            command_result(&events, SPAWN).ok_or_else(|| anyhow::anyhow!("no spawn result"))?;
        anyhow::ensure!(!ok, "an account-bound launch with no gateway env must not start");
        let error = error.unwrap_or_default();
        anyhow::ensure!(
            error.contains("account-bound") && error.contains("qwen"),
            "the refusal names the binding and the agent: {error}"
        );
        anyhow::ensure!(started(&events).is_none(), "no agent was launched: {events:#?}");
        h.finish().await;
        Ok(())
    }

    pub async fn goose_aliases() -> anyhow::Result<()> {
        let url = gateway_env_server(json!({
            "account_bound": true,
            "env": { "OPENAI_BASE_URL": "https://gw.test/gateway/openai", "OPENAI_API_KEY": "cctui_s_tok" },
        }))
        .await;
        let mut script = super::full_script();
        script["echoEnv"] = json!([
            "GOOSE_PROVIDER",
            "OPENAI_HOST",
            "OPENAI_BASE_PATH",
            "OPENAI_API_KEY",
            "GOOSE_MODEL"
        ]);
        let exe = std::env::current_exe().unwrap().display().to_string();
        let tmp = tempfile::tempdir()?;
        let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
        let mut h =
            start_in(as_agent("goose", &script), &exe, tmp, store, Some(ServerClient::new(url)));
        let mut spec = h.spec(&script, None, "hello");
        spec.model = Some("gpt-5.4-mini".to_owned());
        h.commands
            .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
            .await
            .unwrap();
        let events = h.until(is_idle, Duration::from_secs(45)).await?;
        anyhow::ensure!(command_result(&events, SPAWN) == Some((true, None)), "{events:#?}");
        let assistant = messages(&events, "assistant");
        let text = assistant.iter().filter_map(|m| m["text"].as_str()).collect::<String>();
        for expected in [
            "GOOSE_PROVIDER=openai",
            "OPENAI_HOST=https://gw.test/gateway/openai",
            "OPENAI_BASE_PATH=chat/completions",
            "OPENAI_API_KEY=cctui_s_tok",
            "GOOSE_MODEL=gpt-5.4-mini",
        ] {
            anyhow::ensure!(
                text.contains(expected),
                "{expected} missing from the agent env: {text}"
            );
        }
        h.finish().await;
        Ok(())
    }

    /// An unbound gemini or antigravity launch runs on its own login: the
    /// Vertex selection and project settings reach the agent alongside the
    /// credential that goes with them.
    pub async fn vertex_settings() -> anyhow::Result<()> {
        const VERTEX: [(&str, &str); 4] = [
            ("GOOGLE_CLOUD_PROJECT", "proj-1"),
            ("GOOGLE_CLOUD_LOCATION", "us-central1"),
            ("GOOGLE_GENAI_USE_VERTEXAI", "true"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/tmp/adc.json"),
        ];
        for agent in ["gemini", "antigravity"] {
            let mut script = super::full_script();
            script["echoEnv"] = json!(VERTEX.map(|(k, _)| k));
            let exe = std::env::current_exe().unwrap().display().to_string();
            let tmp = tempfile::tempdir()?;
            let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
            let mut h = start_in(as_agent(agent, &script), &exe, tmp, store, None);
            let mut spec = h.spec(&script, None, "hello");
            spec.env.extend(VERTEX.map(|(k, v)| (k.to_owned(), v.to_owned())));
            h.commands
                .send(AdapterCommand::Spawn { spec, command_id: Some(SPAWN), session_id: None })
                .await
                .unwrap();
            let events = h.until(is_idle, Duration::from_secs(45)).await?;
            anyhow::ensure!(command_result(&events, SPAWN) == Some((true, None)), "{events:#?}");
            let assistant = messages(&events, "assistant");
            let text = assistant.iter().filter_map(|m| m["text"].as_str()).collect::<String>();
            for (key, value) in VERTEX {
                anyhow::ensure!(
                    text.contains(&format!("{key}={value}")),
                    "{agent}: {key} missing from the agent env: {text}"
                );
            }
            h.finish().await;
        }
        Ok(())
    }
}

mod restores {
    use super::{
        AdapterCommand, AdapterEvent, BTreeMap, DIAGNOSE, Duration, ServerClient, SessionStore,
        argv_row, full_script, json, start_in,
    };
    use cctui_daemon::adapters::acp::persist::Record;
    use std::sync::Arc;

    const RECORDED: &str = "fake-session-1";

    fn recorded_store(adapter: &str, tmp: &tempfile::TempDir) -> Arc<SessionStore> {
        let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
        store.upsert(
            RECORDED,
            Record {
                adapter: adapter.to_owned(),
                key: String::new(),
                cwd: tmp.path().display().to_string(),
                model: None,
                effort: None,
                permission_mode: None,
                parent_local_id: None,
                started_at_ms: 1,
                spawn_relay: false,
            },
        );
        store
    }

    fn resume() -> AdapterCommand {
        AdapterCommand::Resume {
            local_id: RECORDED.to_owned(),
            working_dir: None,
            env: BTreeMap::new(),
            command_id: None,
        }
    }

    pub async fn concurrent_resumes() -> anyhow::Result<()> {
        let mut script = full_script();
        script["capabilities"] = json!({ "resume": true });
        let row = argv_row(&script);
        let exe = std::env::current_exe().unwrap().display().to_string();
        let tmp = tempfile::tempdir()?;
        let store = recorded_store(row.id, &tmp);
        let mut h = start_in(row, &exe, tmp, store, None);
        h.send(resume()).await;
        h.send(resume()).await;
        h.until(|e| matches!(e, AdapterEvent::SessionStarted { .. }), Duration::from_secs(30))
            .await?;
        while let Ok(Some(evt)) =
            tokio::time::timeout(Duration::from_secs(3), h.events.recv()).await
        {
            anyhow::ensure!(
                !matches!(evt, AdapterEvent::SessionStarted { .. }),
                "one restore at a time, not one per resume: {evt:#?}"
            );
        }
        let report = h.diagnose(RECORDED).await?;
        anyhow::ensure!(report.acp.as_ref().is_some_and(|a| a.live), "{report:#?}");
        h.send(AdapterCommand::Kill { local_id: RECORDED.to_owned(), signal: None }).await;
        h.until(|e| matches!(e, AdapterEvent::SessionEnded { .. }), Duration::from_secs(15))
            .await?;
        h.finish().await;
        Ok(())
    }

    /// The end of a session removes its record: the server's word is left.
    pub async fn resumed_mode() -> anyhow::Result<()> {
        let mut script = full_script();
        script["capabilities"] = json!({ "resume": true });
        let row = argv_row(&script);
        let exe = std::env::current_exe().unwrap().display().to_string();
        for (told, want) in [
            (json!({ "account_bound": false, "permission_mode": "yolo" }), "yolo"),
            (json!({ "account_bound": false, "permission_mode": "auto" }), "autoEdit"),
            (json!({ "account_bound": false }), "default"),
        ] {
            let tmp = tempfile::tempdir()?;
            let store = Arc::new(SessionStore::at(tmp.path().join("acp-sessions.json")));
            let server = ServerClient::new(super::gateway::gateway_env_server(told).await);
            let mut h = start_in(row, &exe, tmp, store, Some(server));
            h.send(AdapterCommand::Resume {
                local_id: RECORDED.to_owned(),
                working_dir: Some(h.cwd.clone()),
                env: BTreeMap::new(),
                command_id: None,
            })
            .await;
            h.until(|e| matches!(e, AdapterEvent::SessionStarted { .. }), Duration::from_secs(30))
                .await?;
            let report = h.diagnose(RECORDED).await?;
            let acp = report.acp.as_ref().ok_or_else(|| anyhow::anyhow!("no acp section"))?;
            anyhow::ensure!(
                acp.rpc_tail.iter().any(|f| f.label == "session/set_mode" && f.direction == "out"),
                "{want} is applied: {:#?}",
                acp.rpc_tail
            );
            anyhow::ensure!(acp.current_mode.as_deref() == Some(want), "{want}: {acp:#?}");
            h.finish().await;
        }
        Ok(())
    }

    /// Accepts every connection and never answers.
    async fn silent_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _held = stream;
                    std::future::pending::<()>().await;
                });
            }
        });
        url
    }

    pub async fn hung_server() -> anyhow::Result<()> {
        let row = argv_row(&full_script());
        let exe = std::env::current_exe().unwrap().display().to_string();
        let tmp = tempfile::tempdir()?;
        let store = recorded_store(row.id, &tmp);
        let server = ServerClient::new(silent_server().await);
        let mut h = start_in(row, &exe, tmp, store, Some(server));
        h.send(AdapterCommand::Diagnose { local_id: "nobody".to_owned(), request_id: DIAGNOSE })
            .await;
        h.until(|e| matches!(e, AdapterEvent::Diagnose { .. }), Duration::from_secs(5)).await?;
        h.finish().await;
        Ok(())
    }
}
