//! Port of the `claude agents` TUI's session classifier.
//!
//! Groups sessions into three buckets: Working / Needs input / Completed.
//!
//! Two callers: the cctui TUI and the web UI. Both consume the same
//! [`AdapterEvent::Status`] fields; this module is the single source of
//! truth for how they map onto the buckets.

use crate::adapter::SessionChild;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
#[cfg(test)]
use ts_rs::TS;

/// The session buckets clients group on.
///
/// Serialized `snake_case` (`working` / `blocked` / `done`) and shared verbatim
/// by the TUI and web UI as the on-wire grouping signal. `review` is what older
/// servers sent for a session whose PR needs attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Working,
    #[serde(alias = "review")]
    Blocked,
    Done,
}

impl Bucket {
    /// Stable label suitable for UI rendering.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::Blocked => "Needs input",
            Self::Done => "Completed",
        }
    }
}

/// Inputs to the classifier — projection of [`AdapterEvent::Status`]
/// plus the optional PR-attention cache.
#[derive(Debug, Clone, Default)]
pub struct ClassifyInput<'a> {
    pub tempo: Option<&'a str>,
    pub state: Option<&'a str>,
    pub activity: Option<&'a str>,
    pub children: &'a [SessionChild],
    /// Set to `Some("busy" | "waiting")` if the caller tracks transient
    /// user-activity hints in memory (the binary's `q` parameter). `None`
    /// works fine — we just lose the priority-1 short-circuit.
    pub q: Option<&'a str>,
    /// Set to `Some(reason)` when the session is currently refused by the
    /// per-account gateway soft limit. This is a durable,
    /// server-owned block (persisted on the session row), independent of the
    /// churning daemon `tempo`/`state` signals — so it must win over a
    /// `busy`/`active` reading from a worker still retrying behind the 429.
    /// When set the session is unconditionally [`Bucket::Blocked`] (needs the
    /// human to continue on another account); `None` means no soft-limit block.
    pub soft_limit_blocked: Option<&'a str>,
    /// The row is `ended` or `failed`: Completed whatever signal it kept.
    pub ended: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct PrStatus<'a> {
    pub state: &'a str,
    pub checks_passed: u32,
    pub checks_failed: u32,
    pub checks_pending: u32,
    pub review: &'a str,
}

/// Owned counterpart of [`PrStatus`], suitable for storing in the shared
/// best-effort PR status cache ([`PrStatusCache`]).
///
/// [`PrStatus`] borrows its strings so the classifier hot path allocates
/// nothing, but the cache must own its entries (the connector that wrote them
/// has long since returned). Call [`OwnedPrStatus::as_ref`] to obtain a borrowed
/// [`PrStatus`] for [`classify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedPrStatus {
    pub state: String,
    pub checks_passed: u32,
    pub checks_failed: u32,
    pub checks_pending: u32,
    pub review: String,
}

impl OwnedPrStatus {
    /// Borrow this owned status as a [`PrStatus`] for classification.
    #[must_use]
    pub fn as_ref(&self) -> PrStatus<'_> {
        PrStatus {
            state: &self.state,
            checks_passed: self.checks_passed,
            checks_failed: self.checks_failed,
            checks_pending: self.checks_pending,
            review: &self.review,
        }
    }
}

/// Shared, core-owned, best-effort PR status cache keyed by `SessionChild.href`.
///
/// The GitHub connector pushes check/review state in; the classifier reads it.
/// Core never depends on `cctui-github`. Without GitHub the cache stays empty
/// and no session is blocked on its PR.
#[derive(Debug, Clone, Default)]
pub struct PrStatusCache {
    inner: Arc<RwLock<HashMap<String, OwnedPrStatus>>>,
}

impl PrStatusCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace the cached status for `href` (a `SessionChild.href`).
    /// Called by the GitHub connector after an upsert.
    pub fn upsert(&self, href: impl Into<String>, status: OwnedPrStatus) {
        if let Ok(mut map) = self.inner.write() {
            map.insert(href.into(), status);
        }
    }

    /// Drop the cached status for `href`, if any.
    pub fn remove(&self, href: &str) {
        if let Ok(mut map) = self.inner.write() {
            map.remove(href);
        }
    }

    /// Take an owned snapshot of the cache for a classification pass.
    ///
    /// [`classify`] borrows [`PrStatus`] out of a `HashMap`, so the caller holds
    /// this snapshot for the duration of the pass and builds the borrowed map
    /// via [`Self::borrow_map`]. A poisoned lock degrades to an empty snapshot
    /// rather than panicking — losing enrichment, never blocking the list.
    #[must_use]
    pub fn snapshot(&self) -> HashMap<String, OwnedPrStatus> {
        self.inner.read().map(|m| m.clone()).unwrap_or_default()
    }

    /// Build the borrowed `PrStatus` map that [`classify`] expects from an owned
    /// snapshot (see [`Self::snapshot`]).
    #[must_use]
    pub fn borrow_map(snapshot: &HashMap<String, OwnedPrStatus>) -> HashMap<String, PrStatus<'_>> {
        snapshot.iter().map(|(k, v)| (k.clone(), v.as_ref())).collect()
    }
}

impl PrStatus<'_> {
    fn level(&self) -> &'static str {
        if self.checks_failed > 0 {
            "error"
        } else if self.checks_pending > 0 || self.review == "REVIEW_REQUIRED" {
            "warning"
        } else {
            "ok"
        }
    }
}

#[must_use]
fn is_terminal(state: Option<&str>) -> bool {
    matches!(state, Some("done" | "stopped" | "killed" | "failed"))
}

/// Whether the agent itself reported the turn over: a terminal state or an
/// activity verdict. A row that merely stopped reporting does not count.
#[must_use]
pub fn reports_finished(state: Option<&str>, activity: Option<&str>) -> bool {
    is_terminal(state) || matches!(activity, Some("failure" | "stopped" | "success"))
}

/// Apply the classifier. First match wins:
///
/// ```text
/// ended row                                → Done
/// soft-limit block                         → Blocked
/// q == busy                                → Working
/// activity in {failure, stopped}           → Done
/// q == waiting                             → Blocked
/// idle with a PR needing attention         → Blocked
/// activity == success                      → Done
/// tempo == blocked                         → Blocked
/// tempo == active, state working/running,
///   or no signal at all                    → Working
/// otherwise                                → Done
/// ```
#[must_use]
pub fn classify(
    input: &ClassifyInput<'_>,
    pr_cache: &HashMap<String, PrStatus<'_>, impl std::hash::BuildHasher>,
) -> Bucket {
    if input.ended {
        return Bucket::Done;
    }
    // A worker still hammering Retry-After behind a soft-limit 429 looks
    // `busy`/`active`, so the block is checked before any liveness reading.
    if input.soft_limit_blocked.is_some() {
        return Bucket::Blocked;
    }
    if input.q == Some("busy") {
        return Bucket::Working;
    }
    if input.activity == Some("failure") || input.activity == Some("stopped") {
        return Bucket::Done;
    }
    if input.q == Some("waiting") {
        return Bucket::Blocked;
    }
    let working = input.tempo == Some("active")
        || (matches!(input.state, Some("working" | "running"))
            && input.tempo != Some("hibernated"));
    if !working && !is_terminal(input.state) && has_pr_attention(input.children, pr_cache) {
        return Bucket::Blocked;
    }
    if input.activity == Some("success") {
        return Bucket::Done;
    }
    if input.tempo == Some("blocked") {
        return Bucket::Blocked;
    }
    let unreported = input.tempo.is_none() && input.state.is_none() && input.activity.is_none();
    if working || unreported {
        return Bucket::Working;
    }
    Bucket::Done
}

fn has_pr_attention(
    children: &[SessionChild],
    pr_cache: &HashMap<String, PrStatus<'_>, impl std::hash::BuildHasher>,
) -> bool {
    children.iter().any(|child| {
        if child.kind != "pr" {
            return false;
        }
        let Some(pr) = pr_cache.get(&child.href) else { return false };
        if pr.state != "OPEN" {
            return false;
        }
        let level = pr.level();
        level == "error" || (level == "warning" && pr.review != "APPROVED")
    })
}

#[cfg(test)]
mod tests;
