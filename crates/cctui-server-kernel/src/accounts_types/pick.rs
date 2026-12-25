//! Ranking the candidate accounts an `auto` spawn may bind to.
//!
//! An account is judged on its **narrowest** applicable window, never its
//! idlest: model-scoped windows count only for the launched model, the
//! account's own soft limits count, and dollar windows are excluded from the
//! margin (their caps still block through the soft limit).
//!
//! The `headroom` score is a sustainable rate: each percent window contributes
//! `margin / hours until reset` (floored at [`MIN_HOURS_TO_RESET`]); the lowest
//! rate is divided by the pace penalty and shared with in-flight sessions
//! (`score / (1 + in_flight × RESERVATION)`), so a burst of spawns spreads
//! across the pool instead of landing on one account before usage moves.
//!
//! Pure: the caller does the DB reads and usage fetches.
pub use super::{Blocked, Candidate, Pick};

use chrono::{DateTime, Utc};

use cctui_proto::api::soft_limit::{Decision, UsageWindow, evaluate_soft_limit, window_applies};

/// What a refused credential reports in the detail of [`Pick::Exhausted`].
pub const REAUTH_REASON: &str = "needs reconnecting: its credentials were refused, sign in again";

/// Floor, in hours, on the time left before a window resets when turning its
/// margin into a rate.
///
/// A window resetting in the next minutes (or already past its reset, on a stale
/// reading) must rank as very roomy, not divide by zero.
pub const MIN_HOURS_TO_RESET: f64 = 0.25;

/// Share of an account's sustainable rate each session already in flight on it is assumed
/// to take.
///
/// `1.0` means a new session gets a fair share of the rate: with `n` sessions running, it
/// can count on `score / (n + 1)`. Smaller values under-count what a running session
/// burns: at `0.15`, the incident this was written for (16 spawns in three hours, see the
/// tests) still piles every spawn onto the same account.
pub const RESERVATION: f64 = 1.0;

/// Percent windows carry a meaningful margin; dollar ones do not.
const fn is_percent_window(window: &UsageWindow) -> bool {
    window.amount_usd.is_none()
}

/// How much room a candidate has, once time and load are weighed in.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Standing {
    /// What the candidate is ranked on (higher is better).
    score: f64,
    /// Raw margin of the window that set the score.
    headroom_pct: f64,
    /// That window's reset.
    resets_at: Option<DateTime<Utc>>,
}

/// Margin per hour left in `window`: the rate at which it can be spent without
/// hitting its wall before it resets. A window that never resets keeps its raw
/// margin.
fn sustainable_rate(window: &UsageWindow, now: DateTime<Utc>) -> f64 {
    let margin = 100.0 - window.utilization;
    window.resets_at.map_or(margin, |resets_at| {
        let hours = (resets_at - now).num_seconds() as f64 / 3600.0;
        margin / hours.max(MIN_HOURS_TO_RESET)
    })
}

/// The tightest applicable percent window (lowest sustainable rate) with that
/// rate, or `None` when there is none to measure.
fn tightest_window<'w>(
    windows: &[&'w UsageWindow],
    now: DateTime<Utc>,
) -> Option<(f64, &'w UsageWindow)> {
    windows
        .iter()
        .filter(|w| is_percent_window(w))
        .map(|w| (sustainable_rate(w, now), *w))
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
}

/// A window at or past 100% is spent regardless of any configured cap.
fn spent_window<'w>(windows: &[&'w UsageWindow]) -> Option<&'w UsageWindow> {
    windows.iter().find(|w| is_percent_window(w) && w.utilization >= 100.0).copied()
}

fn resets_phrase(window: &UsageWindow, now: DateTime<Utc>) -> String {
    let Some(resets_at) = window.resets_at else { return String::new() };
    let mins = (resets_at - now).num_minutes();
    if mins <= 0 {
        return String::new();
    }
    if mins < 60 {
        format!(", resets in {mins}m")
    } else {
        format!(", resets in {}h", (mins + 59) / 60)
    }
}

/// Rank `candidates` and pick one.
///
/// Ordering: accounts with a known, positive margin first (highest score wins,
/// ties broken by name so the choice is deterministic); then accounts whose
/// usage could not be read, least loaded first, then by name. An unreadable
/// account ranks behind every readable one with room — we have positive
/// evidence for the latter and none for the former — but it stays eligible, so
/// a flaky usage endpoint degrades the choice instead of blocking the launch.
///
/// [`Pick::Exhausted`] is returned only when every candidate was read AND every
/// one is out (a candidate to reconnect counts as out). "Usage unavailable"
/// must never masquerade as "you are out of allocation".
#[must_use]
pub fn pick_account(candidates: &[Candidate], model: Option<&str>, now: DateTime<Utc>) -> Pick {
    if candidates.is_empty() {
        return Pick::None;
    }

    let mut ranked: Vec<(Standing, &Candidate)> = Vec::new();
    let mut unknown: Vec<(u32, &str, uuid::Uuid)> = Vec::new();
    let mut blocked: Vec<Blocked> = Vec::new();

    for candidate in candidates {
        match availability(candidate, model, now) {
            Err(reason) => blocked.push(reason),
            // Readable, but nothing measurable (no percent window at all):
            // eligible, yet with no margin to compare, so it queues with the
            // unknowns rather than outranking a measured account.
            Ok(None) => unknown.push((candidate.in_flight, &candidate.name, candidate.id)),
            Ok(Some(standing)) => ranked.push((standing, candidate)),
        }
    }

    // Highest score first; name ascending breaks ties so repeated spawns under
    // identical usage and load always land on the same account.
    ranked.sort_by(|a, b| {
        b.0.score
            .partial_cmp(&a.0.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.name.cmp(&b.1.name))
    });
    if let Some((standing, candidate)) = ranked.first() {
        return Pick::Chosen {
            id: candidate.id,
            name: candidate.name.clone(),
            headroom_pct: Some(standing.headroom_pct),
            score: Some(standing.score),
            resets_at: standing.resets_at,
        };
    }
    // Nothing measured to compare: spread by load, then by name.
    unknown.sort_unstable();
    if let Some((_, name, id)) = unknown.first() {
        return Pick::Chosen {
            id: *id,
            name: (*name).to_owned(),
            headroom_pct: None,
            score: None,
            resets_at: None,
        };
    }
    blocked.sort_by(|a, b| a.name.cmp(&b.name));
    Pick::Exhausted(blocked)
}

/// One candidate's standing: `Err` when it is out (spent window or a cap the gateway
/// would enforce), `Ok(Some(standing))` when it has measured room, and `Ok(None)` when it
/// is eligible but unmeasurable — usage unreadable, or read with no percent window to
/// compare.
///
/// The three cases are what both strategies need, so they share one evaluation and can
/// never disagree about who is out.
fn availability(
    candidate: &Candidate,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<Standing>, Blocked> {
    // Before the usage test: a refused credential usually cannot read its
    // usage either, and "unknown" is eligible, so checking it later would let
    // the account that just answered 401 win the election again.
    if candidate.needs_reauth {
        return Err(Blocked { name: candidate.name.clone(), reason: REAUTH_REASON.to_owned() });
    }
    if !candidate.usage_known {
        return Ok(None);
    }
    let applicable: Vec<&UsageWindow> =
        candidate.windows.iter().filter(|w| window_applies(w, model)).collect();

    // A spent window is disqualifying on its own; a configured cap
    // disqualifies through the same evaluator the gateway uses, so a pick and
    // the gateway can never disagree about who is available.
    if let Some(window) = spent_window(&applicable) {
        return Err(Blocked {
            name: candidate.name.clone(),
            reason: format!(
                "{} at {}%{}",
                window.label,
                window.utilization.round() as i64,
                resets_phrase(window, now)
            ),
        });
    }
    let owned: Vec<UsageWindow> = applicable.iter().map(|w| (*w).clone()).collect();
    if let Decision::Block { reason, .. } =
        evaluate_soft_limit(&owned, &candidate.limits, model, now)
    {
        return Err(Blocked { name: candidate.name.clone(), reason });
    }
    let penalty = pace_penalty(candidate, &applicable, now);
    let load = f64::from(candidate.in_flight).mul_add(RESERVATION, 1.0);
    Ok(tightest_window(&applicable, now).map(|(rate, window)| Standing {
        score: rate / penalty / load,
        headroom_pct: 100.0 - window.utilization,
        resets_at: window.resets_at,
    }))
}

/// Divisor discounting the score of an account that is burning faster than its windows'
/// linear budget, so a new session prefers a calmer sibling with the same room.
///
/// `1.0` (no discount) unless the account opted into pace limits and some applicable
/// window is actually over pace.
fn pace_penalty(candidate: &Candidate, applicable: &[&UsageWindow], now: DateTime<Utc>) -> f64 {
    if !candidate.limits.limits.values().any(|l| l.pace_cap.is_some()) {
        return 1.0;
    }
    applicable
        .iter()
        .filter(|w| is_percent_window(w))
        .filter_map(|w| cctui_proto::api::pace::for_window(now, w, None))
        .map(|p| p.ratio)
        .fold(1.0_f64, f64::max)
}

/// Walk `candidates` in the order given and take the first one with room — the
/// `ordered` pool strategy.
///
/// A ladder, not a balancer: it exists because "spend the cheap account first,
/// only spill to the expensive one when it is dry" is a real policy that no
/// amount of headroom ranking expresses. Position beats margin entirely; a
/// member at 95% used still wins over an untouched one below it.
///
/// Unmeasurable members are eligible in place, on the same fail-open reasoning
/// as [`pick_account`]: an unreadable usage endpoint must degrade the choice,
/// never skip a rung the user deliberately put first.
#[must_use]
pub fn pick_in_order(candidates: &[Candidate], model: Option<&str>, now: DateTime<Utc>) -> Pick {
    if candidates.is_empty() {
        return Pick::None;
    }
    let mut blocked: Vec<Blocked> = Vec::new();
    for candidate in candidates {
        match availability(candidate, model, now) {
            Err(reason) => blocked.push(reason),
            Ok(standing) => {
                return Pick::Chosen {
                    id: candidate.id,
                    name: candidate.name.clone(),
                    headroom_pct: standing.map(|s| s.headroom_pct),
                    score: standing.map(|s| s.score),
                    resets_at: standing.and_then(|s| s.resets_at),
                };
            }
        }
    }
    Pick::Exhausted(blocked)
}

/// Whether an account can serve `model` at all, judged on its provider row's
/// model catalog (`account_providers.models`) and alias map.
///
/// A row with no catalog (an OAuth subscription) serves whatever its harness
/// asks for. A row with a catalog is *closed*: an `anthropic-compatible`
/// endpoint in front of a local model answers `404 model_not_found` to any id
/// it does not list, which the harness reports as "There's an issue with the
/// selected model". Such an account is a candidate only when the requested
/// model, after the alias map, is one of its catalog entries (by id or
/// label). With no model named the harness would send its own default, a
/// model the catalog does not list either, so it is no candidate then.
///
/// The metered families are exempt: their catalog is a price list, not the
/// harness's model list (opencode resolves every model through it, gemini
/// ships its own defaults).
pub fn serves_model(
    family: crate::accounts_types::Family,
    catalog: Option<&serde_json::Value>,
    aliases: Option<&serde_json::Value>,
    model: Option<&str>,
) -> bool {
    if family.is_metered() {
        return true;
    }
    let Some(entries) = catalog.and_then(serde_json::Value::as_array).filter(|a| !a.is_empty())
    else {
        return true;
    };
    let Some(requested) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return false;
    };
    let resolved = aliases
        .and_then(|a| a.get(requested))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(requested);
    entries.iter().any(|e| {
        ["model", "label"]
            .iter()
            .any(|k| e.get(*k).and_then(serde_json::Value::as_str) == Some(resolved))
    })
}

#[cfg(test)]
mod tests;
