//! Server-side markdown rendering of a normalized transcript, the Rust
//! counterpart of `conversationToMarkdown` (`webui/src/lib/export.ts`).
//!
//! Input is what [`crate::normalize::for_client`] already produced, so roles are
//! decided by [`crate::normalize::client_category`] and this module never
//! re-derives them. `CctuiHistory` is the first consumer; a topic's predecessor
//! brief is meant to be the second, which is why the byte budget and the role
//! filter are parameters rather than constants.

use std::fmt::Write as _;

use cctui_proto::thread::{ThreadConversationPage, ThreadCursor, ThreadEntry};
use serde_json::Value;

pub use cctui_server_kernel::sessions_types::{Header, Rendered, RenderedThread};

/// The prefix `normalize` stores a human turn under.
const USER_PREFIX: &str = "▷ User:";

/// A single tool argument blob is not a transcript; summarise it.
const TOOL_SNIPPET: usize = 400;

fn text_of(payload: &Value) -> Option<String> {
    let s = |k: &str| payload.get(k).and_then(Value::as_str);
    match s("type").unwrap_or_default() {
        "text" => {
            let content = s("content").unwrap_or_default();
            Some(content.strip_prefix(USER_PREFIX).unwrap_or(content).trim().to_owned())
        }
        "reply" => s("text").or_else(|| s("content")).map(str::to_owned),
        "tool_call" => {
            let input = payload.get("input").map_or_else(String::new, |v| {
                v.as_str().map_or_else(|| v.to_string(), str::to_owned)
            });
            Some(snippet(input.trim(), TOOL_SNIPPET))
        }
        "tool_result" => {
            let out = payload.get("output_summary").map_or_else(String::new, |v| {
                v.as_str().map_or_else(
                    || v.to_string(),
                    |s| {
                        cctui_server_kernel::blobs_types::readable_result(s)
                            .unwrap_or_else(|| s.to_owned())
                    },
                )
            });
            Some(snippet(out.trim(), TOOL_SNIPPET))
        }
        "turn_summary" => s("detail").or_else(|| s("status_category")).map(str::to_owned),
        "context_reset" => Some("context reset".to_owned()),
        "compact_summary" => s("content").or_else(|| s("text")).map(str::to_owned),
        _ => None,
    }
}

/// Truncate on a char boundary, marking the cut.
#[must_use]
pub fn snippet(raw: &str, max: usize) -> String {
    if raw.chars().count() <= max {
        return raw.to_owned();
    }
    let kept: String = raw.chars().take(max).collect();
    format!("{kept}…")
}

/// The categories [`crate::normalize::client_category`] gives, which head the blocks.
const ROLES: [&str; 18] = [
    "assistant",
    "thinking",
    "redacted",
    "attachment",
    "user",
    "context",
    "peer",
    "system",
    "tool",
    "mcp",
    "server_tool",
    "result",
    "server_result",
    "error",
    "marker",
    "summary",
    "compact",
    "reset",
];

/// Whether a line of a body reads as something this module writes between them.
fn reads_as_ours(line: &str) -> bool {
    let line = line.trim();
    line.starts_with("--- generation ")
        || line.starts_with("[older entries: ")
        || line.strip_prefix("**").and_then(|l| l.strip_suffix("**")).is_some_and(|head| {
            let role = head.split_once(':').map_or(head, |(role, _)| role);
            ROLES.contains(&role.trim())
        })
}

/// A code fence left open.
#[derive(Clone, Copy)]
struct Fence {
    mark: char,
    len: usize,
    /// Spaces before it, which its end takes too to stay in the same list item.
    indent: usize,
    /// Where the text of the list item begins whose first line opened it.
    column: usize,
}

/// Where the text of `line` begins behind the markers of the list items it opens.
fn behind_markers(line: &str) -> usize {
    let mut at = 0;
    loop {
        let item = line[at..].trim_start_matches(' ');
        let digits = item.bytes().take_while(u8::is_ascii_digit).count();
        let marker = match item.as_bytes().get(digits) {
            Some(b'-' | b'*' | b'+') if digits == 0 => 1,
            Some(b'.' | b')') if (1..=9).contains(&digits) => digits + 1,
            _ => return at,
        };
        let text = item[marker..].trim_start_matches(' ');
        if text.len() == item.len() - marker {
            return at;
        }
        at = line.len() - text.len();
    }
}

/// The code fence open after `line`.
fn fence_after(open: Option<Fence>, line: &str) -> Option<Fence> {
    let spaces = line.len() - line.trim_start_matches(' ').len();
    // A list item ends, and its fence with it, at a line that is not indented like it.
    let open = open.filter(|fence| line.trim().is_empty() || spaces >= fence.column);
    let column = open.map_or_else(|| behind_markers(line), |fence| fence.column);
    let text = line.get(column..).unwrap_or_default().trim_start_matches(' ');
    let Some(mark) = text.chars().next().filter(|c| matches!(*c, '`' | '~')) else { return open };
    let run = text.chars().take_while(|c| *c == mark).count();
    let indent = line.len() - text.len();
    if run < 3 || indent - column > 3 {
        return open;
    }
    let rest = &text[run..];
    match open {
        Some(fence) if fence.mark == mark && run >= fence.len && rest.trim().is_empty() => None,
        None if mark == '~' || !rest.contains('`') => {
            Some(Fence { mark, len: run, indent, column })
        }
        _ => open,
    }
}

/// `body` as it can stand between others: a line that reads as one of our
/// headings is escaped, so no text speaks as another turn, and a code fence
/// left open is closed, so it does not take the rest of the document with it.
fn contained(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut open = None;
    // A lone carriage return ends a line in markdown too.
    for piece in body.split_inclusive(['\n', '\r']) {
        let line = piece.trim_end_matches(['\n', '\r']);
        if reads_as_ours(line) {
            out.push('\\');
        }
        out.push_str(piece);
        open = fence_after(open, line);
    }
    if let Some(fence) = open {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', fence.indent));
        out.extend(std::iter::repeat_n(fence.mark, fence.len));
    }
    out
}

/// `text` as it can stand in a heading.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One event as a markdown block, or `None` when it renders to nothing.
#[must_use]
pub fn block(payload: &Value) -> Option<(&'static str, String)> {
    let (role, tool) = crate::normalize::client_category(payload);
    if role.is_empty() {
        return None;
    }
    let body = text_of(payload)?;
    if body.trim().is_empty() {
        return None;
    }
    let body = contained(&body);
    let rendered = tool.map_or_else(
        || format!("**{role}**\n\n{body}"),
        |tool| format!("**{role}: {}**\n\n{body}", one_line(&tool)),
    );
    Some((role, rendered))
}

/// Render `events` — `(seq, normalized payload)`, oldest first — keeping only
/// `roles` when it is non-empty, within `budget` bytes of body text.
///
/// The budget is spent from the NEWEST end: a truncated page keeps the tail of
/// the conversation, which is what a reader asking "what happened here" wants.
#[must_use]
pub fn render(
    header: &Header,
    events: &[(i64, Value)],
    roles: &[String],
    budget: usize,
) -> Rendered {
    let wanted = |role: &str| roles.is_empty() || roles.iter().any(|r| r == role);
    let mut blocks: Vec<(i64, String)> = Vec::new();
    let mut spent = 0usize;
    let mut truncated = false;
    for (seq, payload) in events.iter().rev() {
        let Some((role, text)) = block(payload) else { continue };
        if !wanted(role) {
            continue;
        }
        if spent + text.len() > budget && !blocks.is_empty() {
            truncated = true;
            break;
        }
        spent += text.len();
        blocks.push((*seq, text));
    }
    blocks.reverse();

    let mut out = String::with_capacity(spent + 256);
    out.push_str(&head(header));
    for (i, (_, text)) in blocks.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(text);
    }
    out.push('\n');
    Rendered {
        text: out,
        events: blocks.len(),
        first_seq: blocks.first().map(|(s, _)| *s),
        last_seq: blocks.last().map(|(s, _)| *s),
        truncated,
    }
}

fn thread_line(entry: &ThreadEntry, roles: &[String]) -> Option<String> {
    match entry {
        ThreadEntry::Event { injected: Some(_), .. } => None,
        ThreadEntry::Event { event, .. } => {
            block(event).filter(|(role, _)| roles.iter().any(|r| r == role)).map(|(_, text)| text)
        }
        ThreadEntry::FollowupMarker { generation, from, to, at, reason, .. } => {
            let at = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let why = reason.map_or_else(String::new, |r| format!(" ({r:?})").to_lowercase());
            Some(format!("--- generation {generation}: `{to}` continued `{from}` at {at}{why} ---"))
        }
        ThreadEntry::Unreadable { generation, session_id } => {
            Some(format!("--- generation {generation}: `{session_id}` is not readable ---"))
        }
    }
}

/// Render a follow-up line page (oldest first), keeping events of `roles`
/// plus every marker, within `budget` bytes spent from the newest end.
#[must_use]
pub fn render_thread(
    page: &ThreadConversationPage,
    roles: &[String],
    budget: usize,
) -> RenderedThread {
    let mut blocks: Vec<String> = Vec::new();
    let mut events = 0usize;
    let mut spent = 0usize;
    let mut oldest = None;
    let mut truncated = false;
    for entry in page.entries.iter().rev() {
        let Some(text) = thread_line(entry, roles) else { continue };
        if spent + text.len() > budget && !blocks.is_empty() {
            truncated = true;
            break;
        }
        spent += text.len();
        events += usize::from(matches!(entry, ThreadEntry::Event { .. }));
        oldest = Some(entry.cursor());
        blocks.push(text);
    }
    blocks.reverse();
    let next_cursor =
        if truncated { oldest } else { page.next_cursor.as_deref().and_then(ThreadCursor::parse) };
    let mut text = format!(
        "# follow-up line of `{}`\n\nroot: `{}` · {} generation(s)\n\n",
        page.head,
        page.thread_root_id,
        page.generations.len()
    );
    text.push_str(&blocks.join("\n\n"));
    text.push('\n');
    if let Some(cursor) = next_cursor {
        let _ =
            writeln!(text, "\n[older entries: call again with thread=true, cursor=\"{cursor}\"]");
    }
    RenderedThread { text, events, next_cursor, truncated }
}

fn head(h: &Header) -> String {
    let name = one_line(h.name.as_deref().unwrap_or_default());
    let title = if name.is_empty() { h.session_id.clone() } else { name };
    let mut bits = vec![format!("session: `{}`", h.session_id), format!("state: {}", h.state)];
    if let Some(adapter) = h.adapter.as_deref() {
        bits.push(format!("adapter: {}", one_line(adapter)));
    }
    if let Some(machine) = h.machine.as_deref() {
        bits.push(format!("machine: {}", one_line(machine)));
    }
    format!("# {title}\n\n{}\n\n", bits.join(" · "))
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn header() -> Header {
        Header {
            session_id: "sess-1".into(),
            name: Some("lane a".into()),
            adapter: Some("codex".into()),
            machine: Some("box-b".into()),
            state: "archived",
        }
    }

    fn user(text: &str) -> Value {
        json!({ "type": "text", "content": format!("▷ User: {text}"), "meta": false })
    }

    fn assistant(text: &str) -> Value {
        json!({ "type": "text", "content": text, "role": "Assistant" })
    }

    #[test]
    fn a_transcript_renders_with_a_header_and_role_labelled_blocks() {
        let events = vec![(1, user("do the thing")), (2, assistant("done")), (3, user("thanks"))];
        let out = render(&header(), &events, &[], 64 * 1024);
        assert_eq!(out.events, 3);
        assert_eq!(out.first_seq, Some(1));
        assert_eq!(out.last_seq, Some(3));
        assert!(!out.truncated);
        assert!(out.text.starts_with("# lane a\n"), "{}", out.text);
        assert!(out.text.contains("session: `sess-1`"), "{}", out.text);
        assert!(out.text.contains("state: archived"), "{}", out.text);
        assert!(out.text.contains("adapter: codex"), "{}", out.text);
        assert!(out.text.contains("**user**\n\ndo the thing"), "{}", out.text);
        assert!(out.text.contains("**assistant**\n\ndone"), "{}", out.text);
        assert!(!out.text.contains("▷ User:"), "the storage prefix must not leak: {}", out.text);
    }

    #[test]
    fn a_nameless_session_is_titled_by_its_id() {
        let h = Header { name: None, ..header() };
        assert!(render(&h, &[], &[], 1024).text.starts_with("# sess-1\n"));
        let blank = Header { name: Some("   ".into()), ..header() };
        assert!(render(&blank, &[], &[], 1024).text.starts_with("# sess-1\n"));
    }

    #[test]
    fn a_role_filter_keeps_only_the_named_roles() {
        let events = vec![
            (1, user("ask")),
            (2, assistant("answer")),
            (3, json!({ "type": "tool_call", "tool": "Bash", "input": "git status" })),
        ];
        let only_user = render(&header(), &events, &["user".to_owned()], 64 * 1024);
        assert_eq!(only_user.events, 1);
        assert!(only_user.text.contains("ask"));
        assert!(!only_user.text.contains("answer"));

        let conversation =
            render(&header(), &events, &["user".to_owned(), "assistant".to_owned()], 64 * 1024);
        assert_eq!(conversation.events, 2);
        assert!(!conversation.text.contains("git status"));

        let tools = render(&header(), &events, &["tool".to_owned()], 64 * 1024);
        assert_eq!(tools.events, 1);
        assert!(tools.text.contains("**tool: Bash**\n\ngit status"), "{}", tools.text);
    }

    /// The budget is spent newest-first, so a truncated page is the tail of the
    /// conversation and `truncated` says so.
    #[test]
    fn the_budget_keeps_the_newest_events_and_reports_truncation() {
        let events: Vec<(i64, Value)> =
            (1..=20).map(|i| (i, assistant(&format!("line {i} {}", "x".repeat(50))))).collect();
        let out = render(&header(), &events, &[], 300);
        assert!(out.truncated);
        assert!(out.events < 20 && out.events > 0, "{}", out.events);
        assert_eq!(out.last_seq, Some(20), "the newest event must survive");
        assert!(out.text.contains("line 20"), "{}", out.text);
        assert!(!out.text.contains("line 1 "), "{}", out.text);
    }

    /// A single event larger than the whole budget is still returned: an empty
    /// page with `truncated` would be a silent, unpageable dead end.
    #[test]
    fn one_oversized_event_is_returned_rather_than_an_empty_page() {
        let events = vec![(1, assistant(&"y".repeat(5_000)))];
        let out = render(&header(), &events, &[], 100);
        assert_eq!(out.events, 1);
        assert!(!out.truncated);
    }

    #[test]
    fn events_that_render_to_nothing_are_dropped() {
        let events = vec![
            (1, json!({ "type": "text", "content": "▷ User:   " })),
            (2, json!({ "type": "turn_annotation" })),
            (3, json!({ "type": "text", "kind": "turn_annotation", "content": "x" })),
            (4, assistant("real")),
        ];
        let out = render(&header(), &events, &[], 64 * 1024);
        assert_eq!(out.events, 1);
        assert_eq!(out.first_seq, Some(4));
    }

    /// A peer message keeps its own role, so a session reading its parent's
    /// history can tell which turns came from another agent.
    #[test]
    fn a_peer_turn_renders_under_the_peer_role() {
        let raw =
            "▷ User: <cross-session-message from=\"x\">check the tests</cross-session-message>";
        let out = render(&header(), &[(1, json!({ "type": "text", "content": raw }))], &[], 4096);
        assert_eq!(out.events, 1);
        assert!(out.text.contains("**peer**"), "{}", out.text);

        let raw = "▷ User: <cctui-peer-message from=\"x\">\ncheck the tests\n</cctui-peer-message>";
        let out = render(&header(), &[(1, json!({ "type": "text", "content": raw }))], &[], 4096);
        assert!(out.text.contains("**peer**"), "{}", out.text);
    }

    #[test]
    fn a_turn_of_only_injected_context_renders_under_the_context_role() {
        let raw = "▷ User: <cctui-session-context>\ncwd: /w\n</cctui-session-context>";
        let rows = [(1, json!({ "type": "text", "content": raw }))];
        let out = render(&header(), &rows, &[], 4096);
        assert!(out.text.contains("**context**"), "{}", out.text);
        let out = render(&header(), &rows, &["user".to_owned()], 4096);
        assert_eq!(out.events, 0, "a user-only read skips the injected context");
    }

    #[test]
    fn a_tool_input_is_summarised_not_dumped() {
        let big =
            json!({ "type": "tool_call", "tool": "Write", "input": { "body": "z".repeat(5_000) } });
        let out = render(&header(), &[(1, big)], &[], 64 * 1024);
        assert!(out.text.contains('…'), "{}", out.text);
        assert!(out.text.len() < 1_200, "{}", out.text.len());
    }

    #[test]
    fn snippets_cut_on_char_boundaries() {
        assert_eq!(snippet("héllo", 10), "héllo");
        assert_eq!(snippet("héllo", 3), "hél…");
        assert_eq!(snippet("", 3), "");
    }

    #[test]
    fn an_empty_transcript_still_renders_its_header() {
        let out = render(&header(), &[], &[], 1024);
        assert_eq!(out.events, 0);
        assert!(out.first_seq.is_none() && out.last_seq.is_none());
        assert!(!out.truncated);
        assert!(out.text.contains("# lane a"));
    }
}
