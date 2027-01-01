//! Mirror of the pod's workflow guard (`cctui-guard`).
//!
//! Polls `GET /state` and relays every change up as
//! [`AdapterEvent::GuardStepState`]; forwards a server-requested
//! [`AdapterCommand::GuardTransition`] to `POST /transition`. The guard stays
//! authoritative: nothing here decides a step.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use cctui_proto::guard_step::{
    GuardAgain, GuardCalls, GuardRefusal, GuardStepCalls, GuardStepState, ToolRules, parse_state,
    transition_target,
};
use serde_json::Value;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

/// Set by the worker entrypoint when a guard runs in the pod.
pub const URL_ENV: &str = "CCTUI_GUARD_URL";
/// The dispatch the pod, and so its guard, was started for.
pub const OWNER_ENV: &str = "SESSION_ID";

const POLL: Duration = Duration::from_secs(3);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the counts of judged calls are written down while a step goes on.
const COUNTS_EVERY: Duration = Duration::from_mins(5);
/// How often only grown counts go up. A new kind of refusal goes at once.
const GROWN_EVERY: Duration = Duration::from_secs(30);
/// The hidden message that keeps the counts in the transcript.
const MARKER: &str = "cctui/guard-watched";
/// The guard's word for a command it can't name.
const UNNAMED: &str = "a shell command";
/// A harness that asked before no longer does when so many calls and so much time went by.
const QUIET_CALLS: u64 = 5;
const QUIET_FOR: Duration = Duration::from_mins(2);

static GLOBAL: OnceLock<GuardWatch> = OnceLock::new();

#[must_use]
pub fn global() -> &'static GuardWatch {
    GLOBAL.get_or_init(|| {
        GuardWatch::owned_by(std::env::var(OWNER_ENV).ok().filter(|s| !s.is_empty()))
    })
}

/// The guard's base URL, when this daemon runs beside one.
#[must_use]
pub fn url() -> Option<String> {
    std::env::var(URL_ENV)
        .ok()
        .map(|u| u.trim().trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
}

/// A live session the guard governs.
#[derive(Default)]
struct Governed {
    adapter: String,
    /// Tool calls seen of it that its harness has to ask the guard about.
    used: u64,
    /// `used` at the poll before: by now the guard has been asked about those.
    used_before: u64,
    /// The guard's count of questions from this harness, when it last grew, and `used` at that time.
    asked: u64,
    asked_at: Option<Instant>,
    used_when_asked: u64,
    tools: Option<ToolRules>,
}

/// Live sessions the guard governs, by `local_id`, and the last
/// state relayed, so only changes go up.
#[derive(Default)]
pub struct GuardWatch {
    /// The dispatch key of the guarded session; `None` mirrors onto every
    /// live session.
    owner: Option<String>,
    sessions: Mutex<HashMap<String, Governed>>,
    last: Mutex<Option<GuardStepState>>,
    /// The guard's last answer about the calls it judged.
    report: Mutex<Value>,
    /// The counts relayed last, and when.
    grown: Mutex<Option<(Option<GuardCalls>, Instant)>>,
    /// The counts of judged calls written down last, and when.
    counted: Mutex<Option<(GuardCalls, Instant)>>,
    nudge: Notify,
    /// The shutdown poll ran: the state the worker tears down on is queued.
    settled: AtomicBool,
}

impl GuardWatch {
    #[must_use]
    pub fn owned_by(owner: Option<String>) -> Self {
        Self { owner, ..Self::default() }
    }

    /// Whether the guard governs `local_id`: the dispatched session registers
    /// under the dispatch key, or names itself and carries the key as
    /// `spawn_key`.
    fn governs(&self, local_id: &str, extra: &Value) -> bool {
        self.owner.as_deref().is_none_or(|owner| {
            local_id == owner || extra.get("spawn_key").and_then(Value::as_str) == Some(owner)
        })
    }

    /// Whether the guard's last state was the end of the job.
    #[must_use]
    pub fn exited(&self) -> bool {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.as_ref().is_some_and(GuardStepState::exited)
    }

    /// Whether a transition requested for `local_id` may move the guard.
    #[must_use]
    pub fn may_transition(&self, local_id: &str) -> bool {
        self.owner.is_none()
            || self.sessions.lock().unwrap_or_else(PoisonError::into_inner).contains_key(local_id)
    }

    /// Track which governed sessions are live; a new one gets the current
    /// state relayed right away, whether or not it changed.
    pub fn observe(&self, adapter_id: &str, event: &AdapterEvent) {
        match event {
            AdapterEvent::SessionStarted { local_id, meta } => {
                if !self.governs(local_id, &meta.extra) {
                    return;
                }
                self.sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(local_id.clone())
                    .or_default()
                    .adapter = adapter_id.into();
                self.nudge.notify_one();
            }
            AdapterEvent::ToolUse { local_id, payload } if is_checkable(payload) => {
                self.saw_call(local_id);
            }
            AdapterEvent::SessionEnded { local_id, .. } => {
                self.sessions.lock().unwrap_or_else(PoisonError::into_inner).remove(local_id);
            }
            _ => {}
        }
    }

    /// The events to send for `state`: one per live session when it differs
    /// from the last relayed state or `force` is set, none otherwise.
    pub fn relay(&self, state: &GuardStepState, force: bool) -> Vec<(String, AdapterEvent)> {
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if !force && last.as_ref() == Some(state) {
                return Vec::new();
            }
            *last = Some(state.clone());
        }
        let report = self.report.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(local_id, session)| {
                (
                    session.adapter.clone(),
                    AdapterEvent::GuardStepState {
                        local_id: local_id.clone(),
                        state: GuardStepState {
                            tools: session.tools,
                            calls: calls_of(&report, session.tools, state.step),
                            ..state.clone()
                        },
                    },
                )
            })
            .collect()
    }

    /// The session ran a command or changed a file, which its harness has to ask the guard about.
    pub fn saw_call(&self, local_id: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = sessions.get_mut(local_id) {
            session.used += 1;
        }
    }

    /// Notes on each session whether the guard is asked about its tools, going by the calls that
    /// reached the guard. Returns whether that changed.
    fn settle_tools(&self, asking: &Value, now: Instant) -> bool {
        let mut changed = false;
        for session in self.sessions.lock().unwrap_or_else(PoisonError::into_inner).values_mut() {
            let seen = asking.get(dialect(&session.adapter));
            let asked = seen.and_then(|seen| seen["calls"].as_u64()).unwrap_or_default();
            if asked > session.asked {
                session.asked = asked;
                session.asked_at = Some(now);
                session.used_when_asked = session.used;
            }
            let unasked = session.used - session.used_when_asked;
            let silent = session.asked_at.map_or(session.used_before > 0, |at| {
                unasked >= QUIET_CALLS && now.duration_since(at) >= QUIET_FOR
            });
            let tools = match seen {
                _ if silent => ToolRules::Unchecked,
                Some(seen) if seen["watched"] == true => ToolRules::Watches,
                Some(_) => ToolRules::Binds,
                None => ToolRules::Unknown,
            };
            session.used_before = session.used;
            changed |= session.tools != Some(tools);
            session.tools = Some(tools);
        }
        changed
    }

    /// Keeps the guard's report for the states to come. Returns whether it is worth telling now:
    /// something new was refused, or the counts grew and it is time.
    fn note_report(&self, report: &Value, step: i64, now: Instant) -> bool {
        *self.report.lock().unwrap_or_else(PoisonError::into_inner) = report.clone();
        let calls = calls_of(report, self.tools(), step);
        let mut grown = self.grown.lock().unwrap_or_else(PoisonError::into_inner);
        let told = grown.as_ref().is_some_and(|(last, at)| {
            *last == calls
                || (now.duration_since(*at) < GROWN_EVERY
                    && kinds(last.as_ref()) == kinds(calls.as_ref()))
        });
        if told {
            return false;
        }
        let first = grown.is_none();
        let refused = calls.as_ref().is_some_and(|calls| !calls.refused.is_empty());
        *grown = Some((calls, now));
        drop(grown);
        !first || refused
    }

    /// What the guard does about the tools of the governed session that is known best.
    fn tools(&self) -> Option<ToolRules> {
        let sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.values().find_map(|session| session.tools)
    }

    /// The counts of judged calls as a marker in each session, which outlasts the pod. Only new
    /// numbers, and once per [`COUNTS_EVERY`] unless `at_once`.
    fn write_counts(
        &self,
        report: &Value,
        step: i64,
        now: Instant,
        at_once: bool,
    ) -> Vec<(String, AdapterEvent)> {
        let sessions: Vec<(String, String)> = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(local_id, session)| (local_id.clone(), session.adapter.clone()))
            .collect();
        let Some(calls) = calls_of(report, self.tools(), step).filter(|_| !sessions.is_empty())
        else {
            return Vec::new();
        };
        {
            let mut counted = self.counted.lock().unwrap_or_else(PoisonError::into_inner);
            let known = counted.as_ref().is_some_and(|(last, at)| {
                *last == calls || (!at_once && now.duration_since(*at) < COUNTS_EVERY)
            });
            if known {
                return Vec::new();
            }
            *counted = Some((calls.clone(), now));
        }
        let judged: u32 = calls.steps.iter().map(|step| step.judged).sum();
        let refused: u32 = calls.steps.iter().map(|step| step.refused).sum();
        let (mode, text) = if calls.binds {
            ("bound", format!("guard judged {judged} tool calls: {refused} were refused"))
        } else {
            let text =
                format!("guard watched {judged} tool calls: {refused} would have been refused");
            ("watched", text)
        };
        sessions
            .into_iter()
            .map(|(local_id, adapter)| {
                let payload = serde_json::json!({
                    "role": "system_marker",
                    "marker": MARKER,
                    "text": text,
                    mode: report[mode],
                    "calls": calls,
                });
                (adapter, AdapterEvent::Message { local_id, payload, turn_id: None })
            })
            .collect()
    }

    #[cfg(test)]
    fn reset(&self) {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// The counts of a guard's `GET /calls` for a session, most frequent first. `None` when no call was
/// judged. An older guard names no commands: its refusals count, without rows.
fn calls_of(report: &Value, tools: Option<ToolRules>, step: i64) -> Option<GuardCalls> {
    let judged = |mode: &str| report[mode]["judged"].as_object().is_some_and(|j| !j.is_empty());
    let binds = match tools {
        Some(ToolRules::Binds) if judged("bound") => true,
        Some(ToolRules::Watches) if judged("watched") => false,
        _ => judged("bound"),
    };
    let side = &report[if binds { "bound" } else { "watched" }];
    let count = |n: &Value| n.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or_default();
    let entries = || side["refused"].as_array().into_iter().flatten();
    let mut steps: Vec<GuardStepCalls> = side["judged"]
        .as_object()?
        .iter()
        .filter_map(|(step, calls)| {
            let rules = &report["steps"][step];
            let word = |key: &str| rules[key].as_str().unwrap_or_default().to_owned();
            let number: i64 = step.parse().ok()?;
            let refused = side.get("stopped").map_or_else(
                || entries().filter(|e| e["step"] == number).map(|e| count(&e["calls"])).sum(),
                |stopped| count(&stopped[step]),
            );
            let (title, allowed) = (word("title"), word("allowed"));
            Some(GuardStepCalls { step: number, title, allowed, judged: count(calls), refused })
        })
        .collect();
    steps.sort_by_key(|step| step.step);
    let mut refused: Vec<GuardRefusal> = entries().filter_map(refusal).collect();
    refused.sort_by(|a, b| (a.step, b.calls, &a.call).cmp(&(b.step, a.calls, &b.call)));
    let again = serde_json::from_value::<GuardAgain>(report["again"].clone())
        .ok()
        .filter(|again| binds && again.step == step);
    (!steps.is_empty()).then_some(GuardCalls { binds, steps, refused, again })
}

fn refusal(entry: &Value) -> Option<GuardRefusal> {
    let call = entry["call"].as_str()?;
    let forbidden = entry["forbidden"].as_bool().unwrap_or_default();
    let needs = match entry["rule"].as_str() {
        _ if forbidden => "",
        Some("needs 'Bash'") => "Bash",
        Some("not allowed") if call == UNNAMED => "Bash",
        Some("not allowed") => call,
        _ => "",
    };
    Some(GuardRefusal {
        step: entry["step"].as_i64()?,
        call: call.to_owned(),
        needs: needs.to_owned(),
        forbidden,
        calls: entry["calls"].as_u64().and_then(|n| u32::try_from(n).ok())?,
    })
}

/// What was refused, whatever the counts, and what a session is stuck on.
fn kinds(calls: Option<&GuardCalls>) -> Vec<(i64, &str, bool)> {
    let refused = calls.into_iter().flat_map(|calls| &calls.refused);
    let again = calls.and_then(|calls| calls.again.as_ref());
    refused
        .map(|r| (r.step, r.call.as_str(), r.forbidden))
        .chain(again.map(|again| (again.step, again.call.as_str(), true)))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// How the shim of a harness names itself to the guard.
fn dialect(adapter: &str) -> &'static str {
    match adapter {
        "claude-code" => "claude",
        "codex" => "codex",
        "opencode" => "opencode",
        _ => "acp",
    }
}

/// A shell command or a change of a file: the calls every harness asks about. A web search or a
/// result says nothing.
fn is_checkable(payload: &Value) -> bool {
    let word = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default();
    matches!(word("type"), "commandExecution" | "fileChange")
        || matches!(
            word("tool").to_ascii_lowercase().as_str(),
            "bash" | "shell" | "edit" | "write" | "multiedit" | "apply_patch"
            // ACP: the kinds, and the names agents give instead.
            | "execute" | "delete" | "move" | "run_shell_command" | "write_file" | "replace"
            | "developer__shell" | "developer__text_editor" | "run_command" | "write_to_file"
            | "replace_file_content"
        )
}

fn client() -> Option<reqwest::Client> {
    crate::install_crypto_provider();
    reqwest::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|err| tracing::warn!(%err, "guard http client"))
        .ok()
}

/// Start the poll loop when the pod has a guard; a no-op otherwise.
pub fn start(event_tx: mpsc::Sender<(String, AdapterEvent)>, shutdown: CancellationToken) {
    let Some(url) = url() else { return };
    let Some(client) = client() else { return };
    tracing::info!(%url, "workflow guard mirror on");
    tokio::spawn(async move { watch(global(), &client, &url, &event_tx, &shutdown).await });
}

/// Whether the shutdown drain may close the WS: no guard runs beside this
/// daemon, or its last state is already queued.
#[must_use]
pub fn settled() -> bool {
    url().is_none() || global().settled.load(Ordering::Acquire)
}

/// Poll until shutdown, then once more: the worker stops the daemon as soon
/// as the guard exits, and that exit is the server's proof of completion.
async fn watch(
    w: &GuardWatch,
    client: &reqwest::Client,
    url: &str,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    shutdown: &CancellationToken,
) {
    loop {
        let (nudged, last) = tokio::select! {
            () = shutdown.cancelled() => (false, true),
            () = tokio::time::sleep(POLL) => (false, false),
            () = w.nudge.notified() => (true, false),
        };
        let open = match fetch_state(client, url).await {
            Ok(state) => {
                let calls = fetch(client, &format!("{url}/calls")).await.ok();
                let now = Instant::now();
                let settled =
                    calls.as_ref().is_some_and(|calls| w.settle_tools(&calls["asking"], now));
                let grown =
                    calls.as_ref().is_some_and(|calls| w.note_report(calls, state.step, now));
                let mut news = w.relay(&state, nudged || settled);
                let at_once = last || !news.is_empty();
                if news.is_empty() && grown {
                    news = w.relay(&state, true);
                }
                let counts = calls.map_or_else(Vec::new, |calls| {
                    w.write_counts(&calls, state.step, now, at_once)
                });
                send_all(event_tx, news).await && send_all(event_tx, counts).await
            }
            Err(err) => {
                tracing::debug!(%err, "guard state poll");
                true
            }
        };
        if last || !open {
            break;
        }
    }
    w.settled.store(true, Ordering::Release);
}

/// `false` once the event channel is closed.
async fn send_all(
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
    pairs: Vec<(String, AdapterEvent)>,
) -> bool {
    for pair in pairs {
        if event_tx.send(pair).await.is_err() {
            return false;
        }
    }
    true
}

async fn fetch(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let answer = client.get(url).send().await.and_then(reqwest::Response::error_for_status);
    answer.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())
}

/// `GET /state`.
pub async fn fetch_state(client: &reqwest::Client, url: &str) -> Result<GuardStepState, String> {
    let body = fetch(client, &format!("{url}/state")).await?;
    parse_state(&body).ok_or_else(|| format!("guard state without a step: {body}"))
}

/// `POST /transition` with the guard's own verdict as the result.
pub async fn transition(client: &reqwest::Client, url: &str, step: &str) -> Result<(), String> {
    let body: Value = client
        .post(format!("{url}/transition"))
        .json(&serde_json::json!({ "step": transition_target(step) }))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    transition_outcome(&body)
}

/// The guard answers `{"ok": bool, "error"?: string}`.
pub fn transition_outcome(body: &Value) -> Result<(), String> {
    if body.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    Err(body
        .get("error")
        .and_then(Value::as_str)
        .map_or_else(|| format!("guard refused the transition: {body}"), str::to_owned))
}

/// Serve a [`AdapterCommand::GuardTransition`] off the transport loop: the
/// verdict goes back as a `CommandResult`, then the fresh state is relayed.
/// Returns `false` for any other command.
#[must_use]
pub fn handle_command(
    adapter_id: &str,
    command: &AdapterCommand,
    event_tx: &mpsc::Sender<(String, AdapterEvent)>,
) -> bool {
    let AdapterCommand::GuardTransition { local_id, step, command_id } = command else {
        return false;
    };
    let adapter_id = adapter_id.to_owned();
    let (local_id, step, command_id) = (local_id.clone(), step.clone(), *command_id);
    let event_tx = event_tx.clone();
    tokio::spawn(async move {
        let outcome = match (url(), client()) {
            (Some(_), Some(_)) if !global().may_transition(&local_id) => {
                Err("this session does not run under the pod's workflow guard".to_owned())
            }
            (Some(url), Some(client)) => {
                let result = transition(&client, &url, &step).await;
                if let Ok(state) = fetch_state(&client, &url).await {
                    for pair in global().relay(&state, true) {
                        let _ = event_tx.send(pair).await;
                    }
                }
                result
            }
            _ => Err("this worker runs no workflow guard".to_owned()),
        };
        match &outcome {
            Ok(()) => tracing::info!(%local_id, %step, "guard transition accepted"),
            Err(err) => tracing::warn!(%local_id, %step, %err, "guard transition refused"),
        }
        if let Some(command_id) = command_id {
            let event = AdapterEvent::CommandResult {
                command_id,
                ok: outcome.is_ok(),
                error: outcome.err(),
            };
            let _ = event_tx.send((adapter_id, event)).await;
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::adapter::{EndReason, SessionMeta};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn state(step: i64) -> GuardStepState {
        GuardStepState {
            step,
            title: format!("step {step}"),
            transitions: vec![2],
            ..Default::default()
        }
    }

    #[test]
    fn relays_only_changes_to_every_live_session_and_forces_on_demand() {
        let w = GuardWatch::default();
        assert!(w.relay(&state(1), false).is_empty(), "no live session, nothing to relay");

        w.observe(
            "claude-code",
            &AdapterEvent::SessionStarted { local_id: "s1".into(), meta: SessionMeta::default() },
        );
        w.observe(
            "codex",
            &AdapterEvent::SessionStarted { local_id: "s2".into(), meta: SessionMeta::default() },
        );
        assert!(w.relay(&state(1), false).is_empty(), "same state as last relayed");

        let mut out = w.relay(&state(2), false);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0, "claude-code");
        match &out[0].1 {
            AdapterEvent::GuardStepState { local_id, state } => {
                assert_eq!(local_id, "s1");
                assert_eq!(state.step, 2);
            }
            other => panic!("expected GuardStepState, got {other:?}"),
        }
        assert_eq!(w.relay(&state(2), true).len(), 2, "forced: a new session needs the mirror");

        w.observe(
            "codex",
            &AdapterEvent::SessionEnded { local_id: "s2".into(), reason: EndReason::Completed },
        );
        assert_eq!(w.relay(&state(3), false).len(), 1);
    }

    fn started(local_id: &str, extra: Value) -> AdapterEvent {
        AdapterEvent::SessionStarted {
            local_id: local_id.into(),
            meta: SessionMeta { extra, ..SessionMeta::default() },
        }
    }

    fn relayed_to(w: &GuardWatch, step: i64) -> Vec<String> {
        let mut ids: Vec<String> = w
            .relay(&state(step), true)
            .into_iter()
            .map(|(_, event)| match event {
                AdapterEvent::GuardStepState { local_id, .. } => local_id,
                other => panic!("expected GuardStepState, got {other:?}"),
            })
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_pod_guard_is_mirrored_only_onto_its_dispatched_session() {
        let w = GuardWatch::owned_by(Some("dispatch-1".into()));
        w.observe("claude-code", &started("dispatch-1", Value::Null));
        w.observe("claude-code", &started("child-1", json!({ "spawn_key": "child-1" })));
        assert_eq!(relayed_to(&w, 1), vec!["dispatch-1"]);
        assert!(w.may_transition("dispatch-1"));
        assert!(!w.may_transition("child-1"), "a child must not move the pod's guard");

        let w = GuardWatch::owned_by(Some("dispatch-2".into()));
        w.observe("opencode", &started("ses_abc", json!({ "spawn_key": "dispatch-2" })));
        w.observe("opencode", &started("ses_def", json!({ "spawn_key": "other" })));
        assert_eq!(relayed_to(&w, 1), vec!["ses_abc"], "a self-named session matches by spawn key");
        assert!(w.may_transition("ses_abc"));
        assert!(!w.may_transition("ses_def"));
    }

    #[test]
    fn without_an_owner_every_live_session_is_governed() {
        let w = GuardWatch::default();
        w.observe("claude-code", &started("s1", Value::Null));
        w.observe("codex", &started("s2", json!({ "spawn_key": "k" })));
        assert_eq!(relayed_to(&w, 1), vec!["s1", "s2"]);
        assert!(w.may_transition("anything"));
    }

    #[test]
    fn a_transition_reply_is_the_guard_verdict() {
        assert_eq!(transition_outcome(&json!({ "ok": true, "step": 2 })), Ok(()));
        assert_eq!(
            transition_outcome(
                &json!({ "ok": false, "step": 1, "error": "Step 4 is not a valid transition" })
            ),
            Err("Step 4 is not a valid transition".to_owned())
        );
        assert!(transition_outcome(&json!({})).unwrap_err().contains("refused"));
    }

    #[test]
    fn a_foreign_command_is_not_handled() {
        let (tx, _rx) = mpsc::channel(1);
        let cmd = AdapterCommand::WatchText { local_id: "s1".into(), watch: true };
        assert!(!handle_command("claude-code", &cmd, &tx));
    }

    fn request_complete(raw: &[u8]) -> bool {
        let text = String::from_utf8_lossy(raw);
        let Some(head_end) = text.find("\r\n\r\n") else { return false };
        let body_len = text[..head_end]
            .lines()
            .find_map(|l| {
                l.strip_prefix("content-length:").or_else(|| l.strip_prefix("Content-Length:"))
            })
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        raw.len() >= head_end + 4 + body_len
    }

    /// A one-request guard stand-in: answers `body` to whatever arrives and
    /// hands the whole request back.
    async fn fake_guard(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            // Headers and body may land in separate segments.
            while !request_complete(&raw) {
                let n = sock.read(&mut chunk).await.unwrap();
                assert!(n > 0, "guard stand-in: connection closed mid-request");
                raw.extend_from_slice(&chunk[..n]);
            }
            let req = String::from_utf8_lossy(&raw).into_owned();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            req
        });
        (url, task)
    }

    #[tokio::test]
    async fn fetches_and_parses_the_guard_state() {
        let (url, task) = fake_guard(r#"{"step":2,"title":"Implement","allowed":"all-read","disallowed":"","transitions":[3],"exit":true}"#).await;
        let got = fetch_state(&client().unwrap(), &url).await.unwrap();
        assert_eq!(got.step, 2);
        assert_eq!(got.title, "Implement");
        assert_eq!(got.transitions, vec![3]);
        assert!(got.exit);
        assert!(task.await.unwrap().starts_with("GET /state "));
    }

    /// The state of a session's tool rules follows from what was seen: whether the guard was asked by
    /// its harness, and whether the session made a call at all. The shapes are those the adapters send.
    #[test]
    fn a_session_says_what_the_guard_does_about_its_tools() {
        let acp = |tool: &str| json!({ "type": "tool_call", "tool": tool, "input": {}, "id": "1" });
        let claude = json!({ "id": "1", "tool": "Bash", "input": {} });
        let sent = [
            ("claude-code", "claude", Some(claude)),
            ("codex", "codex", Some(json!({ "type": "commandExecution", "command": "ls" }))),
            ("codex", "codex", None),
            ("opencode", "opencode", Some(acp("bash"))),
            ("gemini", "acp", Some(acp("run_shell_command"))),
            ("qwen", "acp", Some(acp("execute"))),
        ];
        let now = Instant::now();
        for (adapter, name, call) in sent {
            for (asking, used) in [
                (json!({ name: { "calls": 1, "watched": true } }), ToolRules::Watches),
                (json!({ name: { "calls": 9, "watched": false } }), ToolRules::Binds),
                (json!({ "native": { "calls": 1, "watched": false } }), ToolRules::Unchecked),
            ] {
                let w = GuardWatch::default();
                let tools = || w.sessions.lock().unwrap()["s"].tools;
                w.observe(adapter, &started("s", json!({})));
                assert!(w.settle_tools(&json!({}), now));
                for payload in [json!({ "type": "webSearch" }), json!({ "kind": "tool_result" })] {
                    w.observe(adapter, &AdapterEvent::ToolUse { local_id: "s".into(), payload });
                }
                assert!(!w.settle_tools(&json!({}), now) && !w.settle_tools(&json!({}), now));
                assert_eq!(tools(), Some(ToolRules::Unknown), "{adapter}: no call to ask about");
                if let Some(payload) = call.clone() {
                    w.observe(adapter, &AdapterEvent::ToolUse { local_id: "s".into(), payload });
                } else {
                    w.saw_call("s");
                }
                assert!(!w.settle_tools(&json!({}), now), "{adapter}: it may be on its way");
                assert!(w.settle_tools(&asking, now));
                assert_eq!(tools(), Some(used), "{adapter}");
                assert!(!w.settle_tools(&asking, now), "no news");
                let AdapterEvent::GuardStepState { state, .. } = &w.relay(&state(1), true)[0].1
                else {
                    panic!("a step");
                };
                assert_eq!(state.tools, Some(used));
            }
        }
    }

    /// A hook that is taken out later is noticed after some calls and some time, and one that comes
    /// back at once.
    #[test]
    fn a_guard_that_is_no_longer_asked_is_noticed() {
        let w = GuardWatch::default();
        w.observe("claude-code", &started("s", json!({})));
        let start = Instant::now();
        let after = |calls: u64, secs: u64| {
            let asking = json!({ "claude": { "calls": calls, "watched": true } });
            w.settle_tools(&asking, start + Duration::from_secs(secs));
            w.sessions.lock().unwrap()["s"].tools
        };
        assert_eq!(after(3, 0), Some(ToolRules::Watches));
        assert_eq!(after(3, 9000), Some(ToolRules::Watches), "an idle session");
        for _ in 1..QUIET_CALLS {
            w.saw_call("s");
        }
        assert_eq!(after(3, 9000), Some(ToolRules::Watches), "too few calls");
        assert_eq!(after(4, 9000), Some(ToolRules::Watches));
        for _ in 0..QUIET_CALLS {
            w.saw_call("s");
        }
        assert_eq!(after(4, 9119), Some(ToolRules::Watches), "too early");
        assert_eq!(after(4, 9120), Some(ToolRules::Unchecked));
        assert_eq!(after(5, 9123), Some(ToolRules::Watches));
    }

    /// The counts go into the transcript when they changed: at once with a new step, else once in
    /// five minutes.
    #[test]
    fn counts_are_written_only_when_they_changed() {
        let w = GuardWatch::default();
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        assert!(w.write_counts(&watched(1), 1, start, true).is_empty(), "no session");
        w.observe("claude-code", &started("s", json!({})));
        let none = json!({ "watched": { "judged": {}, "refused": [] } });
        assert!(w.write_counts(&none, 1, start, true).is_empty(), "nothing was watched");
        let AdapterEvent::Message { payload, .. } =
            &w.write_counts(&watched(1), 1, start, false)[0].1
        else {
            panic!("a marker");
        };
        assert_eq!(payload["watched"], watched(1)["watched"]);
        assert_eq!(payload["text"], "guard watched 2 tool calls: 1 would have been refused");
        assert!(payload.get("notice").is_none(), "it stays in the background");
        let calls: GuardCalls = serde_json::from_value(payload["calls"].clone()).unwrap();
        assert_eq!(Some(calls), calls_of(&watched(1), None, 1), "the shape of the live state");
        for (judged, secs, at_once, written) in [
            (1, 500, true, false),
            (2, 299, false, false),
            (2, 299, true, true),
            (3, 598, false, false),
            (3, 599, false, true),
        ] {
            let got = w.write_counts(&watched(judged), 1, at(secs), at_once).len();
            assert_eq!(got, usize::from(written), "{judged} {secs} {at_once}");
        }
    }

    fn watched(calls: u64) -> Value {
        json!({ "watched": {
            "judged": { "1": calls, "2": 1 }, "stopped": { "1": calls }, "refused": [
                { "step": 1, "tool": "Bash", "rule": "not allowed", "call": "cat", "calls": calls },
            ],
        } })
    }

    #[test]
    fn refused_calls_are_written_down_when_the_guard_binds() {
        let w = GuardWatch::default();
        w.observe("codex", &started("s", json!({})));
        let report = json!({ "bound": watched(3)["watched"] });
        let AdapterEvent::Message { payload, .. } =
            &w.write_counts(&report, 1, Instant::now(), true)[0].1
        else {
            panic!("a marker");
        };
        assert_eq!(payload["marker"], MARKER);
        assert_eq!(payload["text"], "guard judged 4 tool calls: 3 were refused");
        assert_eq!(payload["calls"]["binds"], true);
        assert_eq!(payload["bound"], report["bound"]);
    }

    /// Each refusal comes with the word that its list lacks, and a forbidden one without.
    #[test]
    fn a_report_becomes_the_list_of_refusals() {
        let entry = |call: &str, rule: &str, forbidden: bool, calls: u32| {
            json!({
                "step": 1, "tool": "Bash", "rule": rule, "call": call, "forbidden": forbidden,
                "calls": calls,
            })
        };
        let side = json!({ "judged": { "1": 31, "-1": 1 }, "stopped": { "1": 14 }, "refused": [
            entry("curl", "'curl' is disallowed", true, 2),
            entry("cat", "not allowed", false, 8),
            entry("for", "needs 'Bash'", false, 4),
            entry(UNNAMED, "not allowed", false, 1),
            entry("", "other", false, 9),
        ] });
        let report = json!({
            "watched": side, "bound": { "judged": {}, "refused": [] },
            "steps": { "1": { "title": "Look", "allowed": "git log, sort" } },
            "again": { "step": 1, "call": "cat", "times": 3 },
        });
        let calls = calls_of(&report, Some(ToolRules::Watches), 1).unwrap();
        assert!(!calls.binds);
        assert_eq!(calls.again, None, "what only was watched stopped nobody");
        let step = &calls.steps[1];
        assert_eq!((step.judged, step.refused), (31, 14));
        assert_eq!((step.title.as_str(), step.allowed.as_str()), ("Look", "git log, sort"));
        let rows: Vec<_> = calls
            .refused
            .iter()
            .map(|r| (r.call.as_str(), r.needs.as_str(), r.forbidden))
            .collect();
        assert_eq!(
            rows,
            [
                ("", "", false),
                ("cat", "cat", false),
                ("for", "Bash", false),
                ("curl", "", true),
                (UNNAMED, "Bash", false),
            ]
        );

        let mut bound = report;
        bound["bound"] = bound["watched"].take();
        let calls = |step| calls_of(&bound, Some(ToolRules::Binds), step).unwrap();
        assert_eq!(calls(1).again.unwrap().times, 3);
        assert_eq!(calls(2).again, None, "gone with the step");
        assert_eq!(calls_of(&json!({}), None, 1), None);
        let old = json!({ "watched": { "judged": { "1": 5 }, "refused": [
            { "step": 1, "tool": "Bash", "rule": "not allowed", "calls": 2 },
        ] } });
        let old = calls_of(&old, None, 1).unwrap();
        assert_eq!((old.steps[0].refused, old.refused.len()), (2, 0), "an older guard");
    }

    /// A new kind of refusal goes up at once, a grown count twice a minute at most.
    #[test]
    fn grown_counts_do_not_go_up_at_every_poll() {
        let w = GuardWatch::default();
        w.observe("claude-code", &started("s", json!({})));
        let start = Instant::now();
        let note =
            |report: &Value, secs| w.note_report(report, 1, start + Duration::from_secs(secs));
        assert!(!note(&json!({ "watched": { "judged": { "1": 4 } } }), 0), "nothing refused");
        assert!(note(&watched(1), 3));
        assert!(!note(&watched(1), 90), "no news");
        assert!(note(&watched(2), 90));
        assert!(!note(&watched(3), 93));
        let mut more = watched(3);
        more["watched"]["refused"][0]["call"] = json!("sed");
        assert!(note(&more, 94));
        let AdapterEvent::GuardStepState { state, .. } = &w.relay(&state(1), true)[0].1 else {
            panic!("a step");
        };
        assert_eq!(state.calls.as_ref().unwrap().refused[0].needs, "sed");
    }

    #[tokio::test]
    async fn shutdown_relays_the_guard_exit_before_settling() {
        let w = GuardWatch::owned_by(Some("dispatch-1".into()));
        w.observe("claude-code", &started("dispatch-1", Value::Null));
        w.relay(&state(4), false);
        let (url, task) = fake_guard(r#"{"step":-1,"title":"Exit"}"#).await;
        let (tx, mut rx) = mpsc::channel(8);
        let shutdown = CancellationToken::new();
        shutdown.cancel();

        watch(&w, &client().unwrap(), &url, &tx, &shutdown).await;

        assert!(task.await.unwrap().starts_with("GET /state "));
        match rx.try_recv().expect("the exit is relayed on shutdown") {
            (adapter_id, AdapterEvent::GuardStepState { local_id, state }) => {
                assert_eq!(adapter_id, "claude-code");
                assert_eq!(local_id, "dispatch-1");
                assert!(state.exited());
            }
            other => panic!("expected GuardStepState, got {other:?}"),
        }
        assert!(w.settled.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn posts_the_transition_as_the_guard_expects() {
        let (url, task) = fake_guard(r#"{"ok":true,"step":3}"#).await;
        transition(&client().unwrap(), &url, "3").await.unwrap();
        let req = task.await.unwrap();
        assert!(req.starts_with("POST /transition "));
        assert!(req.ends_with(r#"{"step":3}"#), "numeric target as a JSON number: {req}");

        let (url, task) = fake_guard(r#"{"ok":false,"step":3,"error":"gate failed"}"#).await;
        assert_eq!(
            transition(&client().unwrap(), &url, "exit").await,
            Err("gate failed".to_owned())
        );
        assert!(task.await.unwrap().ends_with(r#"{"step":"exit"}"#));
    }

    #[tokio::test]
    async fn a_transition_command_answers_with_the_verdict_then_the_state() {
        global().reset();
        global().observe(
            "claude-code",
            &AdapterEvent::SessionStarted { local_id: "g1".into(), meta: SessionMeta::default() },
        );
        let (tx, mut rx) = mpsc::channel(8);
        let id = uuid::Uuid::new_v4();
        let cmd = AdapterCommand::GuardTransition {
            local_id: "g1".into(),
            step: "2".into(),
            command_id: Some(id),
        };
        // No CCTUI_GUARD_URL in the test env: the command is still served, as a refusal.
        assert!(handle_command("claude-code", &cmd, &tx));
        let (adapter_id, event) = rx.recv().await.unwrap();
        assert_eq!(adapter_id, "claude-code");
        match event {
            AdapterEvent::CommandResult { command_id, ok, error } => {
                assert_eq!(command_id, id);
                assert!(!ok);
                assert!(error.unwrap().contains("no workflow guard"));
            }
            other => panic!("expected CommandResult, got {other:?}"),
        }
        global().reset();
    }
}
