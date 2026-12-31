use cctui_proto::adapter::{AdapterCommand, AdapterEvent, WORKSPACE_TRUST_TOOL};
use cctui_proto::features::Feature;
use cctui_proto::ws::ServerEvent;

use crate::context::SessionsContext;
use crate::open_prompts::{raise, settle, settle_all_but};
use crate::routes::daemon::bumps::Bumps;

/// auto-approve is scoped to tool-use permissions. `ExitPlanMode` and
/// `AskUserQuestion` are user decision points that must always be answered by
/// the user, so they are excluded from the auto-approve short-circuit even when
/// the session flag is set.
fn is_auto_approve_excluded(tool: &str) -> bool {
    if tool == cctui_proto::adapter::TERMINAL_PERMISSION_TOOL {
        return true;
    }
    tool == "ExitPlanMode" || tool == "AskUserQuestion" || tool == WORKSPACE_TRUST_TOOL
}

fn should_auto_approve(tool: &str, auto_approve_enabled: bool) -> bool {
    auto_approve_enabled && !is_auto_approve_excluded(tool)
}

/// Whether the session's auto-approve toggle is on.
///
/// With the feature off the toggle is never read. One that cannot be read
/// counts as off, so a person is asked.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn auto_approve_on<S: SessionsContext>(state: &S, session_id: &str) -> bool {
    if !state.config().features.contains(Feature::AutoApprove) {
        return false;
    }
    let ids = [session_id.to_owned()];
    match crate::session_overrides::auto_approving(state.pool(), &ids).await {
        Ok(on) => on.contains(session_id),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "auto-approve not readable, taken as off");
            false
        }
    }
}

/// Whether accepting the dialog covers the named folder and nothing beyond it:
/// all a client key's owner agreed to. A repository counts when the daemon says
/// that the folder is its root.
///
/// A daemon that does not say what it covers is of a time when it recognised
/// only the question about a single folder.
fn covers_no_more(input: &serde_json::Value) -> bool {
    let Some(covers) = input.get("covers") else { return true };
    match covers.as_str() {
        Some("folder") => true,
        Some("repository") => input.get("root").and_then(serde_json::Value::as_bool) == Some(true),
        _ => false,
    }
}

/// Whether the trust dialog of `session_id` asks for the very folder the client
/// key that started it is bound to: its owner trusted that one by making the
/// key. Not readable counts as no, so a person is asked.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn client_folder<S: SessionsContext>(
    state: &S,
    session_id: &str,
    input: &serde_json::Value,
) -> bool {
    let Some(folder) = input.get("cwd").and_then(serde_json::Value::as_str) else { return false };
    if !covers_no_more(input) {
        return false;
    }
    cctui_server_kernel::store::client_keys::trusts_folder(state.pool(), session_id, folder)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(%session_id, error = %e, "the client key's folder is not readable");
            false
        })
}

/// Permission, question and plan prompts: parked for clients and broadcast live.
pub(super) async fn on_prompt_event<S: SessionsContext>(
    state: &S,
    bumps: &Bumps,
    event: AdapterEvent,
) {
    match event {
        e @ AdapterEvent::PermissionRequest { .. } => on_permission_request(state, bumps, e).await,
        AdapterEvent::PermissionResolved { local_id, request_id } => {
            // The adapter observed the agent's permission prompt clear (answered
            // natively, dispatched by us, or timed out). Drop the parked request
            // and tell clients to dismiss the inline prompt. Idempotent: a
            // request answered via cctui already broadcast PermissionResolved on
            // the client path, so a second clear here is a harmless no-op.
            if state.permission_store().read().await.is_foreign(&local_id, &request_id) {
                tracing::warn!(%local_id, %request_id, "PermissionResolved for another session's request");
                return;
            }
            settle(
                state,
                ServerEvent::PermissionResolved { session_id: local_id.clone(), request_id },
            )
            .await;
            bumps.heartbeat(&local_id);
        }
        AdapterEvent::PermissionNotPending { local_id, request_id } => {
            state.bus().publish_server(ServerEvent::CommandResult {
                command_id: request_id,
                ok: false,
                error: Some("permission_not_pending".into()),
                session_id: Some(local_id),
            });
        }
        AdapterEvent::HookAsks { local_id, request_ids } => {
            settle_all_but(state, &local_id, &request_ids).await;
        }
        AdapterEvent::AskQuestion { local_id, question, questions, preamble, prompt_id } => {
            // Live AskUserQuestion: broadcast the pending question so
            // clients render an inline prompt immediately. Ephemeral — not
            // persisted as a stream_event; the full structured tool call still
            // lands in history via the transcript once the turn advances.
            // `questions` carries the structured options so the client renders
            // the interactive form live, not just the flattened text.
            // Park it authoritatively so a client that (re)subscribes after the
            // broadcast still learns the open prompt — the broadcast alone was
            // lost forever if nobody was listening at that instant.
            let session_id = local_id.clone();
            raise(
                state,
                ServerEvent::AskQuestion { session_id, question, questions, preamble, prompt_id },
            )
            .await;
            bumps.heartbeat(&local_id);
        }
        AdapterEvent::AskResolved { local_id } => {
            settle(state, ServerEvent::AskResolved { session_id: local_id.clone() }).await;
            bumps.heartbeat(&local_id);
        }
        AdapterEvent::PlanRequest { local_id, plan, preamble, prompt_id } => {
            // Live ExitPlanMode plan-approval prompt: park it
            // authoritatively (so a (re)subscribing client still learns it) and
            // broadcast so clients render the live Plan card. Mirrors the
            // AskQuestion path; ephemeral, not persisted as a stream_event.
            let session_id = local_id.clone();
            raise(state, ServerEvent::PlanRequest { session_id, plan, preamble, prompt_id }).await;
            bumps.heartbeat(&local_id);
        }
        AdapterEvent::PlanResolved { local_id } => {
            settle(state, ServerEvent::PlanResolved { session_id: local_id.clone() }).await;
            bumps.heartbeat(&local_id);
        }
        _ => {}
    }
}

/// Longest tool input a permission prompt carries.
const PREVIEW_MAX_CHARS: usize = 8_000;

/// The tool input as JSON; one that is cut ends in `…`, so nobody takes it for
/// the whole command.
fn preview(input: &serde_json::Value) -> String {
    if input.is_null() {
        return String::new();
    }
    let whole = input.to_string();
    match whole.char_indices().nth(PREVIEW_MAX_CHARS) {
        Some((end, _)) => format!("{}…", &whole[..end]),
        None => whole,
    }
}

pub async fn on_permission_request<S: SessionsContext>(
    state: &S,
    bumps: &Bumps,
    event: AdapterEvent,
) {
    let AdapterEvent::PermissionRequest { local_id, request_id, tool, input, options } = event
    else {
        return;
    };
    // `local_id` is the session id (claude session id / codex rollout
    // id, both used as the sessions PK). Park the request for TUI/web
    // and broadcast so inline prompts appear live.
    let input_preview = preview(&input);
    let auto_approve_enabled = auto_approve_on(state, &local_id).await;
    if auto_approve_enabled && is_auto_approve_excluded(&tool) {
        tracing::debug!(
            session_id = %local_id,
            request_id = %request_id,
            tool = %tool,
            "skipping auto-approve for plan/ask/trust decision prompt"
        );
    }
    if tool == WORKSPACE_TRUST_TOOL && client_folder(state, &local_id, &input).await {
        let answered = crate::bus::dispatch(
            state,
            &local_id,
            AdapterCommand::PermissionResponse {
                local_id: local_id.clone(),
                request_id: request_id.clone(),
                allow: true,
                option_id: None,
            },
        )
        .await;
        if answered.is_ok() {
            tracing::info!(session_id = %local_id, "the folder of a client key is trusted");
            bumps.heartbeat(&local_id);
            return;
        }
    }
    if should_auto_approve(&tool, auto_approve_enabled) {
        tracing::info!(
            session_id = %local_id,
            request_id = %request_id,
            tool = %tool,
            "auto-approving permission request"
        );
        let _ = crate::bus::dispatch(
            state,
            &local_id,
            AdapterCommand::PermissionResponse {
                local_id: local_id.clone(),
                request_id: request_id.clone(),
                allow: true,
                option_id: None,
            },
        )
        .await;
        bumps.heartbeat(&local_id);
        return;
    }
    let event = ServerEvent::PermissionRequest {
        session_id: local_id.clone(),
        request_id,
        tool_name: tool.clone(),
        description: tool,
        input_preview,
        options,
    };
    raise(state, event).await;
    bumps.heartbeat(&local_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_holds_a_long_command_and_says_when_it_is_cut() {
        assert_eq!(preview(&serde_json::Value::Null), "");
        let command = |n: usize| serde_json::json!({ "command": "é".repeat(n) });
        let long = preview(&command(2_000));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&long).unwrap(), command(2_000));
        let cut = preview(&command(20_000));
        assert_eq!(cut.chars().count(), PREVIEW_MAX_CHARS + 1);
        assert!(cut.ends_with("é…"), "a cut preview says so");
        let edge = "x".repeat(PREVIEW_MAX_CHARS - 2);
        assert!(!preview(&serde_json::json!(edge)).ends_with('…'), "exactly the limit is whole");
    }

    #[test]
    fn auto_approve_excludes_plan_and_ask_but_allows_tools() {
        assert!(should_auto_approve("Bash", true));
        assert!(should_auto_approve("Edit", true));
        assert!(should_auto_approve("Write", true));
        assert!(!should_auto_approve("ExitPlanMode", true));
        assert!(!should_auto_approve(cctui_proto::adapter::TERMINAL_PERMISSION_TOOL, true));
        assert!(!should_auto_approve("AskUserQuestion", true));
    }

    #[test]
    fn auto_approve_never_trusts_a_folder() {
        assert!(!should_auto_approve(WORKSPACE_TRUST_TOOL, true));
    }

    #[test]
    fn auto_approve_off_never_approves() {
        assert!(!should_auto_approve("Bash", false));
        assert!(!should_auto_approve("ExitPlanMode", false));
    }
}
