//! What a session wants from you: pending permission cards, the needs-you
//! indicator, the activity/end state the banner renders, and the watch that
//! announces a session that has started waiting.

use std::collections::BTreeSet;

use cctui_proto::adapter::WORKSPACE_TRUST_TOOL;
use cctui_proto::api::SessionListItem;
use cctui_proto::api::outcome::OutcomeStatus;
use cctui_proto::classifier::Bucket;
use cctui_proto::models::{Attention, SessionEndReason, SessionStatus};
use cctui_proto::session_end::{EndTone, end_badge_detail};

use super::action::Effect;
use super::controls::{self, Confirm};
use super::conversation;
use super::state::{App, PendingPermission};
use super::toast::Level;
use crate::termnotify::{self, Mode};

/// Nothing for this long and the banner calls the session silent.
pub const SILENT_AFTER_SECS: i64 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny,
    /// Allow this one and put the session into auto-approve.
    AllowAlways,
}

impl Decision {
    const fn behavior(self) -> &'static str {
        match self {
            Self::Allow | Self::AllowAlways => "allow",
            Self::Deny => "deny",
        }
    }
}

pub enum AttentionAction {
    PermissionRequested(PendingPermission),
    PermissionResolved {
        session_id: String,
        request_id: String,
    },
    /// The server's own pending list, fetched on start and after a reconnect.
    PendingPermissionsLoaded(Vec<PendingPermission>),
    /// That fetch failed, so no list comes for it.
    PendingPermissionsFailed,
    /// Answer the card the focused session is showing.
    Respond(Decision),
    JumpToAttention,
    SessionEnded {
        session_id: String,
        reason: SessionEndReason,
        detail: Option<String>,
    },
}

/// Every pending permission request, in arrival order, whatever session it
/// belongs to. Requests are never modal: a card renders inside its own
/// session's transcript and only that session's keys can answer it.
/// How many resolutions are remembered as newer than the last fetch. One per
/// card answered while a reconnect fetch is in flight, which is a handful.
const RESOLVED_MEMORY: usize = 32;

/// Fetches are issued on startup and on reconnect, so a handful can be out at
/// once; past that the oldest bar is kept rather than tracking more.
const MAX_OUTSTANDING_FETCHES: usize = 16;

#[derive(Debug, Default)]
pub struct PermissionInbox {
    items: Vec<PendingPermission>,
    /// Arrival stamp per item, same order as `items`.
    arrived: Vec<u64>,
    seq: u64,
    /// The stamp each in-flight fetch was issued at, oldest first. One stamp is
    /// not enough: a second fetch issued while the first is still out would
    /// raise the bar for the first one's reply and drop the cards that arrived
    /// between them.
    outstanding: std::collections::VecDeque<u64>,
    /// Cards settled, each with its stamp; `None` is every card of the session.
    resolved_since: Vec<(String, Option<String>, u64)>,
}

impl PermissionInbox {
    pub fn push(&mut self, req: PendingPermission) {
        if self.contains(&req.session_id, &req.request_id) {
            return;
        }
        self.seq += 1;
        self.items.push(req);
        self.arrived.push(self.seq);
    }

    /// Called when a pending-permissions fetch is issued, so its reply can tell
    /// what the server had yet to see.
    pub fn fetch_started(&mut self) {
        if self.outstanding.len() >= MAX_OUTSTANDING_FETCHES {
            return;
        }
        self.outstanding.push_back(self.seq);
    }

    /// One of the fetches still out will not be answered, and nobody knows which.
    /// The oldest issue time stays: too low a bar keeps a card too long, too high
    /// a one drops a live card.
    pub fn fetch_failed(&mut self) {
        self.outstanding.pop_back();
    }

    /// The server's list is authoritative for everything it could observe: it
    /// has what we missed while disconnected and drops what was resolved
    /// elsewhere. It cannot speak for what happened after the fetch was issued,
    /// so a card that arrived since survives, and one answered since stays gone
    /// rather than being resurrected by an older list.
    pub fn merge_fetched(&mut self, items: Vec<PendingPermission>) {
        // A reply speaks for the state at the oldest issue time still out: with
        // replies that cross, the lower bar only keeps a card a later fetch will
        // clear, where the higher one would drop a live card for good.
        let cutoff = self.outstanding.pop_front().unwrap_or(self.seq);
        let mut merged: Vec<PendingPermission> = Vec::with_capacity(items.len() + self.items.len());
        let mut stamps: Vec<u64> = Vec::with_capacity(merged.capacity());
        for req in items {
            if self.resolved_after(&req.session_id, &req.request_id, cutoff) {
                continue;
            }
            let stamp =
                self.position(&req.session_id, &req.request_id).map_or(0, |at| self.arrived[at]);
            merged.push(req);
            stamps.push(stamp);
        }
        for (at, req) in self.items.iter().enumerate() {
            if self.arrived[at] <= cutoff {
                continue;
            }
            if merged
                .iter()
                .any(|m| m.session_id == req.session_id && m.request_id == req.request_id)
            {
                continue;
            }
            merged.push(req.clone());
            stamps.push(self.arrived[at]);
        }
        self.items = merged;
        self.arrived = stamps;
        // A resolution newer than the oldest fetch still out is still needed to
        // stop that one's older list resurrecting the card.
        let keep_from = self.outstanding.front().copied().unwrap_or(cutoff);
        self.resolved_since.retain(|(_, _, at)| *at > keep_from);
    }

    pub fn resolve(&mut self, session_id: &str, request_id: &str) {
        if let Some(at) = self.position(session_id, request_id) {
            self.items.remove(at);
            self.arrived.remove(at);
        }
        self.settled(session_id, Some(request_id));
    }

    fn settled(&mut self, session_id: &str, request_id: Option<&str>) {
        self.seq += 1;
        self.resolved_since.push((session_id.to_owned(), request_id.map(str::to_owned), self.seq));
        if self.resolved_since.len() > RESOLVED_MEMORY {
            self.resolved_since.remove(0);
        }
    }

    fn resolved_after(&self, session_id: &str, request_id: &str, cutoff: u64) -> bool {
        self.resolved_since.iter().any(|(s, r, at)| {
            s == session_id && r.as_deref().is_none_or(|r| r == request_id) && *at > cutoff
        })
    }

    fn position(&self, session_id: &str, request_id: &str) -> Option<usize> {
        self.items.iter().position(|p| p.session_id == session_id && p.request_id == request_id)
    }

    /// Takes a session's cards away, also from a list that is still on its way.
    pub fn drop_session(&mut self, session_id: &str) {
        self.settled(session_id, None);
        let mut at = 0;
        self.items.retain(|p| {
            let keep = p.session_id != session_id;
            if keep {
                at += 1;
            } else {
                self.arrived.remove(at);
            }
            keep
        });
    }

    fn contains(&self, session_id: &str, request_id: &str) -> bool {
        self.items.iter().any(|p| p.session_id == session_id && p.request_id == request_id)
    }

    pub fn for_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> impl Iterator<Item = &'a PendingPermission> {
        self.items.iter().filter(move |p| p.session_id == session_id)
    }

    /// The card a keystroke answers: the session's oldest request.
    pub fn head(&self, session_id: &str) -> Option<&PendingPermission> {
        self.items.iter().find(|p| p.session_id == session_id)
    }

    /// The hook a session row reads to mark itself as waiting on you.
    pub fn has(&self, session_id: &str) -> bool {
        self.items.iter().any(|p| p.session_id == session_id)
    }
}

pub fn reduce_attention(app: &mut App, action: AttentionAction) -> Vec<Effect> {
    match action {
        AttentionAction::PermissionRequested(req) => {
            app.permissions.push(req);
            Vec::new()
        }
        AttentionAction::PermissionResolved { session_id, request_id } => {
            app.permissions.resolve(&session_id, &request_id);
            Vec::new()
        }
        AttentionAction::PendingPermissionsLoaded(items) => {
            app.permissions.merge_fetched(items);
            Vec::new()
        }
        AttentionAction::PendingPermissionsFailed => {
            app.permissions.fetch_failed();
            Vec::new()
        }
        AttentionAction::Respond(decision) => respond(app, decision),
        AttentionAction::JumpToAttention => jump_to_attention(app),
        AttentionAction::SessionEnded { session_id, reason, detail } => {
            end_session(app, &session_id, reason, detail)
        }
    }
}

/// A keystroke only ever answers the session on screen, so a request that
/// arrives for another session cannot hijack the answer.
///
/// Cancelling a folder-trust card stops the session, so it asks first; trusting
/// a folder never turns on auto-approve.
fn respond(app: &mut App, decision: Decision) -> Vec<Effect> {
    let Some(session_id) = app.selected_session_id() else { return Vec::new() };
    let Some((request_id, trust)) = app
        .permissions
        .head(&session_id)
        .map(|p| (p.request_id.clone(), p.tool_name == WORKSPACE_TRUST_TOOL))
    else {
        return Vec::new();
    };
    if trust
        && decision == Decision::Deny
        && !controls::second_press(app, Confirm::DeclineTrust, &session_id)
    {
        return Vec::new();
    }
    let decision =
        if trust && decision == Decision::AllowAlways { Decision::Allow } else { decision };
    app.permissions.resolve(&session_id, &request_id);

    let mut effects = vec![Effect::RespondPermission {
        session_id: session_id.clone(),
        request_id,
        behavior: decision.behavior(),
    }];
    if decision == Decision::AllowAlways {
        effects.push(Effect::SetAutoApprove { session_id, enabled: true });
    }
    effects
}

/// Every needs-input state, not just a pending approval: a permission card, an
/// unanswered question, a plan waiting for approval, or a session the server
/// says is blocked. Cycles in list order and has no reverse key — `n`/`N` are
/// search hits everywhere.
fn jump_to_attention(app: &mut App) -> Vec<Effect> {
    let waiting = waiting_ids(app);
    if waiting.is_empty() {
        app.toast(Level::Info, "nothing is waiting for you");
        return Vec::new();
    }
    let current = app.selected_session_id();
    let start = current
        .as_deref()
        .and_then(|id| waiting.iter().position(|w| w == id))
        .map_or(0, |index| (index + 1) % waiting.len());
    let target = waiting[start].clone();
    let Some(index) = app.flattened_sessions().iter().position(|s| s.id == target) else {
        return Vec::new();
    };
    app.selected_index = index;
    let mut effects = conversation::leave(app);
    effects.extend(conversation::open(app, target));
    effects
}

/// Whether this session is waiting on the operator. A declared need for input
/// counts until the next turn starts.
#[must_use]
pub fn needs_input(app: &App, session: &SessionListItem) -> bool {
    session.end_reason.is_none()
        && (app.permissions.has(&session.id)
            || app.prompt_marker(&session.id).is_some()
            || session.attention == Some(Attention::NeedsInput)
            || session.bucket == Bucket::Blocked
            || (session.bucket == Bucket::Done
                && session
                    .latest_outcome
                    .as_ref()
                    .is_some_and(|o| o.status == OutcomeStatus::NeedsInput)))
}

/// The waiting sessions in list order, which is the order `Ctrl+g` cycles.
#[must_use]
pub fn waiting_ids(app: &App) -> Vec<String> {
    app.flattened_sessions().iter().filter(|s| needs_input(app, s)).map(|s| s.id.clone()).collect()
}

/// How many sessions are waiting. The header's `! N need input` reads this.
#[must_use]
pub fn waiting_count(app: &App) -> usize {
    app.sessions.iter().filter(|s| needs_input(app, s)).count()
}

/// The reconcile: which sessions were already waiting, so only a session that
/// has *just* started waiting is announced.
#[derive(Debug, Default)]
pub struct Watch {
    waiting: BTreeSet<String>,
    /// Escape sequences the render loop has yet to write.
    pending: String,
    /// The title last written, so an unchanged one is not rewritten.
    title: Option<String>,
    started: bool,
}

impl Watch {
    /// Taken by the render loop straight after a draw, which is the only point
    /// it is safe to write escapes.
    pub fn take_pending(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }
}

/// Diffs the waiting set and queues what the terminal should be told. Pure: the
/// writing happens in the render loop, not here.
pub fn reconcile(app: &mut App) {
    let mode = app.config.prefs.notify;
    let waiting: BTreeSet<String> =
        app.sessions.iter().filter(|s| needs_input(app, s)).map(|s| s.id.clone()).collect();
    if waiting == app.watch.waiting && app.watch.started {
        return;
    }

    // The first reconcile adopts whatever is already waiting: starting the TUI
    // on a blocked session is not news, and announcing the lot would be noise.
    let fresh: Vec<String> = if app.watch.started {
        waiting.difference(&app.watch.waiting).cloned().collect()
    } else {
        Vec::new()
    };
    app.watch.waiting = waiting;
    app.watch.started = true;

    if mode == Mode::Off {
        return;
    }
    if let Some(id) = fresh.first() {
        let body = announcement(app, id);
        app.watch.pending.push_str(&termnotify::alert_sequences(mode, &body));
    }
    let title = termnotify::title_for(app.watch.waiting.len());
    if app.watch.title.as_deref() != Some(title.as_str()) {
        app.watch.pending.push_str(&termnotify::osc2(&title));
        app.watch.title = Some(title);
    }
}

/// What the notification says: the project the session is in, which is what the
/// row shows, else its short id.
fn announcement(app: &App, session_id: &str) -> String {
    let label = app
        .sessions
        .iter()
        .find(|s| s.id == session_id)
        .and_then(|s| {
            s.metadata.get("project_name").and_then(serde_json::Value::as_str).map(str::to_owned)
        })
        .unwrap_or_else(|| session_id.chars().take(8).collect());
    format!("{label} needs input")
}

fn end_session(
    app: &mut App,
    session_id: &str,
    reason: SessionEndReason,
    detail: Option<String>,
) -> Vec<Effect> {
    app.permissions.drop_session(session_id);
    super::send::session_ended(app, session_id);
    let badge = EndBadge::new(reason, detail.as_deref());
    let ended_at = chrono::DateTime::from_timestamp_millis(app.clock_ms);
    if let Some(session) = app.sessions.iter_mut().find(|s| s.id == session_id) {
        session.status = SessionStatus::Inactive;
        session.end_reason = Some(reason);
        session.end_detail = detail;
        session.ended_at = ended_at;
        super::session_live::mark_row_ended(session);
    }
    app.update_aggregates();

    if badge.muted {
        return Vec::new();
    }
    let suffix = badge.detail.map_or_else(String::new, |d| format!(" — {d}"));
    let short = session_id.get(..8).unwrap_or(session_id);
    app.toast(Level::Info, format!("{short} ended: {}{suffix}", badge.label));
    Vec::new()
}

/// How an ended session is announced. Tone and muting come from the shared
/// `cctui_proto` table; only the wording is the client's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndBadge {
    pub label: &'static str,
    pub tone: EndTone,
    pub muted: bool,
    /// The first line of a failed start's detail — the whole story for those.
    pub detail: Option<String>,
}

impl EndBadge {
    pub fn new(reason: SessionEndReason, detail: Option<&str>) -> Self {
        Self {
            label: end_reason_label(reason),
            tone: reason.tone(),
            muted: reason.muted(),
            detail: end_badge_detail(reason, detail),
        }
    }

    /// `None` while the session is alive.
    pub fn of(session: &SessionListItem) -> Option<Self> {
        let reason = session.end_reason?;
        Some(Self::new(reason, session.end_detail.as_deref()))
    }
}

pub const fn end_reason_label(reason: SessionEndReason) -> &'static str {
    match reason {
        SessionEndReason::Completed => "completed",
        SessionEndReason::Killed => "killed",
        SessionEndReason::Crashed => "crashed",
        SessionEndReason::OomKilled => "out of memory",
        SessionEndReason::DaemonLost => "daemon lost",
        SessionEndReason::MachineOffline => "machine offline",
        SessionEndReason::ReapedInactive => "reaped",
        SessionEndReason::ResumeFailed => "resume failed",
        SessionEndReason::SpawnFailed => "failed",
        SessionEndReason::Other => "ended",
    }
}

/// What the banner above the composer says about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activity {
    Ended(EndBadge),
    /// The agent is blocked on you: a card is up, or the classifier says so.
    NeedsInput,
    Working {
        detail: Option<String>,
        /// Age of the last thing that happened; `None` when unreported.
        age_secs: Option<i64>,
    },
    Silent {
        secs: i64,
    },
    Idle,
}

/// Pure: the clock comes from [`App::clock_ms`], never from the system.
pub fn activity(app: &App, session: &SessionListItem) -> Activity {
    if let Some(badge) = EndBadge::of(session) {
        return Activity::Ended(badge);
    }
    if app.permissions.has(&session.id) || session.bucket == Bucket::Blocked {
        return Activity::NeedsInput;
    }
    if session.status != SessionStatus::Active {
        return Activity::Idle;
    }
    let age = last_activity_age(app, session);
    match age {
        Some(secs) if secs >= SILENT_AFTER_SECS => Activity::Silent { secs },
        _ if session.bucket == Bucket::Working => {
            Activity::Working { detail: working_detail(session), age_secs: age }
        }
        _ => Activity::Idle,
    }
}

fn working_detail(session: &SessionListItem) -> Option<String> {
    session
        .activity_detail
        .clone()
        .or_else(|| session.last_tool_name.clone())
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty())
}

fn last_activity_age(app: &App, session: &SessionListItem) -> Option<i64> {
    let at = session.last_activity_at.or(session.last_tool_at)?;
    Some((app.clock_ms - at.timestamp_millis()).max(0) / 1_000)
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use cctui_proto::classifier::Bucket;

    use super::{AttentionAction, Decision, WORKSPACE_TRUST_TOOL, controls};
    use crate::app::action::Effect;
    use crate::app::{Action, App, reduce};
    use crate::testsupport::{permission_request, session};

    fn app() -> App {
        let mut app = App::new();
        app.sessions = vec![
            session("s-a", "alpha", "active", "working"),
            session("s-b", "beta", "active", "working"),
        ];
        app.update_aggregates();
        app
    }

    fn request(session_id: &str, request_id: &str) -> crate::app::PendingPermission {
        let mut req = permission_request();
        req.session_id = session_id.to_owned();
        req.request_id = request_id.to_owned();
        req
    }

    fn attention(app: &mut App, action: AttentionAction) -> Vec<Effect> {
        reduce(app, Action::Attention(action))
    }

    #[test]
    fn a_request_for_another_session_never_becomes_modal() {
        let mut app = app();
        reduce(&mut app, Action::OpenSelectedConversation);
        attention(&mut app, AttentionAction::PermissionRequested(request("s-b", "r1")));
        assert_eq!(app.view(), crate::app::View::Conversation);
        assert!(!app.permissions.has("s-a"));

        // The key belongs to the session on screen, which has nothing pending.
        assert!(attention(&mut app, AttentionAction::Respond(Decision::Allow)).is_empty());
        assert!(app.permissions.has("s-b"), "the other session keeps its request");
    }

    #[test]
    fn answering_the_focused_card_responds_once() {
        let mut app = app();
        attention(&mut app, AttentionAction::PermissionRequested(request("s-a", "r1")));
        let effects = attention(&mut app, AttentionAction::Respond(Decision::Deny));
        match effects.as_slice() {
            [Effect::RespondPermission { session_id, request_id, behavior }] => {
                assert_eq!(session_id, "s-a");
                assert_eq!(request_id, "r1");
                assert_eq!(*behavior, "deny");
            }
            _ => panic!("expected one permission response"),
        }
        assert!(!app.permissions.has("s-a"), "the card is gone");
        assert!(attention(&mut app, AttentionAction::Respond(Decision::Deny)).is_empty());
    }

    #[test]
    fn trust_cancel_asks_for_confirmation() {
        let mut app = app();
        let mut card = request("s-a", "r1");
        card.tool_name = WORKSPACE_TRUST_TOOL.to_owned();
        card.input_preview = r#"{"cwd":"/home/user/project"}"#.to_owned();
        attention(&mut app, AttentionAction::PermissionRequested(card));
        let banner = |app: &App| {
            let session = app.selected_session().unwrap().clone();
            crate::views::banner::line(app, &session).to_string()
        };

        assert!(attention(&mut app, AttentionAction::Respond(Decision::Deny)).is_empty());
        assert!(app.permissions.has("s-a"), "one press only asks");
        assert!(banner(&app).contains("press again to cancel"), "{}", banner(&app));

        app.clock_ms += controls::CONFIRM_MS + 1;
        assert!(
            attention(&mut app, AttentionAction::Respond(Decision::Deny)).is_empty(),
            "a late second press asks again"
        );
        match attention(&mut app, AttentionAction::Respond(Decision::Deny)).as_slice() {
            [Effect::RespondPermission { request_id, behavior, .. }] => {
                assert_eq!(request_id, "r1");
                assert_eq!(*behavior, "deny");
            }
            other => panic!("expected one deny, got {}", other.len()),
        }
        assert!(!app.permissions.has("s-a"));
        assert!(!banner(&app).contains("press again to cancel"), "{}", banner(&app));
    }

    #[test]
    fn trusting_a_folder_never_turns_on_auto_approve() {
        let mut app = app();
        let mut card = request("s-a", "r1");
        card.tool_name = WORKSPACE_TRUST_TOOL.to_owned();
        attention(&mut app, AttentionAction::PermissionRequested(card));
        match attention(&mut app, AttentionAction::Respond(Decision::AllowAlways)).as_slice() {
            [Effect::RespondPermission { behavior, .. }] => assert_eq!(*behavior, "allow"),
            other => panic!("expected only an allow, got {}", other.len()),
        }
    }

    #[test]
    fn allow_always_also_turns_on_auto_approve() {
        let mut app = app();
        attention(&mut app, AttentionAction::PermissionRequested(request("s-a", "r1")));
        let effects = attention(&mut app, AttentionAction::Respond(Decision::AllowAlways));
        match effects.as_slice() {
            [
                Effect::RespondPermission { behavior, .. },
                Effect::SetAutoApprove { session_id, enabled: true },
            ] => {
                assert_eq!(*behavior, "allow");
                assert_eq!(session_id, "s-a");
            }
            _ => panic!("expected an allow plus an auto-approve"),
        }
    }

    #[test]
    fn jumping_opens_the_waiting_sessions_conversation() {
        let mut app = app();
        attention(&mut app, AttentionAction::PermissionRequested(request("s-b", "r1")));
        let effects = attention(&mut app, AttentionAction::JumpToAttention);
        assert_eq!(app.selected_session_id().as_deref(), Some("s-b"));
        assert_eq!(app.view(), crate::app::View::Conversation);
        assert!(effects.iter().any(|e| matches!(e, Effect::Subscribe { .. })));
    }

    #[test]
    fn jumping_with_nothing_pending_only_says_so() {
        let mut app = app();
        assert!(attention(&mut app, AttentionAction::JumpToAttention).is_empty());
        assert!(app.toasts.latest().is_some());
        assert_eq!(app.view(), crate::app::View::SessionList);
    }

    // -- the needs-input watch --

    fn blocked(app: &mut App, id: &str) {
        app.sessions.iter_mut().find(|s| s.id == id).expect("a session").bucket = Bucket::Blocked;
    }

    /// Decision 10: one key, every needs-input state, cycling in list order.
    #[test]
    fn ctrl_g_cycles_every_waiting_state_not_just_approvals() {
        let mut app = app();
        blocked(&mut app, "s-b");
        attention(&mut app, AttentionAction::PermissionRequested(request("s-a", "r1")));

        // List order, so the blocked group comes before the working one — a
        // permission on a working session is still waiting.
        let order = super::waiting_ids(&app);
        assert_eq!(order, vec!["s-b", "s-a"], "both states, in list order");

        // The cursor already sits on the first of them, so the key moves on
        // rather than re-selecting what is on screen.
        assert_eq!(app.selected_session_id().as_deref(), Some(order[0].as_str()));
        attention(&mut app, AttentionAction::JumpToAttention);
        assert_eq!(app.selected_session_id().as_deref(), Some(order[1].as_str()));
        attention(&mut app, AttentionAction::JumpToAttention);
        assert_eq!(app.selected_session_id().as_deref(), Some(order[0].as_str()), "it wraps");
    }

    #[test]
    fn a_declared_need_for_input_waits_until_the_session_works_again() {
        let mut app = app();
        app.sessions[0].bucket = Bucket::Done;
        let declared = |status: &str| {
            serde_json::from_value(serde_json::json!({
                "id": uuid::Uuid::nil(), "session_id": "s-a", "status": status,
                "headline": "Ship it?", "source": "tool", "created_at": "2026-11-16T10:00:00Z",
            }))
            .expect("an outcome")
        };
        app.sessions[0].latest_outcome = Some(declared("needs_input"));
        assert_eq!(super::waiting_ids(&app), ["s-a"]);
        app.sessions[0].bucket = Bucket::Working;
        assert_eq!(super::waiting_count(&app), 0);
        app.sessions[0].bucket = Bucket::Done;
        app.sessions[0].latest_outcome = Some(declared("result"));
        assert_eq!(super::waiting_count(&app), 0);
    }

    #[test]
    fn the_jump_says_so_when_nothing_is_waiting() {
        let mut app = app();
        assert!(attention(&mut app, AttentionAction::JumpToAttention).is_empty());
        assert!(app.toasts.latest().expect("a toast").text.contains("nothing is waiting"));
    }
}
