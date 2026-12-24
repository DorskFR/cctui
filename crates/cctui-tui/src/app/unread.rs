//! Unread message counts: what arrived in a session while you were not looking.
//!
//! The server's `unread_count` is authoritative and arrives with every list
//! refresh; these counters keep the badge honest between refreshes and zero it
//! the moment a conversation is opened, rather than a poll later.

use std::collections::HashMap;

use cctui_proto::api::SessionListItem;

use super::action::Effect;
use super::state::{App, LineKind, View};

/// How long an open conversation waits before telling the server it has been
/// read again. Short enough to feel immediate, long enough that a streaming
/// turn does not post once per line.
pub const SEEN_DEBOUNCE_MS: i64 = 1_500;

#[derive(Debug, Default)]
pub struct Unread {
    /// When each session was last reported seen, so the debounce has a floor.
    seen_at: HashMap<String, i64>,
    /// A message arrived in the open conversation since the server was told.
    behind: bool,
}

impl Unread {
    fn due(&self, session_id: &str, now_ms: i64) -> bool {
        self.seen_at.get(session_id).is_none_or(|at| now_ms.saturating_sub(*at) >= SEEN_DEBOUNCE_MS)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadAction {
    ToggleOnly,
}

pub fn reduce_unread(app: &mut App, action: UnreadAction) -> Vec<Effect> {
    match action {
        UnreadAction::ToggleOnly => {
            app.ui.unread_only = !app.ui.unread_only;
            if app.ui.unread_only && total(app) == 0 {
                app.toast(super::toast::Level::Info, "nothing unread");
            }
            clamp_selection(app);
            vec![Effect::SaveUiState(app.ui.clone())]
        }
    }
}

/// Hiding rows can leave the cursor past the end of the list.
fn clamp_selection(app: &mut App) {
    let len = app.flattened_sessions().len();
    app.selected_index = app.selected_index.min(len.saturating_sub(1));
}

/// A line arrived over the socket: count it unless the reader is looking at
/// that very session.
pub fn stream(app: &mut App, session_id: &str, kind: LineKind) {
    if !counts_as_unread(kind) {
        return;
    }
    if is_being_read(app, session_id) {
        app.unread.behind = true;
        return;
    }
    if let Some(session) = app.sessions.iter_mut().find(|s| s.id == session_id) {
        session.unread_count = session.unread_count.saturating_add(1).min(UNREAD_CAP);
    }
}

/// The server caps what it reports; the local bump matches so a long run in the
/// background cannot render a wider badge than a refresh would.
pub const UNREAD_CAP: u32 = 99;

/// Only what a person would call a message: the agent speaking, or another
/// session relaying something. Tool traffic, markers and footers are noise to
/// count.
const fn counts_as_unread(kind: LineKind) -> bool {
    matches!(kind, LineKind::Assistant | LineKind::Peer)
}

/// Whether this session's transcript is the one on screen. A conversation
/// behind an overlay still counts as being read: the overlay is transient and
/// the transcript is right there underneath.
fn is_being_read(app: &App, session_id: &str) -> bool {
    app.subscribed.as_deref() == Some(session_id)
        && app.selected_session_id().as_deref() == Some(session_id)
        && app.view() != View::SessionList
}

/// Opening a conversation clears its badge at once; the `POST .../seen` that
/// goes with it is [`Effect::MarkSeen`], which the caller already emits.
pub fn opened(app: &mut App, session_id: &str) {
    clear(app, session_id);
    app.unread.behind = false;
    app.unread.seen_at.insert(session_id.to_owned(), app.clock_ms);
}

/// What the server has yet to hear about a conversation being left: that what
/// arrived while it was on screen was read.
pub fn left(app: &mut App, session_id: &str) -> Option<Effect> {
    let badge = app.sessions.iter().any(|s| s.id == session_id && s.unread_count > 0);
    if !std::mem::take(&mut app.unread.behind) && !badge {
        return None;
    }
    clear(app, session_id);
    Some(Effect::MarkSeen { session_id: session_id.to_owned() })
}

fn clear(app: &mut App, session_id: &str) {
    if let Some(session) = app.sessions.iter_mut().find(|s| s.id == session_id) {
        session.unread_count = 0;
    }
}

/// Called on every tick: an open conversation keeps telling the server it is
/// read, so messages that land while it is on screen do not pile up a badge.
pub fn tick(app: &mut App) -> Vec<Effect> {
    let Some(session_id) = app.subscribed.clone() else { return Vec::new() };
    if !is_being_read(app, &session_id) {
        return Vec::new();
    }
    let unread =
        app.sessions.iter().find(|s| s.id == session_id).is_some_and(|s| s.unread_count > 0);
    if !(unread || app.unread.behind) || !app.unread.due(&session_id, app.clock_ms) {
        return Vec::new();
    }
    opened(app, &session_id);
    vec![Effect::MarkSeen { session_id }]
}

/// Every unread message across the list, for the header.
#[must_use]
pub fn total(app: &App) -> u32 {
    app.sessions.iter().map(|s| s.unread_count).sum()
}

/// Whether a row survives the unread-only filter: itself unread, or holding a
/// child that is. A parent is kept so the child it hides under stays reachable.
#[must_use]
pub fn keeps_row(sessions: &[SessionListItem], s: &SessionListItem) -> bool {
    if s.unread_count > 0 {
        return true;
    }
    sessions.iter().any(|k| {
        k.unread_count > 0
            && k.parent_id.as_deref() == Some(s.id.as_str())
            && super::session_list::nests_under_parent(k)
    })
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::{UnreadAction, keeps_row};
    use crate::app::action::Effect;
    use crate::app::{Action, App, reduce};
    use crate::testsupport::{session, subagent};

    fn app() -> App {
        let mut app = App::new();
        app.sessions = vec![
            session("s-a", "alpha", "active", "working"),
            session("s-b", "beta", "active", "working"),
        ];
        app.update_aggregates();
        app
    }

    #[test]
    fn unread_only_hides_the_rows_with_nothing_new() {
        let mut app = app();
        app.sessions[1].unread_count = 2;
        assert_eq!(app.flattened_sessions().len(), 2);

        let effects = reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
        assert!(app.ui.unread_only);
        assert!(matches!(effects.as_slice(), [Effect::SaveUiState(_)]));
        let shown: Vec<&str> = app.flattened_sessions().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(shown, vec!["s-b"]);

        reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
        assert_eq!(app.flattened_sessions().len(), 2);
    }

    /// Hiding the row the cursor was on must not leave it pointing off the end.
    #[test]
    fn the_cursor_survives_the_filter() {
        let mut app = app();
        app.sessions[0].unread_count = 1;
        reduce(&mut app, Action::SelectLast);
        assert_eq!(app.selected_index, 1);
        reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
        assert_eq!(app.selected_index, 0);
        assert_eq!(app.selected_session_id().as_deref(), Some("s-a"));
    }

    /// Row actions enumerate the list through `list_rows`, the same entry point
    /// the filter lives in, so a batch cannot reach a row the filter hides.
    #[test]
    fn a_batch_selection_cannot_reach_a_hidden_row() {
        use crate::app::row_actions::RowAction;

        let mut app = app();
        app.sessions[1].unread_count = 2;
        reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
        reduce(&mut app, Action::RowAction(RowAction::SelectAllVisible));
        let picked: Vec<&str> = app
            .sessions
            .iter()
            .filter(|s| app.row_actions.selected.contains(&s.id))
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(picked, vec!["s-b"], "only the unread row was selectable");
    }

    /// A parent with nothing new still shows while it holds an unread child.
    #[test]
    fn a_parent_is_kept_for_an_unread_child() {
        let mut app = app();
        app.sessions.push(subagent("s-kid", "s-a", "worker"));
        app.sessions.last_mut().expect("the kid").unread_count = 1;
        assert!(keeps_row(&app.sessions, &app.sessions[0]));
        assert!(!keeps_row(&app.sessions, &app.sessions[1]));

        reduce(&mut app, Action::Unread(UnreadAction::ToggleOnly));
        let shown: Vec<&str> = app.flattened_sessions().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(shown, vec!["s-a", "s-kid"]);
    }
}
