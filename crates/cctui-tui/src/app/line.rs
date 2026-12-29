use cctui_proto::injected::{InjectedBlock, InjectedKind, split_injected};
use cctui_proto::ws::AgentEvent;

use super::state::{
    ContextBlock, ConversationLine, LineKind, LineStatus, ToolCategory, TurnFooter,
};
use super::transcript;

fn remove_tag_pair(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(start) = text.find(&open)
        && let Some(end) = text[start..].find(&close)
    {
        let end_pos = start + end + close.len();
        let mut result = text[..start].to_string();
        result.push_str(&text[end_pos..]);
        return remove_tag_pair(&result, tag);
    }
    text.to_string()
}

/// `text` without terminal escape sequences. A bracket alone is the human's own:
/// `items[0]` and `[5m]` are no colours.
fn strip_ansi_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = after_escape(&rest[at + 1..]);
    }
    out.push_str(rest);
    out
}

/// What follows the sequence whose escape character stood before `text`. An
/// unfinished window title takes nothing with it, and a title is one line.
fn after_escape(text: &str) -> &str {
    if let Some(title) = text.strip_prefix(']') {
        return title.find(char::is_control).map_or(title, |end| {
            let rest = &title[end..];
            if !rest.starts_with(['\x07', '\x1b']) {
                return title;
            }
            rest.strip_prefix('\x07').or_else(|| rest.strip_prefix("\x1b\\")).unwrap_or(rest)
        });
    }
    let (text, held) =
        text.strip_prefix('[').map_or((text, ' '..='/'), |colours| (colours, ' '..='?'));
    let last = text.trim_start_matches(|c: char| held.contains(&c));
    last.strip_prefix(|c: char| ('0'..='~').contains(&c)).unwrap_or(last)
}

/// What the human wrote, as the webui shows it: only what the harness adds and
/// terminal escapes go. A turn the harness or cctui wrote never gets here
/// ([`prose_line`]), so any other tag or `<` is part of the message.
/// `None` when nothing is left.
fn clean_user_message(text: &str) -> Option<String> {
    let text = remove_tag_pair(text, "system-reminder");
    let text = strip_ansi_codes(&remove_tag_pair(&text, "local-command-caveat"));
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A queue record: the enqueued prompt is the human's own message waiting its
/// turn, and only a withdrawal is worth a line of its own. A bodiless `dequeued`
/// is the agent picking the prompt up — the real turn follows, so it shows
/// nothing.
fn queue_op_line(content: &str, operation: Option<&str>, ts: i64) -> Option<ConversationLine> {
    let body = content.trim();
    match operation.unwrap_or("queued") {
        "queued" if !body.is_empty() => {
            Some(ConversationLine::new(LineKind::User, body, ts).with_status(LineStatus::Queued))
        }
        "removed" | "cleared" if !body.is_empty() => {
            Some(ConversationLine::new(LineKind::System, body, ts).with_status(LineStatus::Removed))
        }
        _ => None,
    }
}

fn context_block(block: &InjectedBlock<'_>) -> ContextBlock {
    let label = match block.kind {
        InjectedKind::SessionContext => "session context".to_owned(),
        InjectedKind::PreviousConversation => block.attr("session").map_or_else(
            || "previous conversation".to_owned(),
            |name| format!("previous conversation · {name}"),
        ),
    };
    ContextBlock { label, body: block.body.to_owned() }
}

/// Splits the cctui wrappers leading a turn off its prose: a turn with prose
/// keeps its own kind and carries them, one with none is a context line.
fn user_line(text: &str, ts: i64, meta: bool) -> Option<ConversationLine> {
    let (blocks, prose) = split_injected(text);
    if blocks.is_empty() {
        return prose_line(text, ts, meta);
    }
    let context: Vec<ContextBlock> = blocks.iter().map(context_block).collect();
    let mut line = Some(prose)
        .filter(|p| !p.trim().is_empty())
        .and_then(|p| prose_line(p, ts, meta))
        .unwrap_or_else(|| {
            let labels = context.iter().map(|c| c.label.as_str()).collect::<Vec<_>>().join(", ");
            ConversationLine::new(LineKind::Context, labels, ts)
        });
    line.context = context;
    Some(line)
}

/// What the harness puts in place of a loop's prompt when it wakes the agent.
/// Mirrors `POLL_SENTINELS` in the webui.
const LOOP_TICKS: [&str; 2] = ["<<autonomous-loop>>", "<<autonomous-loop-dynamic>>"];

/// Classifies a user turn's prose: peer relay, marker, injected, or human.
fn prose_line(text: &str, ts: i64, meta: bool) -> Option<ConversationLine> {
    if let Some(peer) = transcript::parse_peer_message(text) {
        let mut line = ConversationLine::new(LineKind::Peer, peer.body, ts);
        line.peer_from = peer.from;
        line.peer_room = peer.room;
        return Some(line);
    }
    if transcript::parse_room_joined(text).is_some() {
        return Some(ConversationLine::new(LineKind::Marker, "joined a room", ts));
    }
    if let Some(peer) = transcript::parse_linked(text) {
        return Some(ConversationLine::new(LineKind::Marker, format!("linked with {peer}"), ts));
    }
    if let Some(events) = transcript::inbox_events(text) {
        return Some(ConversationLine::new(LineKind::System, format!("inbox:\n{events}"), ts));
    }
    if let Some(prompt) = transcript::timer_wake(text) {
        return Some(ConversationLine::new(LineKind::System, format!("timer: {prompt}"), ts));
    }
    if transcript::looks_keepalive_tick(text) {
        return Some(ConversationLine::new(LineKind::Marker, "keep-alive tick", ts));
    }
    // `meta` is set authoritatively at the adapter layer; `looks_meta` catches
    // the turns it misses.
    let tick = LOOP_TICKS.iter().any(|tick| text.trim_start().starts_with(tick));
    if meta || tick || transcript::looks_meta(text) {
        return Some(ConversationLine::new(LineKind::System, text.trim(), ts));
    }
    clean_user_message(text).map(|cleaned| ConversationLine::new(LineKind::User, cleaned, ts))
}

/// Only annotations with something to show become a line.
fn annotation_line(content: &str, ts: i64) -> Option<ConversationLine> {
    let (kind, detail) = transcript::parse_annotation(content);
    match kind {
        "turn_duration" => {
            let ms: u64 = detail.trim().parse().ok()?;
            if ms == 0 {
                return None;
            }
            let mut line = ConversationLine::new(LineKind::Summary, String::new(), ts);
            line.footer = Some(TurnFooter { duration_ms: Some(ms), ..TurnFooter::default() });
            Some(line)
        }
        "stop_hook_summary" if !detail.trim().is_empty() => {
            Some(ConversationLine::new(LineKind::Marker, format!("hook: {}", detail.trim()), ts))
        }
        _ => None,
    }
}

fn text_line(event: &AgentEvent) -> Option<ConversationLine> {
    let AgentEvent::Text { content, meta, ts, kind, operation, message_id, usage, turn_id, .. } =
        event
    else {
        return None;
    };
    // Streaming emits an empty text event before the populated one.
    if content.trim().is_empty() {
        return None;
    }
    let mut line = match kind.as_deref() {
        Some(k @ ("thinking" | "redacted_thinking")) => ConversationLine::new(
            LineKind::Thinking { redacted: k == "redacted_thinking" },
            content.clone(),
            *ts,
        ),
        // Markers carry no user prefix, so they must be claimed before the
        // assistant fallthrough or they read as assistant prose.
        Some("system_marker") => ConversationLine::new(LineKind::Marker, content.clone(), *ts),
        Some("queue_op") => return queue_op_line(content, operation.as_deref(), *ts),
        Some("turn_annotation") => return annotation_line(content, *ts),
        _ if content.starts_with(transcript::USER_PREFIX) => {
            user_line(content[transcript::USER_PREFIX.len()..].trim_start(), *ts, *meta)?
        }
        None if tool_block(content).starts_with(TOOL_BLOCK_PREFIX) => {
            ConversationLine::new(LineKind::Marker, tool_block_notice(tool_block(content)), *ts)
        }
        _ => {
            let mut line = ConversationLine::new(LineKind::Assistant, content.clone(), *ts);
            line.footer = usage.as_ref().map(|u| TurnFooter {
                duration_ms: None,
                tokens_in: Some(u.tokens_in),
                tokens_out: Some(u.tokens_out),
                needs_action: false,
            });
            line
        }
    };
    line.message_id.clone_from(message_id);
    line.turn_id = *turn_id;
    Some(line)
}

/// What the gateway's tool guard puts in place of a call it refused. The harness
/// stores it as assistant prose; it is cctui speaking, not the model.
const TOOL_BLOCK_PREFIX: &str = "⛔ cctui blocked a";

/// The block without the line in front that tells the model where its call went.
fn tool_block(content: &str) -> &str {
    content
        .strip_prefix("⛔ Your ")
        .and_then(|rest| rest.split_once('\n'))
        .map_or(content, |(_, block)| block)
}

/// The notice without the instruction addressed to the model.
fn tool_block_notice(content: &str) -> String {
    let notice = content.split_once(". Rewrite").map_or(content, |(head, _)| head);
    notice.trim_start_matches('⛔').trim().to_owned()
}

/// Every marker becomes the chip the webui's `<img>` stands for; a body of
/// nothing but images becomes an image line.
fn with_images(mut line: ConversationLine) -> ConversationLine {
    let markers = cctui_clientcore::images::scan(&line.text);
    if markers.is_empty() {
        return line;
    }
    line.image_ids = markers.iter().map(|m| m.id.clone()).collect();
    // Only the agent's own picture is an image line; a user message keeps its
    // own kind so the transcript filters still read it as the human's turn.
    if cctui_clientcore::images::is_only_images(&line.text)
        && matches!(line.kind, LineKind::Assistant | LineKind::Reply)
    {
        line.kind = LineKind::Image;
    }
    line.text = cctui_clientcore::images::substitute(&line.text);
    line
}

/// One event, at most one line.
///
/// Events with nothing to show — heartbeats, turn ends, the empty text event
/// that precedes a streamed message — return `None` rather than a blank row.
pub fn agent_event_to_line(event: &AgentEvent) -> Option<ConversationLine> {
    line_of(event).map(with_images)
}

fn line_of(event: &AgentEvent) -> Option<ConversationLine> {
    match event {
        AgentEvent::Text { .. } => text_line(event),
        AgentEvent::ToolCall { tool, input, kind, tool_use_id, ts, .. } => {
            // A historical ask or plan renders as its questions rather than raw
            // JSON; everything else takes the generic one-line summary.
            let detail = super::prompt::historical_tool_text(tool, input)
                .unwrap_or_else(|| crate::views::sessions::format_tool_input(tool, input));
            let mut line = ConversationLine::new(
                LineKind::Tool { category: ToolCategory::of(tool, kind.as_deref()) },
                detail,
                *ts,
            );
            line.tool = Some(tool.clone());
            line.tool_use_id.clone_from(tool_use_id);
            // Edit/Write inputs become an inline diff at render time.
            if matches!(tool.as_str(), "Edit" | "Write") {
                line.tool_input = Some(input.clone());
            }
            Some(line)
        }
        AgentEvent::ToolResult { tool, output_summary, error, tool_use_id, ts, .. } => {
            let kind = LineKind::Result { error: *error };
            let mut line = ConversationLine::new(kind, output_summary.clone(), *ts);
            line.tool = (!tool.is_empty()).then(|| tool.clone());
            line.tool_use_id.clone_from(tool_use_id);
            Some(line)
        }
        AgentEvent::Heartbeat { .. } | AgentEvent::TurnEnd { .. } => None,
        AgentEvent::ContextReset { ts, .. } => {
            Some(ConversationLine::new(LineKind::Reset, "context reset (/clear)", *ts))
        }
        AgentEvent::CompactSummary { content, ts, .. } => (!content.trim().is_empty())
            .then(|| ConversationLine::new(LineKind::Compact, content.clone(), *ts)),
        AgentEvent::TurnSummary { detail, status_category, needs_action, ts, .. } => {
            let text = if detail.trim().is_empty() {
                status_category.as_deref().unwrap_or_default().trim()
            } else {
                detail.trim()
            };
            if text.is_empty() {
                return None;
            }
            let mut line = ConversationLine::new(LineKind::Summary, text, *ts);
            line.footer = Some(TurnFooter { needs_action: *needs_action, ..TurnFooter::default() });
            Some(line)
        }
        AgentEvent::Reply { content, ts, turn_id, .. } => {
            if content.trim().is_empty() {
                return None;
            }
            let mut line = ConversationLine::new(LineKind::Reply, content.clone(), *ts);
            line.turn_id = *turn_id;
            Some(line)
        }
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use cctui_proto::models::TokenUsage;
    use cctui_proto::ws::AgentEvent;
    use serde_json::json;

    use super::agent_event_to_line;
    use crate::app::state::{ConversationLine, LineKind, LineStatus, ToolCategory};

    fn queue_op(content: &str, operation: &str) -> AgentEvent {
        AgentEvent::Text {
            content: content.to_owned(),
            meta: false,
            kind: Some("queue_op".to_owned()),
            operation: Some(operation.to_owned()),
            ts: 100,
            message_id: None,
            usage: None,
            seq: Some(7),
            turn_id: None,
            degraded: false,
        }
    }

    fn text(content: &str, kind: Option<&str>) -> AgentEvent {
        AgentEvent::Text {
            content: content.to_owned(),
            meta: false,
            kind: kind.map(str::to_owned),
            operation: None,
            ts: 100,
            message_id: None,
            usage: None,
            seq: Some(1),
            turn_id: None,
            degraded: false,
        }
    }

    fn line(event: &AgentEvent) -> ConversationLine {
        agent_event_to_line(event).expect("a line")
    }

    #[test]
    fn thinking_is_its_own_kind_and_not_assistant_prose() {
        let ln = line(&text("weighing two parsers", Some("thinking")));
        assert_eq!(ln.kind, LineKind::Thinking { redacted: false });
        assert_eq!(ln.text, "weighing two parsers");
        assert!(ln.collapsible());

        let redacted = line(&text("\u{fffd}", Some("redacted_thinking")));
        assert_eq!(redacted.kind, LineKind::Thinking { redacted: true });
    }

    #[test]
    fn an_empty_text_event_produces_no_line() {
        assert!(agent_event_to_line(&text("   ", None)).is_none());
        assert!(agent_event_to_line(&text("", Some("thinking"))).is_none());
    }

    #[test]
    fn heartbeats_and_turn_ends_produce_no_line() {
        let beat =
            AgentEvent::Heartbeat { tokens_in: 1, tokens_out: 2, cost_usd: 0.1, ts: 1, seq: None };
        assert!(agent_event_to_line(&beat).is_none());
        assert!(agent_event_to_line(&AgentEvent::TurnEnd { ts: 1, seq: None }).is_none());
    }

    #[test]
    fn a_user_turn_keeps_its_prose_and_loses_the_storage_prefix() {
        let ln = line(&text("▷ User: refactor the parser", None));
        assert_eq!(ln.kind, LineKind::User);
        assert_eq!(ln.text, "refactor the parser");
    }

    #[test]
    fn an_injected_user_turn_reads_as_system() {
        let ln = line(&text("▷ User: <task-notification>agent done</task-notification>", None));
        assert_eq!(ln.kind, LineKind::System);
    }

    #[test]
    fn what_cctui_and_a_loop_tell_the_agent_is_not_the_humans_turn() {
        let notice = "<cctuiverse-linked peer=\"bob\" id=\"remote:1\">\n\
                      You are now linked.\n</cctuiverse-linked>";
        for before in ["", "Another Claude session sent a message:\n"] {
            let ln = line(&text(&format!("▷ User: {before}{notice}"), None));
            assert_eq!(ln.kind, LineKind::Marker);
            assert_eq!(ln.text, "linked with bob");
        }
        let quoted = line(&text(&format!("▷ User: what is this?\n{notice}"), None));
        assert_eq!(quoted.kind, LineKind::User);
        assert!(quoted.text.ends_with(notice), "{}", quoted.text);
        for tick in ["<<autonomous-loop>>", "<<autonomous-loop-dynamic>>"] {
            let ln = line(&text(&format!("▷ User: {tick}"), None));
            assert_eq!(ln.kind, LineKind::System, "{tick}");
        }
    }

    #[test]
    fn an_unfinished_window_title_does_not_take_the_lines_after_it() {
        let ln = line(&text("▷ User: \x1b]0;make\nit \x1b[31mfailed\x1b[0m here", None));
        assert_eq!(ln.text, "0;make\nit failed here");
    }

    #[test]
    fn a_peer_relay_becomes_a_peer_line_with_its_sender() {
        let ln = line(&text(
            "▷ User: Another Claude session sent a message:\n<cross-session-message from=\"a-1\" from-name=\"lane-b\">rebase please</cross-session-message>",
            None,
        ));
        assert_eq!(ln.kind, LineKind::Peer);
        assert_eq!(ln.peer_from.as_deref(), Some("lane-b"));
        assert_eq!(ln.text, "rebase please");
    }

    #[test]
    fn a_peer_message_under_the_namespaced_tag_is_a_peer_line() {
        let ln = line(&text(
            "▷ User: <cctui-peer-message from=\"a-1\" from-name=\"lane-b\">\nrebase please\n</cctui-peer-message>",
            None,
        ));
        assert_eq!(ln.kind, LineKind::Peer);
        assert_eq!(ln.peer_from.as_deref(), Some("lane-b"));
        assert_eq!(ln.text, "rebase please");
    }

    #[test]
    fn a_spawn_turn_splits_into_a_collapsed_context_row_and_the_ask() {
        for (open, close) in [
            ("<cctui-session-context>", "</cctui-session-context>"),
            ("<session-context>", "</session-context>"),
        ] {
            let ln = line(&text(
                &format!("▷ User: {open}\nsession: lane d\ncwd: /w\n{close}\n\nfix the parser"),
                None,
            ));
            assert_eq!(ln.kind, LineKind::User, "{open}");
            assert_eq!(ln.text, "fix the parser");
            assert_eq!(ln.context.len(), 1);
            assert_eq!(ln.context[0].label, "session context");
            assert_eq!(ln.context[0].body, "session: lane d\ncwd: /w");
            assert!(ln.collapsible(), "the context rows expand on the line's toggle");
        }
    }

    #[test]
    fn a_follow_up_carries_both_blocks_labelled_with_the_previous_session() {
        let ln = line(&text(
            "▷ User: <cctui-session-context>\nx\n</cctui-session-context>\n\n\
             <cctui-previous-conversation session=\"wave 3\" id=\"s-1\">\nbrief\n\
             </cctui-previous-conversation>\n\nContinue from this.",
            None,
        ));
        assert_eq!(ln.kind, LineKind::User);
        assert_eq!(ln.text, "Continue from this.");
        let labels: Vec<&str> = ln.context.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["session context", "previous conversation · wave 3"]);
    }

    #[test]
    fn a_chain_follow_up_carries_its_previous_sessions_as_one_block() {
        let ln = line(&text(
            "▷ User: <cctui-session-context>\nx\n</cctui-session-context>\n\n\
             <cctui-previous-sessions>\n\
             <cctui-previous-conversation n=\"1\" session=\"a\" id=\"s-1\">\nold\n\
             </cctui-previous-conversation>\n\
             <cctui-previous-conversation n=\"2\" session=\"b\" id=\"s-2\">\nnewer\n\
             </cctui-previous-conversation>\n\
             </cctui-previous-sessions>\n\nContinue from this.",
            None,
        ));
        assert_eq!(ln.kind, LineKind::User);
        assert_eq!(ln.text, "Continue from this.");
        let labels: Vec<&str> = ln.context.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["session context", "previous conversation"]);
        assert!(ln.context[1].body.contains("newer"), "{}", ln.context[1].body);
    }

    #[test]
    fn a_turn_of_only_injected_blocks_is_a_context_line() {
        let ln = line(&text("▷ User: <cctui-session-context>\nx\n</cctui-session-context>", None));
        assert_eq!(ln.kind, LineKind::Context);
        assert_eq!(ln.text, "session context");
        assert_eq!(ln.context.len(), 1);
    }

    #[test]
    fn a_wrapper_quoted_mid_message_stays_the_humans_turn() {
        let ln = line(&text(
            "▷ User: why does this show up:\n<session-context>\ncwd: /w\n</session-context>",
            None,
        ));
        assert_eq!(ln.kind, LineKind::User);
        assert!(ln.context.is_empty());
        assert!(!ln.collapsible());
    }

    #[test]
    fn a_keepalive_tick_collapses_to_a_marker() {
        let ln = line(&text("▷ User: [cctui keep-alive 2/6]", None));
        assert_eq!(ln.kind, LineKind::Marker);
    }

    #[test]
    fn what_cctui_delivers_is_never_the_humans_turn() {
        for (said, kind, shown) in [
            (
                "[cctui keep-alive timer 2026-12-25T09:00:00Z] check CI",
                LineKind::System,
                "timer: check CI",
            ),
            (
                "[cctui inbox: 1 event]\n1. (n8n, t) ticket moved",
                LineKind::System,
                "inbox:\n1. (n8n, t) ticket moved",
            ),
            (
                "<cctuiverse-linked peer=\"bob\" id=\"x\">\nhi\n</cctuiverse-linked>",
                LineKind::Marker,
                "linked with bob",
            ),
        ] {
            let ln = line(&text(&format!("▷ User: {said}"), None));
            assert_eq!((ln.kind, ln.text.as_str()), (kind, shown));
        }
    }

    #[test]
    fn a_queued_prompt_is_the_humans_own_line_and_a_withdrawal_is_marked() {
        let queued = line(&queue_op("ship it", "queued"));
        assert_eq!(queued.kind, LineKind::User);
        assert_eq!(queued.status, Some(LineStatus::Queued));
        assert_eq!(queued.text, "ship it");

        let removed = line(&queue_op("ship it", "removed"));
        assert_eq!(removed.status, Some(LineStatus::Removed));

        assert!(
            agent_event_to_line(&queue_op("ship it", "dequeued")).is_none(),
            "the agent taking a prompt off the queue is followed by the real turn"
        );
        assert!(agent_event_to_line(&queue_op("  ", "queued")).is_none());
    }

    #[test]
    fn a_system_marker_is_not_mistaken_for_assistant_prose() {
        let ln = line(&text("session hibernated", Some("system_marker")));
        assert_eq!(ln.kind, LineKind::Marker);
    }

    #[test]
    fn assistant_usage_becomes_the_turn_footer() {
        let AgentEvent::Text { content, ts, .. } = text("done", None) else { unreachable!() };
        let event = AgentEvent::Text {
            content,
            meta: false,
            kind: None,
            operation: None,
            ts,
            message_id: Some("m-1".to_owned()),
            usage: Some(TokenUsage {
                tokens_in: 12_400,
                tokens_out: 1_100,
                cost_usd: 0.4,
                ..TokenUsage::default()
            }),
            seq: Some(2),
            turn_id: None,
            degraded: false,
        };
        let ln = line(&event);
        assert_eq!(ln.kind, LineKind::Assistant);
        assert_eq!(ln.message_id.as_deref(), Some("m-1"));
        let footer = ln.footer.expect("a footer");
        assert_eq!(footer.tokens_in, Some(12_400));
        assert_eq!(footer.tokens_out, Some(1_100));
    }

    #[test]
    fn a_turn_duration_annotation_becomes_a_footer_and_the_rest_vanish() {
        let ln = line(&text("turn_duration:38000", Some("turn_annotation")));
        assert_eq!(ln.kind, LineKind::Summary);
        assert_eq!(ln.footer.expect("a footer").duration_ms, Some(38_000));

        let file_history = text("file_history:src/a.rs", Some("turn_annotation"));
        assert!(agent_event_to_line(&file_history).is_none());
        assert!(agent_event_to_line(&text("turn_duration:0", Some("turn_annotation"))).is_none());
    }

    #[test]
    fn a_tool_call_carries_its_name_and_category() {
        let event = AgentEvent::ToolCall {
            tool: "Read".to_owned(),
            input: json!({"file_path": "src/parser.rs"}),
            kind: None,
            tool_use_id: Some("toolu_r".to_owned()),
            ts: 1,
            seq: Some(3),
        };
        let ln = line(&event);
        assert_eq!(ln.kind, LineKind::Tool { category: ToolCategory::Read });
        assert_eq!(ln.tool.as_deref(), Some("Read"));
        assert_eq!(ln.tool_use_id.as_deref(), Some("toolu_r"));
        assert!(ln.text.contains("src/parser.rs"));
        assert!(ln.tool_input.is_none(), "only Edit/Write keep their input for a diff");
    }

    #[test]
    fn an_edit_keeps_its_input_so_the_view_can_diff_it() {
        let event = AgentEvent::ToolCall {
            tool: "Edit".to_owned(),
            input: json!({"file_path": "a.rs", "old_string": "a", "new_string": "b"}),
            kind: None,
            tool_use_id: None,
            ts: 1,
            seq: Some(4),
        };
        let ln = line(&event);
        assert_eq!(ln.kind, LineKind::Tool { category: ToolCategory::Write });
        assert!(ln.tool_input.is_some());
    }

    #[test]
    fn a_provider_executed_tool_gets_the_server_category() {
        let event = AgentEvent::ToolCall {
            tool: "web_search".to_owned(),
            input: json!({}),
            kind: Some("server_tool_use".to_owned()),
            tool_use_id: None,
            ts: 1,
            seq: Some(5),
        };
        assert_eq!(line(&event).kind, LineKind::Tool { category: ToolCategory::Server });
    }

    #[test]
    fn a_failed_result_carries_the_error_flag_and_its_tool() {
        let event = AgentEvent::ToolResult {
            tool: "Bash".to_owned(),
            output_summary: "exit 101 · 3 failed".to_owned(),
            kind: None,
            tool_use_id: Some("toolu_b".to_owned()),
            error: true,
            ts: 1,
            seq: Some(6),
        };
        let ln = line(&event);
        assert_eq!(ln.kind, LineKind::Result { error: true });
        assert_eq!(ln.tool.as_deref(), Some("Bash"));
        assert_eq!(ln.text, "exit 101 · 3 failed");
        assert_eq!(ln.tool_use_id.as_deref(), Some("toolu_b"));
        assert!(ln.collapsible());
    }

    #[test]
    fn a_gateway_tool_block_is_a_marker_not_assistant_prose() {
        let block = "⛔ cctui blocked a Bash call: it contains a forbidden term (\"a****e\"). Rewrite it without internal references.";
        for front in ["", "⛔ Your Bash call was held back before it ran.\n"] {
            let ln = line(&text(&format!("{front}{block}"), None));
            assert_eq!(ln.kind, LineKind::Marker);
            assert_eq!(
                ln.text,
                "cctui blocked a Bash call: it contains a forbidden term (\"a****e\")"
            );
        }
    }

    #[test]
    fn reset_and_compact_are_distinct_kinds() {
        assert_eq!(line(&AgentEvent::ContextReset { ts: 1, seq: None }).kind, LineKind::Reset);
        let compact =
            AgentEvent::CompactSummary { content: "we did X".to_owned(), ts: 1, seq: None };
        let ln = line(&compact);
        assert_eq!(ln.kind, LineKind::Compact);
        assert_eq!(ln.text, "we did X");
        assert!(
            agent_event_to_line(&AgentEvent::CompactSummary {
                content: " ".to_owned(),
                ts: 1,
                seq: None,
            })
            .is_none()
        );
    }

    #[test]
    fn a_turn_summary_falls_back_to_its_status_category() {
        let event = AgentEvent::TurnSummary {
            detail: "  ".to_owned(),
            status_category: Some("waiting_on_you".to_owned()),
            needs_action: true,
            ts: 1,
            seq: None,
        };
        let ln = line(&event);
        assert_eq!(ln.kind, LineKind::Summary);
        assert_eq!(ln.text, "waiting_on_you");
        assert!(ln.footer.expect("a footer").needs_action);
    }

    #[test]
    fn an_agent_posted_image_becomes_an_image_line_with_its_blob_id() {
        let ln = line(&text("![diagram.png](cctui-img://img-7)", None));
        assert_eq!(ln.kind, LineKind::Image);
        assert_eq!(ln.text, "[image: diagram.png]");
        assert_eq!(ln.image_ids, ["img-7"]);
    }

    #[test]
    fn a_picture_inside_prose_keeps_its_prose_and_still_carries_the_id() {
        let ln = line(&text("here it is ![a.png](cctui-img://1)", None));
        assert_eq!(ln.kind, LineKind::Assistant);
        assert_eq!(ln.text, "here it is [image: a.png]");
        assert_eq!(ln.image_ids, ["1"]);
    }

    #[test]
    fn a_users_own_image_stays_the_humans_turn() {
        let ln = line(&text("▷ User: ![shot.png](cctui-img://2)", None));
        assert_eq!(ln.kind, LineKind::User, "the transcript filters read this as the human");
        assert_eq!(ln.text, "[image: shot.png]");
        assert_eq!(ln.image_ids, ["2"]);
    }

    #[test]
    fn an_empty_reply_is_dropped() {
        let event = AgentEvent::Reply { content: " ".to_owned(), ts: 1, seq: None, turn_id: None };
        assert!(agent_event_to_line(&event).is_none());
    }
}
