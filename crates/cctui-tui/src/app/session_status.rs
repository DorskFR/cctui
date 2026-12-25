//! Derived row status signals, mirroring the webui `sessions.logic.ts`.
//!
//! `now_ms` is a parameter everywhere: these re-evaluate on a clock tick, with
//! no refetch, so nothing here may read the clock itself.

use cctui_proto::api::SessionListItem;
use cctui_proto::classifier::Bucket;
use cctui_proto::models::{Liveness, SessionEndReason, SessionStatus};

use super::session_list::{Group, group_of};

/// A Working session whose newest activity is older than this is not working.
pub const STALE_WORKING_AFTER_MS: i64 = 30 * 60 * 1000;

/// A Working session with no tool call for longer than this reads as wedged.
pub const TOOL_ASLEEP_AFTER_MS: i64 = 2 * 60 * 1000;

fn in_working_group(s: &SessionListItem) -> bool {
    group_of(s) == Group::Bucket(Bucket::Working)
}

fn age_ms(at: chrono::DateTime<chrono::Utc>, now_ms: i64) -> i64 {
    (now_ms - at.timestamp_millis()).max(0)
}

/// A Working-bucket session whose last heartbeat aged past the threshold.
#[must_use]
pub fn is_stale_working(s: &SessionListItem, now_ms: i64) -> bool {
    in_working_group(s)
        && s.last_heartbeat.is_some_and(|h| age_ms(h, now_ms) > STALE_WORKING_AFTER_MS)
}

/// What the leading dot says, in the webui's precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLiveness {
    Hibernated,
    Stale,
    Active,
    Dead,
}

impl RowLiveness {
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Hibernated => "☾",
            Self::Stale => "◐",
            Self::Active => "●",
            Self::Dead => "○",
        }
    }
}

/// Hibernation wins, then staleness, then the server's own tier.
#[must_use]
pub fn row_liveness(s: &SessionListItem, stale: bool) -> RowLiveness {
    if s.hibernated {
        return RowLiveness::Hibernated;
    }
    if stale || s.liveness == Liveness::Stale {
        return RowLiveness::Stale;
    }
    if s.liveness == Liveness::Active { RowLiveness::Active } else { RowLiveness::Dead }
}

/// Live tool cadence and task-list progress for one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivity {
    /// Whether there is anything to show at all.
    pub show: bool,
    pub count: u32,
    /// Since the newest tool call, own or rolled up from a subagent.
    pub age_ms: Option<i64>,
    pub detail: Option<String>,
    /// Working, but no tool call for longer than [`TOOL_ASLEEP_AFTER_MS`].
    pub asleep: bool,
    pub todo_done: usize,
    pub todo_total: usize,
    /// The one `in_progress` entry's active form, on Working rows only.
    pub todo_active: Option<String>,
}

#[must_use]
pub fn tool_activity(s: &SessionListItem, now_ms: i64) -> ToolActivity {
    let working = in_working_group(s) && s.status != SessionStatus::Archived;
    let age_ms = s.last_tool_at.map(|t| age_ms(t, now_ms));
    let detail = s.activity_detail.clone().filter(|d| !d.trim().is_empty());
    let asleep = working && age_ms.is_some_and(|a| a > TOOL_ASLEEP_AFTER_MS);
    let todo_total = s.todos.len();
    let todo_done = s.todos.iter().filter(|t| t.status == "completed").count();
    let todo_active = if working {
        s.todos
            .iter()
            .find(|t| t.status == "in_progress")
            .and_then(|t| nonempty(t.active_form.as_deref()).or_else(|| nonempty(Some(&t.content))))
    } else {
        None
    };
    let show = (working && (age_ms.is_some() || detail.is_some())) || todo_total > 0;
    ToolActivity {
        show,
        count: s.tool_use_count,
        age_ms,
        detail,
        asleep,
        todo_done,
        todo_total,
        todo_active,
    }
}

fn nonempty(text: Option<&str>) -> Option<String> {
    text.map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned)
}

/// Compact `12s` / `3m` / `1h` age label.
#[must_use]
pub fn format_ago(ms: i64) -> String {
    let secs = (ms.max(0) + 500) / 1_000;
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 { format!("{mins}m") } else { format!("{}h", mins / 60) }
}

/// `✕<label>` for an ended session, or `None`: a plain completion is the row's
/// resting state, not a badge. The wording comes from the shared end-reason
/// table, so the row, the banner and the toast all say the same thing.
#[must_use]
pub fn end_badge(s: &SessionListItem) -> Option<String> {
    let reason = s.end_reason?;
    if reason == SessionEndReason::Completed {
        return None;
    }
    Some(format!("✕{}", crate::app::attention::end_reason_label(reason)))
}

/// Everything the right-hand side of a row can say, in triage order. The one
/// place a row-level indicator goes: a new signal is a field here, never a span
/// appended after the width budget is settled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct RowBadges {
    /// Label chips, cut to [`MAX_LABEL_CHIPS`] with a `+N` tail. Each carries its
    /// own hue, so the row renders one segment per chip rather than one string.
    pub labels: Vec<LabelChip>,
    /// `?` an unanswered question, `P` a plan waiting for approval.
    pub prompt: Option<&'static str>,
    /// A permission card is up and nobody has answered it.
    pub pending: bool,
    /// Open things the agent asked you to do, its subagents' included.
    pub asked: u32,
    pub unread: u32,
    pub auto_approve: bool,
    /// Auto mode refused the session's last call.
    pub auto_blocked: bool,
    /// The next turn pays to re-read the context the harness dropped.
    pub cache_cold: bool,
    /// The account is parked behind a provider soft limit.
    pub soft_limited: bool,
    /// A named account whose traffic the gateway has never seen: the session
    /// is probably billing somewhere else.
    pub account_traffic: bool,
    /// A job cctui did not start, so removing it ends someone else's work.
    pub foreign: bool,
    pub end: Option<String>,
}

impl RowBadges {
    #[must_use]
    pub fn of(
        s: &SessionListItem,
        pending: bool,
        prompt: Option<&'static str>,
        soft_limited: bool,
    ) -> Self {
        Self {
            labels: label_chips(&s.labels),
            prompt,
            pending,
            asked: s.user_actions.map_or(0, |a| a.open.saturating_add(a.child_open)),
            unread: s.unread_count,
            auto_approve: s.auto_approve,
            auto_blocked: s.metadata.get("auto_blocks").is_some(),
            cache_cold: s.cache_cold,
            soft_limited,
            account_traffic: s.account_name.is_some() && !s.account_traffic_observed,
            foreign: s.origin.is_foreign(),
            end: end_badge(s),
        }
    }

    #[must_use]
    #[cfg(test)]
    pub const fn is_empty(&self) -> bool {
        self.labels.is_empty() && self.glyphs_empty()
    }

    /// Whether the glyph cluster — everything but the label chips — says nothing.
    #[must_use]
    pub const fn glyphs_empty(&self) -> bool {
        self.prompt.is_none()
            && !self.pending
            && self.asked == 0
            && self.unread == 0
            && !self.auto_approve
            && !self.auto_blocked
            && !self.cache_cold
            && !self.soft_limited
            && !self.account_traffic
            && !self.foreign
            && self.end.is_none()
    }

    /// Whether the cluster is asking for the user, as opposed to just reporting.
    #[must_use]
    pub const fn wants_you(&self) -> bool {
        self.pending || self.prompt.is_some()
    }

    /// One space-joined string; the row renders it as a single tail.
    #[must_use]
    pub fn text(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(6);
        if self.pending {
            parts.push("!".to_owned());
        }
        if let Some(prompt) = self.prompt {
            parts.push(prompt.to_owned());
        }
        if self.asked > 0 {
            parts.push(format!("☐{}", self.asked));
        }
        if self.unread > 0 {
            parts.push(format!("●{}", self.unread));
        }
        if self.auto_approve {
            parts.push("⚡".to_owned());
        }
        if self.auto_blocked {
            parts.push("⊘auto".to_owned());
        }
        if self.soft_limited {
            parts.push("⏸".to_owned());
        }
        if self.account_traffic {
            parts.push("⚠".to_owned());
        }
        if self.cache_cold {
            parts.push("❄".to_owned());
        }
        if self.foreign {
            parts.push("⌂".to_owned());
        }
        if let Some(end) = &self.end {
            parts.push(end.clone());
        }
        parts.join(" ")
    }
}

/// At most this many label chips before the rest collapse into `+N`: a row with
/// eight labels would otherwise have no room left for what it is doing.
pub const MAX_LABEL_CHIPS: usize = 2;

/// One label as the row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelChip {
    pub text: String,
    /// `None` for the `+N` overflow chip, which belongs to no single label.
    pub hue: Option<u32>,
}

/// `[wave-5] [infra] +2` — the first [`MAX_LABEL_CHIPS`] by name, then a count.
#[must_use]
pub fn label_chips(labels: &[cctui_proto::api::Label]) -> Vec<LabelChip> {
    let mut shown: Vec<&cctui_proto::api::Label> = labels.iter().collect();
    shown.sort_by(|a, b| a.name.cmp(&b.name));
    let overflow = shown.len().saturating_sub(MAX_LABEL_CHIPS);
    let mut out: Vec<LabelChip> = shown
        .into_iter()
        .take(MAX_LABEL_CHIPS)
        .map(|l| LabelChip {
            text: format!("[{}]", l.name),
            hue: Some(cctui_clientcore::labels::label_hue(&l.name, &l.color)),
        })
        .collect();
    if overflow > 0 {
        out.push(LabelChip { text: format!("+{overflow}"), hue: None });
    }
    out
}

/// The dim trailing column: why this row looks the way it does, in one phrase.
#[must_use]
pub fn activity_text(
    s: &SessionListItem,
    act: &ToolActivity,
    stale: bool,
    now_ms: i64,
) -> Option<String> {
    if s.hibernated {
        return Some("hibernated".to_owned());
    }
    if stale {
        let age =
            s.last_heartbeat.map_or_else(|| "?".to_owned(), |h| format_ago(age_ms(h, now_ms)));
        return Some(format!("stale {age}"));
    }
    if act.asleep {
        return Some("asleep".to_owned());
    }
    if act.todo_total > 0 {
        let head = format!("{}/{}", act.todo_done, act.todo_total);
        return Some(
            act.todo_active.as_ref().map_or_else(|| head.clone(), |t| format!("{head} {t}")),
        );
    }
    act.detail.clone()
}

/// `⚙14 8s`: this turn's tool count and the age of the newest call.
#[must_use]
pub fn cadence_text(act: &ToolActivity) -> Option<String> {
    act.age_ms.map(|ms| format!("⚙{} {}", act.count, format_ago(ms)))
}

/// Cut `text` to `max` display columns, marking the cut with `…`.
#[must_use]
pub fn truncate(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// The glyph legend the cheat sheet prints, so `?` explains every row marker.
pub const GLYPH_LEGEND: &[(&str, &str)] = &[
    ("●", "working"),
    ("◐", "stale or asleep"),
    ("○", "idle"),
    ("☾", "hibernated"),
    ("↳", "subagent"),
    ("▸ / ▾", "folded / open group"),
    ("[name]", "a label, tinted by its hue"),
    ("+N", "more labels than fit"),
    ("!", "permission waiting on you"),
    ("?", "question waiting on you"),
    ("P", "plan waiting for approval"),
    ("☐N", "to-dos for you, see the web"),
    ("●N", "unread messages"),
    ("⚡", "auto-approve on"),
    ("⏸", "account soft-limited"),
    ("⚠", "account traffic never seen"),
    ("❄", "cache cold, next turn re-reads"),
    ("⊘auto", "auto mode refused the last call"),
    ("⌂", "a job cctui did not start"),
    ("✕reason", "how it ended"),
    ("⚙N age", "tool calls, age of the last"),
];

#[cfg(test)]
mod every_case;
