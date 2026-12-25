//! Per-account soft limits on the subscription usage windows.
//!
//! A cctui account (Anthropic OAuth subscription) is often shared with the user's
//! own interactive Claude Code and other workloads. Left unchecked, cctui's own
//! dispatched sessions can drive a window to 100% and rate-limit the human. The
//! soft limit caps cctui's *own* share of each window, backing off before it eats
//! the whole budget — while bypassing the cap for a window that is about to reset
//! anyway (no point hoarding it).
//!
//! Anthropic reports a self-describing `limits` array (session / weekly-all-models
//! / per-model weekly caps, and whatever it adds next), so this module treats
//! usage as a *collection* of normalized windows keyed by a stable canonical
//! identity, and lets each window carry its own independently editable cap +
//! bypass. This module is the pure decision helper: it normalizes the raw usage
//! JSON (three shapes), and evaluates a per-key cap map against it. It adds NO
//! upstream fetch and fails open for any key whose window is missing.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

/// Canonical key for the 5h / session window.
pub const KEY_SESSION: &str = "session";
/// Canonical key for the weekly all-models window.
pub const KEY_WEEKLY_ALL: &str = "weekly_all";
/// Prefix for a per-model weekly window: `weekly_model:<stable-id-or-slug>`.
pub const WEEKLY_MODEL_PREFIX: &str = "weekly_model:";
/// Per-session dollar budget (pay-per-token providers). Never resets.
pub const KEY_SESSION_USD: &str = "session_usd";
/// Rolling 5h dollar spend.
pub const KEY_USD_5H: &str = "usd_5h";
/// Rolling 7d dollar spend.
pub const KEY_USD_7D: &str = "usd_7d";
/// Monthly dollar budget (a calendar month or a 30-day cycle; the window's own
/// `resets_at` says which).
pub const KEY_USD_MONTHLY: &str = "usd_monthly";

/// `Retry-After` for a blocking window with no known reset (a session budget
/// never resets): a bounded hint, not `i64::MAX`.
const NO_RESET_RETRY_SECS: i64 = 3600;

/// Minimum elapsed share before a window's pace is enforceable.
///
/// `expected_pct` is ~0 at a window's start, so the first request of a fresh window would otherwise
/// read as an infinite burn. 10% is 30 minutes of a 5h window.
const PACE_MIN_ELAPSED_FRACTION: f64 = 0.10;
/// Bounds on the pace back-off — long enough to slow a burst, short enough that
/// the harness keeps making progress.
const PACE_RETRY_MIN_SECS: i64 = 30;
const PACE_RETRY_MAX_SECS: i64 = 900;
/// Prefix on a pace refusal's blocking key: a burn rate, not a spent budget.
pub const PACE_REASON_PREFIX: &str = "pace:";

/// Prefix on a durable block key whose cap came from the session's own budget
/// rather than the account configuration.
pub const SESSION_SCOPE_PREFIX: &str = "session_scope:";

/// Whether a canonical key denotes a dollar-denominated window.
#[must_use]
pub fn is_usd_key(key: &str) -> bool {
    matches!(key, KEY_SESSION_USD | KEY_USD_5H | KEY_USD_7D | KEY_USD_MONTHLY)
}

/// Whether a canonical key denotes a per-model weekly window.
#[must_use]
pub fn is_model_scoped_key(key: &str) -> bool {
    key.starts_with(WEEKLY_MODEL_PREFIX)
}

/// Whether a normalized window applies to the model a request will run.
///
/// Non-scoped windows (5h, weekly-all, the dollar ones) always apply. A scoped
/// window applies only when its model matches; with no model known we cannot
/// tell, so every window applies — the conservative side, which can only narrow
/// a margin, never overstate it. Enforcement and election share this one
/// definition so they cannot drift apart.
#[must_use]
pub fn window_applies(window: &UsageWindow, model: Option<&str>) -> bool {
    let Some(scoped) = window.key.strip_prefix(WEEKLY_MODEL_PREFIX) else { return true };
    let Some(model) = model else { return true };
    let requested = slug(model);
    if requested.is_empty() || scoped.is_empty() {
        return true;
    }
    // Either direction: the request may be an alias the window spells out
    // (`fable` vs `claude-fable-5`) or a fuller id than the window's
    // (`claude-opus-4-8-1m` vs `claude-opus-4-8`).
    requested.contains(scoped) || scoped.contains(&requested)
}

/// One window's independently editable soft-limit config.
///
/// All fields optional: no `cap_pct`/`cap_usd` ⇒ no cap on that window; `bypass_minutes` `None` ⇒
/// no bypass. `cap_usd` applies to the dollar windows, `cap_pct` to the percent ones; a window is
/// evaluated against whichever its usage reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "SoftLimitConfig"))]
pub struct SoftLimit {
    /// Max % of the window cctui will consume before refusing more inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub cap_pct: Option<i32>,
    /// Max USD cctui will spend in the window before refusing more inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub cap_usd: Option<f64>,
    /// If the window's `resets_at` is within this many minutes, ignore its cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub bypass_minutes: Option<i32>,
    /// Max burn rate as a multiple of the window's linear budget: `1.5` refuses
    /// once the window is spent 50% faster than evenly. Percent windows only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub pace_cap: Option<f32>,
}

impl SoftLimit {
    const fn is_empty(&self) -> bool {
        self.cap_pct.is_none()
            && self.cap_usd.is_none()
            && self.bypass_minutes.is_none()
            && self.pace_cap.is_none()
    }

    fn effective_pace_cap(&self) -> Option<f64> {
        self.pace_cap.map(f64::from).filter(|c| c.is_finite() && *c > 0.0)
    }
}

/// Per-account soft-limit configuration: a map from canonical window key to that window's cap +
/// bypass.
///
/// Persisted as a validated JSONB map on the provider credential, so newly discovered model-scoped
/// windows need NO migration.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct SoftLimits {
    pub limits: BTreeMap<String, SoftLimit>,
}

impl SoftLimits {
    /// No window has a cap configured ⇒ nothing to evaluate (fast path). A bypass
    /// without a cap is inert, so it does not count as "set".
    #[must_use]
    pub fn is_unset(&self) -> bool {
        !self
            .limits
            .values()
            .any(|l| l.cap_pct.is_some() || l.cap_usd.is_some() || l.pace_cap.is_some())
    }

    /// Parse a stored JSONB soft-limit map. Unknown/malformed keys or entries are
    /// dropped (best-effort); an absent/`null` blob ⇒ empty config.
    pub fn from_json(value: Option<&serde_json::Value>) -> Self {
        let Some(obj) = value.and_then(serde_json::Value::as_object) else {
            return Self::default();
        };
        let mut limits = BTreeMap::new();
        for (key, v) in obj {
            let Some(canon) = canonicalize_key(key) else { continue };
            let limit = SoftLimit {
                cap_pct: v.get("cap_pct").and_then(serde_json::Value::as_i64).map(|n| n as i32),
                cap_usd: v
                    .get("cap_usd")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|n| n.is_finite() && *n >= 0.0),
                bypass_minutes: v
                    .get("bypass_minutes")
                    .and_then(serde_json::Value::as_i64)
                    .map(|n| n as i32),
                pace_cap: v
                    .get("pace_cap")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .map(|n| n as f32),
            };
            if !limit.is_empty() {
                limits.insert(canon, limit);
            }
        }
        Self { limits }
    }
}

/// A canonical window key is one of: `session`, `weekly_all`, or `weekly_model:<slug>` where
/// `<slug>` is `[a-z0-9._-]+`.
///
/// Anything else is rejected so an upstream label cannot inject markup or collide with another
/// account's config. Returns the normalized key (model slug re-slugged).
#[must_use]
pub fn canonicalize_key(key: &str) -> Option<String> {
    let key = key.trim();
    if key == KEY_SESSION || key == KEY_WEEKLY_ALL || is_usd_key(key) {
        return Some(key.to_owned());
    }
    let suffix = key.strip_prefix(WEEKLY_MODEL_PREFIX)?;
    let slug = slug(suffix);
    (!slug.is_empty()).then(|| format!("{WEEKLY_MODEL_PREFIX}{slug}"))
}

/// Lowercase + collapse any run of non-`[a-z0-9._-]` characters to a single `-`, trimming
/// leading/trailing separators.
///
/// Stable and markup-free. Shared with `account_pick`, which slugs a requested model id the same
/// way to match it against a scoped window's key.
#[must_use]
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for c in s.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Strip markup-ish characters and clamp a display label so an upstream-supplied
/// name can never inject markup or blow up the UI. Text only; UIs escape anyway.
fn sanitize_label(s: &str) -> String {
    let cleaned: String =
        s.chars().filter(|c| !c.is_control() && *c != '<' && *c != '>').take(64).collect();
    cleaned.trim().to_owned()
}

/// One normalized usage window, provider-agnostic and self-describing.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UsageWindow {
    /// Stable canonical identity (`session` / `weekly_all` / `weekly_model:<id>`).
    pub key: String,
    /// Forward-compatible kind: `session` | `weekly_all` | `weekly_scoped` | other.
    pub kind: String,
    /// Human display label (`5h`, `Weekly (all models)`, `Weekly Fable`, …).
    pub label: String,
    /// Utilization percent (0–100, may exceed on overage). `0` for a dollar
    /// window with no cap to measure against.
    pub utilization: f64,
    /// USD spent in the window; set only for the dollar windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub amount_usd: Option<f64>,
    /// When the window resets (rfc3339 upstream), if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub resets_at: Option<DateTime<Utc>>,
    /// Length upstream reported for the window, in seconds. `None` when it named
    /// none: the key's usual length then applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null", optional))]
    pub window_seconds: Option<i64>,
    /// Stable upstream model id for a scoped window, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub model_id: Option<String>,
    /// Model display name for a scoped window, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub model_display_name: Option<String>,
}

fn parse_resets_at(v: &serde_json::Value) -> Option<DateTime<Utc>> {
    v.get("resets_at")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

/// Percent for a window, tolerating both the new `percent` and the legacy
/// `utilization` field names.
fn parse_percent(v: &serde_json::Value) -> Option<f64> {
    v.get("percent")
        .and_then(serde_json::Value::as_f64)
        .or_else(|| v.get("utilization").and_then(serde_json::Value::as_f64))
}

/// Normalize any of the three supported usage payloads into a provider-agnostic collection of
/// windows.
///
/// 1. New Anthropic `{"limits":[{kind,percent,resets_at,scope?}, …]}`.
/// 2. Legacy Anthropic fixed fields (`five_hour`/`seven_day`/`seven_day_opus`/…).
/// 3. `OpenAI`'s canonical `{five_hour, seven_day}` shape (same as legacy).
///
/// Missing/malformed entries omit only themselves — one unknown limit never
/// collapses the valid ones.
pub fn normalize_usage_windows(usage: &serde_json::Value) -> Vec<UsageWindow> {
    let mut out = usage.get("limits").and_then(serde_json::Value::as_array).map_or_else(
        || normalize_fixed_fields(usage),
        |arr| arr.iter().filter_map(normalize_structured_limit).collect(),
    );
    // Dollar windows are top-level under their canonical key in every shape, so
    // a payload carrying both (a probe reporting a percent window and a spend)
    // keeps both.
    push_usd_windows(usage, &mut out);
    out
}

/// Top-level `session_usd` / `usd_5h` / `usd_7d` / `usd_monthly` blocks → dollar windows.
fn push_usd_windows(usage: &serde_json::Value, out: &mut Vec<UsageWindow>) {
    for key in [KEY_SESSION_USD, KEY_USD_5H, KEY_USD_7D, KEY_USD_MONTHLY] {
        if out.iter().any(|w| w.key == key) {
            continue;
        }
        if let Some(w) = usage.get(key)
            && let Some(amount_usd) = w.get("amount_usd").and_then(serde_json::Value::as_f64)
        {
            out.push(usd_window(key, amount_usd, parse_resets_at(w)));
        }
    }
}

/// One entry of the new `limits[]` array → a window (or `None` if malformed).
fn normalize_structured_limit(entry: &serde_json::Value) -> Option<UsageWindow> {
    let utilization = parse_percent(entry)?;
    let resets_at = parse_resets_at(entry);
    let kind = entry.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
    let model = entry.get("scope").and_then(|s| s.get("model"));
    let model_id = model
        .and_then(|m| m.get("id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|s| !s.is_empty());
    let model_display_name = model
        .and_then(|m| m.get("display_name"))
        .and_then(serde_json::Value::as_str)
        .map(sanitize_label)
        .filter(|s| !s.is_empty());

    match kind {
        "session" => Some(UsageWindow {
            key: KEY_SESSION.to_owned(),
            kind: "session".to_owned(),
            label: "5h".to_owned(),
            utilization,
            amount_usd: None,
            resets_at,
            window_seconds: None,
            model_id: None,
            model_display_name: None,
        }),
        "weekly_all" => Some(UsageWindow {
            key: KEY_WEEKLY_ALL.to_owned(),
            kind: "weekly_all".to_owned(),
            label: "Weekly (all models)".to_owned(),
            utilization,
            amount_usd: None,
            resets_at,
            window_seconds: None,
            model_id: None,
            model_display_name: None,
        }),
        // `weekly_scoped` and any future scoped kind: key off the stable model id
        // when present, else the slugged display name, so a display-name change
        // never loses config while an id exists.
        _ => {
            let slug_src = model_id.as_deref().or(model_display_name.as_deref())?;
            let s = slug(slug_src);
            if s.is_empty() {
                return None;
            }
            let label = model_display_name
                .clone()
                .map_or_else(|| format!("Weekly {s}"), |n| format!("Weekly {n}"));
            Some(UsageWindow {
                key: format!("{WEEKLY_MODEL_PREFIX}{s}"),
                kind: if kind.is_empty() { "weekly_scoped".to_owned() } else { kind.to_owned() },
                label: sanitize_label(&label),
                utilization,
                amount_usd: None,
                resets_at,
                window_seconds: None,
                model_id,
                model_display_name,
            })
        }
    }
}

/// Identity from the duration upstream reported.
///
/// The `five_hour`/`seven_day` slots are positional, not descriptive — a weekly-only plan reports
/// its weekly limit in the primary slot. `None` keeps the slot's default identity.
fn identity_from_seconds(secs: i64) -> Option<(String, &'static str, String)> {
    if secs <= 0 {
        return None;
    }
    if secs < 86_400 {
        let hours = (secs as f64 / 3600.0).round().max(1.0) as i64;
        return Some((KEY_SESSION.to_owned(), "session", format!("{hours}h")));
    }
    let days = (secs as f64 / 86_400.0).round().max(1.0) as i64;
    let label =
        if days == 7 { "Weekly (all models)".to_owned() } else { format!("{days}d (all models)") };
    Some((KEY_WEEKLY_ALL.to_owned(), "weekly_all", label))
}

/// Legacy/OpenAI fixed-field shape → windows.
fn normalize_fixed_fields(usage: &serde_json::Value) -> Vec<UsageWindow> {
    let mut out: Vec<UsageWindow> = Vec::new();
    let mut push = |field: &str, key: String, kind: &str, label: &str, model: Option<&str>| {
        if let Some(w) = usage.get(field)
            && let Some(utilization) = parse_percent(w)
        {
            let reclassified = model
                .is_none()
                .then(|| {
                    w.get("window_seconds")
                        .and_then(serde_json::Value::as_i64)
                        .and_then(identity_from_seconds)
                })
                .flatten();
            let (key, kind, label) = match reclassified {
                Some((k, kd, l)) => (k, kd, l),
                None => (key, kind, label.to_owned()),
            };
            if out.iter().any(|existing| existing.key == key) {
                return;
            }
            out.push(UsageWindow {
                key,
                kind: kind.to_owned(),
                label,
                utilization,
                amount_usd: None,
                resets_at: parse_resets_at(w),
                window_seconds: w
                    .get("window_seconds")
                    .and_then(serde_json::Value::as_i64)
                    .filter(|secs| *secs > 0),
                model_id: model.map(str::to_owned),
                model_display_name: None,
            });
        }
    };
    push("five_hour", KEY_SESSION.to_owned(), "session", "5h", None);
    push("seven_day", KEY_WEEKLY_ALL.to_owned(), "weekly_all", "Weekly (all models)", None);
    push(
        "seven_day_opus",
        format!("{WEEKLY_MODEL_PREFIX}opus"),
        "weekly_scoped",
        "Weekly Opus",
        Some("opus"),
    );
    push(
        "seven_day_sonnet",
        format!("{WEEKLY_MODEL_PREFIX}sonnet"),
        "weekly_scoped",
        "Weekly Sonnet",
        Some("sonnet"),
    );
    out
}

/// Display label for a dollar window key.
#[must_use]
pub fn usd_label(key: &str) -> &'static str {
    match key {
        KEY_USD_5H => "5h spend",
        KEY_USD_7D => "7d spend",
        KEY_USD_MONTHLY => "Monthly spend",
        _ => "Session spend",
    }
}

/// Build a dollar window. `utilization` stays 0 — a spend has no percentage
/// until a cap is set, and the cap lives in the config, not the usage.
#[must_use]
pub fn usd_window(key: &str, amount_usd: f64, resets_at: Option<DateTime<Utc>>) -> UsageWindow {
    UsageWindow {
        key: key.to_owned(),
        kind: "usd".to_owned(),
        label: usd_label(key).to_owned(),
        utilization: 0.0,
        amount_usd: Some(amount_usd),
        resets_at,
        window_seconds: None,
        model_id: None,
        model_display_name: None,
    }
}

/// Outcome of evaluating an account's usage against its soft limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Under cap, within a bypass window, no cap set, or no usage data — proxy.
    Allow,
    /// At/over a cap and not within the bypass window — refuse with a reason.
    Block {
        /// Seconds until the nearest blocking window resets (for `Retry-After`).
        retry_after_secs: i64,
        /// Human-readable reason surfaced to the worker/UI in the 429 body.
        reason: String,
        /// Canonical key of the blocking window (identifies a model-scoped block).
        key: String,
    },
}

/// Decide whether to allow an inference request, given the normalized usage
/// windows and the per-key cap map.
///
/// Each configured window is evaluated INDEPENDENTLY against its matching
/// normalized window. Fails open: no caps, or a configured key with no matching
/// window, or no usage ⇒ `Allow` (for that key). A key blocks only when its
/// utilization is at/above its cap AND its reset is more than its own
/// `bypass_minutes` away (or unknown). When several keys block, the reason names
/// the nearest-resetting one and `retry_after` is derived from that reset.
///
/// `model` is the model the request will run. A `weekly_model:` window is only
/// evaluated when it applies to it (see [`window_applies`]) — a spent weekly
/// Fable budget must not block an Opus request. `None` means "not known here"
/// and keeps the conservative reading: every window counts.
#[must_use]
pub fn evaluate_soft_limit(
    windows: &[UsageWindow],
    caps: &SoftLimits,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Decision {
    if caps.is_unset() {
        return Decision::Allow;
    }

    let mut blocking: Vec<(i64, String, String)> = Vec::new();
    for (key, limit) in &caps.limits {
        // Missing window for a configured key ⇒ fail open for that key only.
        let Some(win) = windows.iter().find(|w| &w.key == key) else { continue };
        if !window_applies(win, model) {
            continue;
        }
        let over = match (limit.cap_usd, win.amount_usd, limit.cap_pct) {
            (Some(cap_usd), Some(spent), _) => (spent >= cap_usd)
                .then(|| format!("{} at ${spent:.2} (cap ${cap_usd:.2})", win.label)),
            (_, _, Some(cap)) => (win.utilization >= f64::from(cap)).then(|| {
                format!("{} window at {}% (cap {cap}%)", win.label, win.utilization.round() as i64)
            }),
            _ => None,
        };
        let Some(detail) = over else { continue };
        // A window that never resets can never be "about to reset": no bypass.
        let Some(resets_at) = win.resets_at else {
            blocking.push((
                NO_RESET_RETRY_SECS,
                format!("cctui soft limit: {detail}"),
                key.clone(),
            ));
            continue;
        };
        let bypass = i64::from(limit.bypass_minutes.unwrap_or(0).max(0));
        let secs_to_reset = (resets_at - now).num_seconds();
        if secs_to_reset > 0 && secs_to_reset <= bypass * 60 {
            continue;
        }
        let retry = secs_to_reset.max(1);
        let mins = (retry + 59) / 60;
        blocking.push((
            retry,
            format!("cctui soft limit: {detail}, resets in {mins}m"),
            key.clone(),
        ));
    }

    // A level block outranks a pace block: its horizon is the real one, and a
    // pace back-off (seconds) would otherwise always win the `min` and send the
    // worker back into a wall it cannot clear until the window resets.
    if let Some((retry_after_secs, reason, key)) =
        blocking.into_iter().min_by_key(|(secs, _, _)| *secs)
    {
        return Decision::Block { retry_after_secs, reason, key };
    }
    evaluate_pace(windows, caps, model, now)
}

/// Whether a block durably recorded under `key` is lifted by an account's
/// `caps`.
///
/// Only the limit that caused the block gets a say: a session refused by its own
/// `CctuiAgent` budget carries a [`SESSION_SCOPE_PREFIX`] key and survives every
/// account-level change, and an account window is judged against its own cap
/// alone so an unrelated window still over cap cannot hold it. A key the account
/// no longer caps is lifted — the cap that produced it is gone.
#[must_use]
pub fn block_lifted_by(
    key: &str,
    windows: &[UsageWindow],
    caps: &SoftLimits,
    now: DateTime<Utc>,
) -> bool {
    if key.starts_with(SESSION_SCOPE_PREFIX) {
        return false;
    }
    let window_key = key.strip_prefix(PACE_REASON_PREFIX).unwrap_or(key);
    let Some(limit) = caps.limits.get(window_key) else { return true };
    let scoped = SoftLimits { limits: BTreeMap::from([(window_key.to_owned(), *limit)]) };
    matches!(evaluate_soft_limit(windows, &scoped, None, now), Decision::Allow)
}

/// Refuse a window being burned faster than `pace_cap` times its linear budget.
///
/// Fails open wherever the rate is unknowable: no `pace_cap`, no matching
/// window, a window with no `resets_at` or no known length, or one too early in
/// its span to divide by (see [`PACE_MIN_ELAPSED_FRACTION`]). Dollar windows
/// report no utilization, so they never have a pace.
fn evaluate_pace(
    windows: &[UsageWindow],
    caps: &SoftLimits,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Decision {
    let mut blocking: Vec<(i64, String, String)> = Vec::new();
    for (key, limit) in &caps.limits {
        let Some(cap) = limit.effective_pace_cap() else { continue };
        let Some(win) = windows.iter().find(|w| &w.key == key) else { continue };
        if win.amount_usd.is_some() || !window_applies(win, model) {
            continue;
        }
        let Some(pace) = crate::api::pace::for_window(now, win, None) else { continue };
        if pace.elapsed_fraction < PACE_MIN_ELAPSED_FRACTION || pace.ratio <= cap {
            continue;
        }
        if let Some(resets_at) = win.resets_at {
            let bypass = i64::from(limit.bypass_minutes.unwrap_or(0).max(0));
            let secs_to_reset = (resets_at - now).num_seconds();
            if secs_to_reset > 0 && secs_to_reset <= bypass * 60 {
                continue;
            }
        }
        // Waiting this long re-earns the budget already spent: the elapsed span
        // grows until `expected_pct` has caught up with the current burn.
        let elapsed_secs = pace.elapsed_fraction
            * crate::api::pace::window_length(win).map_or(0.0, |d| d.num_seconds() as f64);
        let retry = (elapsed_secs * (pace.ratio / cap - 1.0)).round() as i64;
        blocking.push((
            retry.clamp(PACE_RETRY_MIN_SECS, PACE_RETRY_MAX_SECS),
            format!(
                "cctui pace limit: {} window at {}% with {}% expected by now ({:.1}x, cap {cap:.1}x)",
                win.label,
                win.utilization.round() as i64,
                pace.expected_pct.round() as i64,
                pace.ratio,
            ),
            format!("{PACE_REASON_PREFIX}{key}"),
        ));
    }
    match blocking.into_iter().max_by_key(|(secs, _, _)| *secs) {
        Some((retry_after_secs, reason, key)) => Decision::Block { retry_after_secs, reason, key },
        None => Decision::Allow,
    }
}

#[cfg(test)]
mod tests;
