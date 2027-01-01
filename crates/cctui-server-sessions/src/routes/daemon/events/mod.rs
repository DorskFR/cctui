use cctui_proto::adapter::AdapterEvent;
use serde_json::json;
use uuid::Uuid;

use super::bumps::Bumps;
use super::ingest::{Stored, retrying};
use crate::context::SessionsContext;

pub mod lost_launch;
pub mod prompts;
pub mod relay;
pub mod session;
pub mod status;
pub mod stream;
pub mod todos;

use todos::{extract_todos, is_user_turn, record_task_op, record_todos, task_op};

pub async fn handle_event<S: SessionsContext>(
    state: &S,
    bumps: &Bumps,
    machine_id: Uuid,
    user_id: Uuid,
    adapter_id: &str,
    mut event: AdapterEvent,
    stored: Stored,
) -> anyhow::Result<()> {
    if matches!(stored, Stored::Pending) {
        crate::own_secrets::mask(&mut event);
        crate::routes::daemon::ingest::cap_assistant_text(&mut event);
        state.externalize_event(&mut event).await;
    }
    let tail = Tail::of(adapter_id, &event);
    if let AdapterEvent::TurnEnd { local_id, .. } = &event {
        state.turn_ended(local_id);
        crate::outcome::turn_ended(state, local_id);
    }
    let inserted = match event {
        e @ (AdapterEvent::Message { .. } | AdapterEvent::ToolUse { .. }) => {
            stream::on_stream_event(state, machine_id, user_id, e, stored).await?
        }
        e @ AdapterEvent::TokenUsage { .. } => {
            retrying(|| state.on_token_usage(e.clone())).await?;
            Inserted::UNSTORED
        }
        e @ (AdapterEvent::SessionStarted { .. }
        | AdapterEvent::SessionEnded { .. }
        | AdapterEvent::TranscriptMark { .. }
        | AdapterEvent::SessionModel { .. }) => {
            session::on_session_event(state, machine_id, user_id, adapter_id, e).await?;
            Inserted::UNSTORED
        }
        e @ (AdapterEvent::PermissionRequest { .. }
        | AdapterEvent::PermissionResolved { .. }
        | AdapterEvent::PermissionNotPending { .. }
        | AdapterEvent::HookAsks { .. }
        | AdapterEvent::AskQuestion { .. }
        | AdapterEvent::AskResolved { .. }
        | AdapterEvent::PlanRequest { .. }
        | AdapterEvent::PlanResolved { .. }) => {
            prompts::on_prompt_event(state, bumps, e).await;
            Inserted::UNSTORED
        }
        e @ (AdapterEvent::Status { .. }
        | AdapterEvent::PrLink { .. }
        | AdapterEvent::RateLimits { .. }
        | AdapterEvent::Title { .. }) => {
            status::on_status_event(state, e).await?;
            Inserted::UNSTORED
        }
        e @ (AdapterEvent::Diagnose { .. }
        | AdapterEvent::PtyChunk { .. }
        | AdapterEvent::SignInLink { .. }
        | AdapterEvent::TextDelta { .. }
        | AdapterEvent::GuardStepState { .. }
        | AdapterEvent::ReplyHeld { .. }
        | AdapterEvent::CommandResult { .. }) => {
            relay::on_relay_event(state, machine_id, user_id, e).await;
            Inserted::UNSTORED
        }
        AdapterEvent::Purged { local_id, command_id, outcome } => {
            let pool = state.pool();
            retrying(|| {
                crate::client_purge::answered(pool, machine_id, &local_id, command_id, outcome)
            })
            .await?;
            Inserted::UNSTORED
        }
        AdapterEvent::Todos { local_id, todos } => {
            record_todos(state.pool(), &local_id, &todos).await;
            Inserted::UNSTORED
        }
        _ => Inserted::UNSTORED,
    };
    tail.finish(state, bumps, inserted).await;
    Ok(())
}

/// Whether an event's `stream_events` row was newly written, and its id.
///
/// For Message/ToolUse we only stream to the webui if the event was *newly*
/// inserted — a daemon that replays a session's full history on reconnect
/// (e.g. after a self-update) would otherwise re-stream every message, forcing
/// clients to replay the whole conversation with a long visible lag. The
/// `ON CONFLICT DO NOTHING` dedup already drops the duplicate rows; gating the
/// broadcast on a real insert extends that dedup to the live stream.
#[derive(Clone, Copy)]
pub struct Inserted {
    newly: bool,
    /// Causal ordering key: stamped onto the live broadcast so it matches the
    /// reload path's `seq` (both are `stream_events.id`).
    seq: Option<i64>,
}

impl Inserted {
    /// An event with no `stream_events` row of its own.
    const UNSTORED: Self = Self { newly: true, seq: None };

    const fn from_seq(seq: Option<i64>) -> Self {
        Self { newly: seq.is_some(), seq }
    }
}

/// What an event leaves for after its handler: the activity bump and the live
/// stream broadcast.
struct Tail {
    bump: Option<String>,
    turn_id: Option<Uuid>,
    broadcast: Option<(String, cctui_proto::ws::AgentEvent)>,
}

impl Tail {
    fn of(adapter_id: &str, event: &AdapterEvent) -> Self {
        let bump = match event {
            AdapterEvent::Message { local_id, .. }
            | AdapterEvent::ToolUse { local_id, .. }
            | AdapterEvent::Status { local_id, .. } => Some(local_id.clone()),
            _ => None,
        };
        let turn_id = match event {
            AdapterEvent::Message { turn_id, .. } => *turn_id,
            _ => None,
        };
        let broadcast = match event {
            AdapterEvent::Message { local_id, payload, .. } => {
                crate::normalize::to_agent_event(adapter_id, "message", payload)
                    .map(|ae| (local_id.clone(), ae))
            }
            AdapterEvent::ToolUse { local_id, payload } => {
                crate::normalize::to_agent_event(adapter_id, "tool_use", payload)
                    .map(|ae| (local_id.clone(), ae))
            }
            AdapterEvent::TurnEnd { local_id, ts } => Some((
                local_id.clone(),
                cctui_proto::ws::AgentEvent::TurnEnd {
                    ts: ts.unwrap_or_else(|| chrono::Utc::now().timestamp()),
                    seq: None,
                },
            )),
            AdapterEvent::SessionEnded { local_id, reason } => crate::normalize::to_agent_event(
                adapter_id,
                "session_ended",
                &json!({ "reason": reason }),
            )
            .map(|ae| (local_id.clone(), ae)),
            _ => None,
        };
        Self { bump, turn_id, broadcast }
    }

    async fn finish<S: SessionsContext>(self, state: &S, bumps: &Bumps, inserted: Inserted) {
        let Self { bump, turn_id, broadcast } = self;
        // fold the tool-activity counters into the same heartbeat write for
        // a real `ToolCall` (a tool_result normalizes to `ToolResult` → plain bump).
        let tool_call = match &broadcast {
            Some((_, cctui_proto::ws::AgentEvent::ToolCall { tool, input, .. })) => {
                Some((tool.as_str(), input))
            }
            _ => None,
        };
        let tool_name = tool_call.map(|(tool, _)| tool);
        if let Some(id) = bump {
            let user_turn = is_user_turn(broadcast.as_ref().map(|(_, e)| e));
            bumps.note_activity(&id, inserted.newly, tool_name, user_turn);
            if inserted.newly
                && let Some((tool, input)) = tool_call
                && let Some(todos) = extract_todos(tool, input)
            {
                record_todos(state.pool(), &id, &todos).await;
            }
            if inserted.newly
                && let Some(op) = broadcast.as_ref().and_then(|(_, e)| task_op(e))
            {
                record_task_op(state.pool(), &id, op).await;
            }
        }
        if inserted.newly
            && let Some((session_id, mut data)) = broadcast
        {
            if let Some(seq) = inserted.seq {
                data.set_seq(seq);
            }
            if let Some(turn_id) = turn_id {
                data.set_turn_id(turn_id);
            }
            state.bus().publish_server(cctui_proto::ws::ServerEvent::Stream { session_id, data });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The turn end must reach clients as `AgentEvent::TurnEnd` — the kind the
    /// webui already drops its activity indicator on — so idle does not wait
    /// for the next status poll.
    #[test]
    fn a_turn_end_broadcasts_a_client_visible_turn_end() {
        let tail = Tail::of(
            "claude-code",
            &AdapterEvent::TurnEnd { local_id: "sess-1".into(), ts: Some(7) },
        );
        match tail.broadcast {
            Some((session_id, cctui_proto::ws::AgentEvent::TurnEnd { ts, seq })) => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(ts, 7);
                assert_eq!(seq, None);
            }
            other => panic!("expected a broadcast turn_end, got {other:?}"),
        }
        assert!(tail.bump.is_none(), "a turn ending is not activity");
    }

    /// A daemon too old to stamp `ts` still has to land at a sane timestamp.
    #[test]
    fn a_turn_end_without_a_timestamp_is_stamped_on_arrival() {
        let before = chrono::Utc::now().timestamp();
        let tail =
            Tail::of("codex", &AdapterEvent::TurnEnd { local_id: "sess-2".into(), ts: None });
        match tail.broadcast {
            Some((_, cctui_proto::ws::AgentEvent::TurnEnd { ts, .. })) => assert!(ts >= before),
            other => panic!("expected a broadcast turn_end, got {other:?}"),
        }
    }
}
