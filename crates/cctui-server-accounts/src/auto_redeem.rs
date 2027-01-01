//! Spend a usage-limit reset the moment it would help, instead of letting it
//! expire unused.
//!
//! Per provider credential, opt-in, policy-driven: the policy lives in `account_providers.provider_settings` under `auto_limit_reset`, so a
//! new knob needs no migration. Usage is read through the per-account cache
//! (never fetched directly), the claim goes through the same path as the
//! button, and a per-provider advisory lock plus the audit table keep a
//! multi-replica deployment from spending one credit twice.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::context::AccountsHost;
use crate::routes::limit_reset::{self, LimitResetEntry, limit_resets_at};
use cctui_proto::api::soft_limit::{
    KEY_SESSION, KEY_WEEKLY_ALL, UsageWindow, normalize_usage_windows,
};

/// Key under `provider_settings`.
pub const SETTINGS_KEY: &str = "auto_limit_reset";

pub const DEFAULT_WEEK_USED_PCT: f64 = 95.0;
pub const DEFAULT_WEEK_DAYS_LEFT: f64 = 1.0;

/// A reset that refills the five hours only is worth it with this much of them
/// still to wait.
const FIVE_HOUR_LEFT_SECS: i64 = 3600;

/// A reset expiring this soon is lost if it is not used now.
const EXPIRING_SECS: i64 = 24 * 3600;

/// An expiring reset gives the week something back from here on.
const EXPIRING_WEEK_USED_PCT: f64 = 50.0;

/// A reset claimed less than this long ago, by anyone, parks the credential:
/// the cached usage may still describe the pre-claim windows.
const COOLDOWN_SECS: i64 = 15 * 60;

/// Figures older than this spend nothing. A usage endpoint that fails leaves the
/// last ones in the cache, and another server's claim leaves them there as well.
/// Shorter than [`COOLDOWN_SECS`], so what counts was read after every claim
/// that no longer parks the credential.
const FIGURES_MAX_AGE: std::time::Duration = std::time::Duration::from_mins(5);

/// Separates these advisory-lock keys from any other user of the same space.
const LOCK_NAMESPACE: i64 = 0x6c69_6d72_7365_7400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    pub enabled: bool,
    /// A reset that refills the week waits until this much of it is used; one
    /// that refills only the five hours needs the week below it.
    pub week_used_pct: f64,
    /// A reset that refills the week is kept when the week starts anew sooner
    /// than this many days.
    pub week_days_left: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: false,
            week_used_pct: DEFAULT_WEEK_USED_PCT,
            week_days_left: DEFAULT_WEEK_DAYS_LEFT,
        }
    }
}

impl Policy {
    /// Read the policy from a stored `provider_settings` blob. Anything absent
    /// or malformed falls back to the default, and the default is off.
    #[must_use]
    pub fn from_provider_settings(settings: Option<&Value>) -> Self {
        let defaults = Self::default();
        let Some(p) = settings.and_then(|s| s.get(SETTINGS_KEY)).filter(|v| v.is_object()) else {
            return defaults;
        };
        let num = |k: &str, default: f64| {
            p.get(k)
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(default)
        };
        Self {
            enabled: p.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            week_used_pct: num("week_used_pct", defaults.week_used_pct),
            week_days_left: num("week_days_left", defaults.week_days_left),
        }
    }
}

/// What the policy says about a credential's cached usage right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Spend the reset of this id: a Codex credit, a Claude grant, or
    /// [`AT_WALL`].
    Redeem {
        credit_id: String,
        reason: String,
    },
    Hold(&'static str),
}

/// Claude's at-wall program. Named in a claim, because a claim without a name
/// spends the next gifted grant first.
const AT_WALL: &str = "juniper_tide";

fn window(usage: &Value, key: &str) -> Option<UsageWindow> {
    normalize_usage_windows(usage).into_iter().find(|w| w.key == key)
}

fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

/// What a reset gives back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refills {
    Week {
        five_hours: bool,
    },
    FiveHours,
    /// Upstream did not say, or named a limit this policy cannot judge.
    Unknown,
}

fn refills(entry: &LimitResetEntry) -> Refills {
    if entry.id == AT_WALL {
        return Refills::FiveHours;
    }
    let has = |k: &str| entry.restores.iter().any(|r| r == k);
    if has("seven_day") {
        Refills::Week { five_hours: has("five_hour") }
    } else if has("five_hour") && entry.restores.len() == 1 {
        Refills::FiveHours
    } else {
        Refills::Unknown
    }
}

/// Pure: the policy applied to one usage payload at `now`. Off ⇒ `Hold`.
#[must_use]
pub fn decide(provider: &str, policy: &Policy, usage: &Value, now: DateTime<Utc>) -> Decision {
    if !policy.enabled {
        return Decision::Hold("auto-redeem is off");
    }
    if !matches!(provider, "openai" | "anthropic") {
        return Decision::Hold("provider has no limit reset");
    }
    let mut hold = "no reset available";
    for entry in limit_resets_at(provider, usage, now).into_iter().filter(|e| e.usable) {
        match judge(&entry, policy, usage, now) {
            Ok(reason) => return Decision::Redeem { credit_id: entry.id, reason },
            Err(why) => hold = why,
        }
    }
    Decision::Hold(hold)
}

/// Whether now is the time for this one reset: the reason to spend it, or the
/// reason to keep it.
fn judge(
    entry: &LimitResetEntry,
    policy: &Policy,
    usage: &Value,
    now: DateTime<Utc>,
) -> Result<String, &'static str> {
    let session = window(usage, KEY_SESSION);
    let Some(week) = window(usage, KEY_WEEKLY_ALL) else {
        return Err("weekly window unknown");
    };
    let left = |w: &UsageWindow| w.resets_at.map(|at| (at - now).num_seconds());
    let used = week.utilization;
    let five_hours_empty = session.as_ref().is_some_and(|s| {
        s.utilization >= 100.0 && left(s).is_some_and(|secs| secs >= FIVE_HOUR_LEFT_SECS)
    });

    let five_hours = match refills(entry) {
        Refills::Unknown => return Err("what the reset refills is unknown"),
        Refills::FiveHours if !five_hours_empty => {
            return Err("5h window not used up, or back within the hour");
        }
        Refills::FiveHours if used >= policy.week_used_pct => {
            return Err("no room left in the week");
        }
        Refills::FiveHours => return Ok(format!("5h window used up, week at {used:.0}%")),
        Refills::Week { five_hours } => five_hours,
    };

    let week_lasts =
        left(&week).is_some_and(|secs| secs as f64 >= policy.week_days_left * 86_400.0);
    if used >= policy.week_used_pct && week_lasts {
        return Ok(format!("week at {used:.0}% (from {:.0}%)", policy.week_used_pct));
    }
    let expiring = entry
        .expires_at
        .as_deref()
        .and_then(parse_rfc3339)
        .is_some_and(|at| (at - now).num_seconds() <= EXPIRING_SECS);
    let gives_back =
        (used >= EXPIRING_WEEK_USED_PCT && week_lasts) || (five_hours && five_hours_empty);
    if expiring && gives_back {
        return Ok(format!("reset expires within a day, week at {used:.0}%"));
    }
    if used < policy.week_used_pct {
        Err("week not used enough")
    } else {
        Err("week starts anew too soon, or at an unknown time")
    }
}

/// `true` when a reset was claimed on the credential within `within_secs`.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn recently_redeemed(pool: &PgPool, provider_id: Uuid, within_secs: i64) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM account_limit_resets \
         WHERE provider_id = $1 AND at > now() - make_interval(secs => $2::double precision))",
    )
    .bind(provider_id)
    .bind(within_secs as f64)
    .fetch_one(pool)
    .await
    .unwrap_or(true)
}

/// `true` when a named credit already settled as spent, by any replica or by hand.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn already_claimed(pool: &PgPool, provider_id: Uuid, credit_id: &str) -> bool {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM account_limit_resets \
         WHERE provider_id = $1 AND credit_id = $2 \
           AND outcome IN ('reset', 'already_redeemed', 'already_used'))",
    )
    .bind(provider_id)
    .bind(credit_id)
    .fetch_one(pool)
    .await
    .unwrap_or(true)
}

fn lock_key(provider_id: Uuid) -> i64 {
    let bytes = provider_id.as_bytes();
    let mut head = [0u8; 8];
    head.copy_from_slice(&bytes[..8]);
    i64::from_le_bytes(head) ^ LOCK_NAMESPACE
}

/// A session-level Postgres advisory lock on one credential, held on its own
/// pooled connection.
///
/// Whichever replica takes it owns that credential's claim until it releases;
/// the others skip the credential this tick.
pub struct ClaimLock {
    conn: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
    key: i64,
}

impl ClaimLock {
    #[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
    pub async fn try_acquire(pool: &PgPool, provider_id: Uuid) -> Option<Self> {
        let key = lock_key(provider_id);
        // Held from here on: cut off in the query, it may have the lock already.
        let mut lock = Self { conn: Some(pool.acquire().await.ok()?), key };
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut **lock.conn.as_mut()?)
            .await
            .ok()?;
        if !got {
            lock.conn = None;
            return None;
        }
        Some(lock)
    }

    /// Unlock, and give the connection back to the pool.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn release(mut self) {
        let Some(conn) = self.conn.as_mut() else { return };
        let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1)")
            .bind(self.key)
            .fetch_one(&mut **conn)
            .await;
        if matches!(unlocked, Ok(true)) {
            drop(self.conn.take());
        }
    }
}

/// The lock lives as long as its connection, so one that still has it is closed.
impl Drop for ClaimLock {
    fn drop(&mut self) {
        if let Some(conn) = &mut self.conn {
            conn.close_on_drop();
        }
    }
}

#[derive(sqlx::FromRow)]
struct Candidate {
    id: Uuid,
    provider: String,
    account_name: String,
    provider_settings: Option<Value>,
}

/// One pass over every credential with the toggle on.
///
/// Each is judged against the usage the soft-limit path already caches
/// (refreshed at most once per cache TTL, never on demand here), and a credit
/// is spent at most once across replicas. Best-effort: every failure is logged
/// and the next tick retries.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep(state: &impl AccountsHost) {
    let rows: Vec<Candidate> = match sqlx::query_as(
        "SELECT p.id, p.provider, a.name AS account_name, p.provider_settings \
         FROM account_providers p JOIN accounts a ON a.id = p.account_id \
         WHERE p.provider IN ('openai', 'anthropic') \
           AND (p.provider_settings -> $1 ->> 'enabled') = 'true'",
    )
    .bind(SETTINGS_KEY)
    .fetch_all(state.kernel_pool())
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("auto-redeem sweep query failed: {e}");
            return;
        }
    };
    for row in rows {
        let policy = Policy::from_provider_settings(row.provider_settings.as_ref());
        if !policy.enabled {
            continue;
        }
        let Some(usage) = recent_usage(state, row.id).await else {
            continue;
        };
        let Decision::Redeem { credit_id, reason } =
            decide(&row.provider, &policy, &usage, Utc::now())
        else {
            continue;
        };
        let several = limit_reset::holds_several_uses(&usage, &credit_id);
        redeem_once(state, &row, credit_id, several, &reason).await;
    }
}

/// The cached usage, unless it is too old to spend a reset on.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
async fn recent_usage(state: &impl AccountsHost, provider_id: Uuid) -> Option<Value> {
    let usage = crate::routes::gateway::usage_for_soft_limit(state, provider_id).await?;
    let age = state.usage_cache().get(&provider_id)?.fetched_at.elapsed();
    if age > FIGURES_MAX_AGE {
        tracing::info!(account = %provider_id, age_secs = age.as_secs(), "auto-redeem: usage too old");
        return None;
    }
    Some(usage)
}

#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %row.id))]
async fn redeem_once(
    state: &impl AccountsHost,
    row: &Candidate,
    credit_id: String,
    several_uses: bool,
    reason: &str,
) {
    if recently_redeemed(state.kernel_pool(), row.id, COOLDOWN_SECS).await {
        return;
    }
    if !several_uses && already_claimed(state.kernel_pool(), row.id, &credit_id).await {
        return;
    }
    let Some(lock) = ClaimLock::try_acquire(state.kernel_pool(), row.id).await else {
        return;
    };
    if !recently_redeemed(state.kernel_pool(), row.id, COOLDOWN_SECS).await {
        tracing::info!(account = %row.id, provider = %row.provider, "auto-redeem: {reason}");
        match limit_reset::redeem(state, row.id, &row.provider, Some(credit_id), None).await {
            Ok(out) => {
                tracing::info!(account = %row.id, outcome = %out.outcome, "auto-redeem settled");
                if limit_reset::invalidates_usage(&out.outcome) {
                    state.bus().publish_server(cctui_proto::ws::ServerEvent::LimitResetRedeemed {
                        account_id: row.id,
                        account_name: row.account_name.clone(),
                        provider: row.provider.clone(),
                        outcome: out.outcome,
                        credit_id: out.credit_id,
                    });
                }
            }
            Err(e) => tracing::warn!(account = %row.id, "auto-redeem failed: {e}"),
        }
    }
    lock.release().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        parse_rfc3339("2026-10-07T12:00:00Z").unwrap()
    }

    fn on() -> Policy {
        Policy { enabled: true, ..Policy::default() }
    }

    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    fn after(secs: i64) -> String {
        (now() + chrono::Duration::seconds(secs)).to_rfc3339()
    }

    /// `(used %, seconds until it starts anew)` of the five hours and the week.
    fn windows(five_hours: (f64, i64), week: (f64, i64)) -> Value {
        json!({
            "five_hour": { "utilization": five_hours.0, "resets_at": after(five_hours.1) },
            "seven_day": { "utilization": week.0, "resets_at": after(week.1) },
        })
    }

    fn with_codex(mut usage: Value, reset_type: &str, expires: i64) -> Value {
        usage["reset_credits"] = json!({
            "available_count": 1,
            "credits": [{
                "id": "credit-1", "status": "available", "reset_type": reset_type,
                "expires_at": after(expires), "title": "Reset"
            }]
        });
        usage
    }

    fn with_grant(mut usage: Value, clears: &Value, expires: i64) -> Value {
        usage["cedar_ember"] = json!({
            "eligible": true, "next_grant_id": "gift",
            "grants": [{
                "id": "gift", "resets_total": 2, "resets_left": 1, "clears": clears,
                "ends_at": after(expires), "paused": false, "usable_now": true,
                "use_requires_limit": false
            }]
        });
        usage
    }

    fn with_at_wall(mut usage: Value, available: bool, eligible: bool) -> Value {
        usage["juniper_tide"] = json!({
            "eligible": eligible, "available": available, "next_available_at": after(HOUR)
        });
        usage
    }

    fn spends(provider: &str, policy: &Policy, usage: &Value) -> Option<String> {
        match decide(provider, policy, usage, now()) {
            Decision::Redeem { credit_id, .. } => Some(credit_id),
            Decision::Hold(_) => None,
        }
    }

    #[test]
    fn policy_reads_settings_and_defaults_off() {
        assert_eq!(Policy::from_provider_settings(None), Policy::default());
        assert!(!Policy::default().enabled);
        let settings = json!({
            "other": 1,
            "auto_limit_reset": { "enabled": true, "week_used_pct": 80, "week_days_left": 2 }
        });
        assert_eq!(
            Policy::from_provider_settings(Some(&settings)),
            Policy { enabled: true, week_used_pct: 80.0, week_days_left: 2.0 }
        );
        let before = json!({ "auto_limit_reset": {
            "enabled": true, "used_pct": 90, "expires_within_hours": 24, "weekly_max_pct": 80
        } });
        assert_eq!(Policy::from_provider_settings(Some(&before)), on());
        let junk = json!({ "auto_limit_reset": { "enabled": "yes", "week_used_pct": -3 } });
        assert_eq!(Policy::from_provider_settings(Some(&junk)), Policy::default());
    }

    #[test]
    fn disabled_policy_never_redeems() {
        let usage = windows((100.0, 3 * HOUR), (97.0, 3 * DAY));
        for (provider, usage) in [
            ("openai", with_codex(usage.clone(), "full", HOUR)),
            ("anthropic", with_grant(usage, &json!(["five_hour", "seven_day"]), HOUR)),
        ] {
            assert_eq!(
                decide(provider, &Policy::default(), &usage, now()),
                Decision::Hold("auto-redeem is off")
            );
        }
    }

    /// Every reset that refills the week, against `(5h, week, reset expires in)`.
    #[test]
    fn a_reset_of_the_week_waits_for_a_used_week_with_time_left() {
        let far = 20 * DAY;
        let table = [
            // The owner's two counterexamples: a week at 10 %, a week about to start anew.
            ((20.0, 3 * HOUR), (10.0, 3 * DAY), far, false),
            ((20.0, 3 * HOUR), (99.0, DAY - 1), far, false),
            ((20.0, 3 * HOUR), (95.0, DAY), far, true),
            ((20.0, 3 * HOUR), (94.9, 3 * DAY), far, false),
            ((20.0, 3 * HOUR), (100.0, 6 * DAY), far, true),
            ((100.0, 3 * HOUR), (10.0, 3 * DAY), far, false),
            ((100.0, 3 * HOUR), (60.0, 3 * DAY), far, false),
            // About to expire: only where it gives something back.
            ((20.0, 3 * HOUR), (49.0, 3 * DAY), 12 * HOUR, false),
            ((20.0, 3 * HOUR), (50.0, 3 * DAY), 12 * HOUR, true),
            ((20.0, 3 * HOUR), (50.0, 3 * DAY), 25 * HOUR, false),
            ((20.0, 3 * HOUR), (60.0, 12 * HOUR), 12 * HOUR, false),
        ];
        for (five_hours, week, expires, want) in table {
            let usage = windows(five_hours, week);
            let both = json!(["five_hour", "seven_day"]);
            for (provider, usage, id) in [
                ("openai", with_codex(usage.clone(), "full", expires), "credit-1"),
                ("openai", with_codex(usage.clone(), "weekly", expires), "credit-1"),
                ("anthropic", with_grant(usage.clone(), &both, expires), "gift"),
                ("anthropic", with_grant(usage.clone(), &json!(["seven_day"]), expires), "gift"),
            ] {
                assert_eq!(
                    spends(provider, &on(), &usage),
                    want.then(|| id.to_owned()),
                    "{five_hours:?} {week:?} {usage}"
                );
            }
        }
    }

    #[test]
    fn an_expiring_reset_of_both_gives_back_the_five_hours_too() {
        let usage = |left| windows((100.0, left), (10.0, 3 * DAY));
        let spent = |reset_type, left| {
            spends("openai", &on(), &with_codex(usage(left), reset_type, 12 * HOUR)).is_some()
        };
        assert!(spent("full", 2 * HOUR));
        assert!(!spent("full", HOUR - 1));
        assert!(!spent("weekly", 2 * HOUR));
    }

    #[test]
    fn a_reset_of_the_five_hours_waits_until_they_are_used_up() {
        let table = [
            ((100.0, HOUR), (94.0, 3 * DAY), true),
            ((99.0, 3 * HOUR), (30.0, 3 * DAY), false),
            ((100.0, HOUR - 1), (30.0, 3 * DAY), false),
            ((100.0, 3 * HOUR), (95.0, 3 * DAY), false),
        ];
        for (five_hours, week, want) in table {
            let usage = windows(five_hours, week);
            for (provider, usage, id) in [
                ("openai", with_codex(usage.clone(), "five_hour", 20 * DAY), "credit-1"),
                ("openai", with_codex(usage.clone(), "five_hour", HOUR), "credit-1"),
                ("anthropic", with_at_wall(usage.clone(), true, true), "juniper_tide"),
            ] {
                assert_eq!(
                    spends(provider, &on(), &usage),
                    want.then(|| id.to_owned()),
                    "{five_hours:?} {week:?} {usage}"
                );
            }
        }
    }

    /// The at-wall reset is claimed by name: an unnamed claim takes the grant.
    #[test]
    fn a_gifted_week_is_not_spent_on_the_five_hours() {
        let usage = windows((100.0, 3 * HOUR), (30.0, 3 * DAY));
        let gift = with_grant(usage, &json!(["five_hour", "seven_day"]), 20 * DAY);
        assert_eq!(spends("anthropic", &on(), &gift), None);
        assert_eq!(
            spends("anthropic", &on(), &with_at_wall(gift, true, true)).as_deref(),
            Some("juniper_tide")
        );
    }

    #[test]
    fn a_reset_that_does_not_say_what_it_refills_is_kept() {
        let usage = || windows((100.0, 3 * HOUR), (97.0, 3 * DAY));
        let unknown = Decision::Hold("what the reset refills is unknown");
        assert_eq!(decide("openai", &on(), &with_codex(usage(), "new", HOUR), now()), unknown);
        for clears in [json!([]), json!(["seven_day_opus"]), json!(["five_hour", "new"])] {
            let usage = with_grant(usage(), &clears, HOUR);
            assert_eq!(decide("anthropic", &on(), &usage, now()), unknown, "{clears}");
        }
    }

    #[test]
    fn spent_expired_or_refused_resets_are_not_available() {
        let usage = || windows((100.0, 3 * HOUR), (97.0, 3 * DAY));
        let none = Decision::Hold("no reset available");
        let mut spent = with_codex(usage(), "full", DAY);
        spent["reset_credits"]["credits"][0]["status"] = json!("redeemed");
        assert_eq!(decide("openai", &on(), &spent, now()), none);
        assert_eq!(decide("openai", &on(), &with_codex(usage(), "full", -HOUR), now()), none);
        assert_eq!(decide("openai", &on(), &usage(), now()), none);
        for (available, eligible) in [(false, true), (true, false)] {
            let usage = with_at_wall(usage(), available, eligible);
            assert_eq!(decide("anthropic", &on(), &usage, now()), none);
        }
        assert_eq!(
            decide("google", &on(), &usage(), now()),
            Decision::Hold("provider has no limit reset")
        );
    }

    #[test]
    fn an_unknown_window_or_time_keeps_the_reset() {
        let full = || with_codex(windows((100.0, 3 * HOUR), (97.0, 3 * DAY)), "full", 20 * DAY);
        let mut usage = full();
        usage.as_object_mut().unwrap().remove("seven_day");
        assert_eq!(spends("openai", &on(), &usage), None);
        let mut usage = full();
        usage["seven_day"].as_object_mut().unwrap().remove("resets_at");
        assert_eq!(spends("openai", &on(), &usage), None);
        let mut usage = with_at_wall(windows((100.0, 3 * HOUR), (30.0, 3 * DAY)), true, true);
        usage["five_hour"].as_object_mut().unwrap().remove("resets_at");
        assert_eq!(spends("anthropic", &on(), &usage), None);
    }

    #[test]
    fn both_numbers_are_the_owners() {
        let policy = Policy { week_used_pct: 80.0, week_days_left: 3.0, ..on() };
        let usage = |used, days| {
            with_codex(windows((20.0, 3 * HOUR), (used, days * DAY)), "full", 20 * DAY)
        };
        assert!(spends("openai", &policy, &usage(80.0, 3)).is_some());
        assert!(spends("openai", &policy, &usage(79.0, 3)).is_none());
        assert!(spends("openai", &policy, &usage(99.0, 2)).is_none());
    }

    #[test]
    fn lock_keys_are_stable_and_distinct() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_eq!(lock_key(a), lock_key(a));
        assert_ne!(lock_key(a), lock_key(b));
    }

    async fn fixture(pool: &PgPool) -> Uuid {
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("auto-redeem-{}", Uuid::new_v4()))
        .fetch_one(pool)
        .await
        .unwrap();
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(user)
                .bind(format!("auto-redeem-{}", Uuid::new_v4()))
                .fetch_one(pool)
                .await
                .unwrap();
        sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider, provider_settings) \
             VALUES ($1, $2, 'openai', $3) RETURNING id",
        )
        .bind(user)
        .bind(account)
        .bind(json!({ SETTINGS_KEY: { "enabled": true } }))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A sweep that is cut off, at a shutdown say, must not keep the credential.
    #[tokio::test]
    async fn a_lock_that_is_dropped_is_free_again() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("a_lock_that_is_dropped_is_free_again")
        else {
            return;
        };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let provider = Uuid::new_v4();
        let cut_off = ClaimLock::try_acquire(&pool, provider).await.expect("locks");
        drop(cut_off);
        // The other connection: the first one, if it lived on, would lock again by itself.
        let other = PgPool::connect(&url).await.expect("connect test db");
        let mut again = None;
        for _ in 0..50 {
            again = ClaimLock::try_acquire(&other, provider).await;
            if again.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        again.expect("free without its connection").release().await;
    }

    /// Two replicas judging the same credential at once: one takes the lock,
    /// the other skips; once the first has written its audit row, the recent-
    /// claim gate and the per-credit gate both refuse a second spend.
    #[tokio::test]
    async fn one_credit_is_spent_once_across_replicas() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("one_credit_is_spent_once_across_replicas")
        else {
            return;
        };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let provider = fixture(&pool).await;

        assert!(!recently_redeemed(&pool, provider, COOLDOWN_SECS).await);
        assert!(!already_claimed(&pool, provider, "credit-1").await);

        let first = ClaimLock::try_acquire(&pool, provider).await.expect("first replica locks");
        assert!(
            ClaimLock::try_acquire(&pool, provider).await.is_none(),
            "second replica must skip while the first holds the lock"
        );
        let other = Uuid::new_v4();
        let unrelated =
            ClaimLock::try_acquire(&pool, other).await.expect("another credential is independent");
        unrelated.release().await;

        sqlx::query(
            "INSERT INTO account_limit_resets (provider_id, idempotency_key, credit_id, outcome) \
             VALUES ($1, $2, 'credit-1', 'reset')",
        )
        .bind(provider)
        .bind(Uuid::new_v4().to_string())
        .execute(&pool)
        .await
        .unwrap();
        first.release().await;

        let again =
            ClaimLock::try_acquire(&pool, provider).await.expect("lock is free after release");
        assert!(recently_redeemed(&pool, provider, COOLDOWN_SECS).await);
        assert!(already_claimed(&pool, provider, "credit-1").await);
        assert!(!already_claimed(&pool, provider, "credit-2").await);
        again.release().await;

        sqlx::query("DELETE FROM account_providers WHERE id = $1")
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
    }

    /// The usage endpoint fails, and another server spent a reset meanwhile: the figures from
    /// before it would spend the next one.
    #[tokio::test]
    async fn old_figures_spend_nothing() {
        let Some(url) = cctui_server_kernel::test_support::db_url("old_figures_spend_nothing")
        else {
            return;
        };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        // Without a login every read of its usage fails.
        let provider = fixture(&pool).await;
        sqlx::query("UPDATE account_providers SET provider = 'anthropic' WHERE id = $1")
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
        let host = crate::test_host::Host::new(pool.clone());
        let read = |mins| crate::gateway::usage::CachedUsage {
            fetched_at: std::time::Instant::now()
                .checked_sub(std::time::Duration::from_mins(mins))
                .unwrap(),
            usage: Some(json!({ "week": mins })),
        };
        let cache = crate::gateway::usage::UsageContext::usage_cache(&host);
        for (mins, counts) in [(0, true), (4, true), (6, false), (16, false)] {
            cache.insert(provider, read(mins));
            let usage = recent_usage(&host, provider).await;
            assert_eq!(usage, counts.then(|| json!({ "week": mins })), "{mins} minutes old");
        }
        cache.remove(&provider);
        assert_eq!(recent_usage(&host, provider).await, None);
        assert!(FIGURES_MAX_AGE.as_secs() < COOLDOWN_SECS.unsigned_abs());
        sqlx::query("DELETE FROM account_providers WHERE id = $1")
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn sweep_query_selects_only_enabled_first_party_rows() {
        let Some(url) = cctui_server_kernel::test_support::db_url(
            "sweep_query_selects_only_enabled_first_party_rows",
        ) else {
            return;
        };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let enabled = fixture(&pool).await;
        let off = fixture(&pool).await;
        sqlx::query("UPDATE account_providers SET provider_settings = $2 WHERE id = $1")
            .bind(off)
            .bind(json!({ SETTINGS_KEY: { "enabled": false } }))
            .execute(&pool)
            .await
            .unwrap();
        let rows: Vec<Candidate> = sqlx::query_as(
            "SELECT p.id, p.provider, a.name AS account_name, p.provider_settings \
             FROM account_providers p JOIN accounts a ON a.id = p.account_id \
             WHERE p.provider IN ('openai', 'anthropic') \
               AND (p.provider_settings -> $1 ->> 'enabled') = 'true' AND p.id IN ($2, $3)",
        )
        .bind(SETTINGS_KEY)
        .bind(enabled)
        .bind(off)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![enabled]);
        assert!(Policy::from_provider_settings(rows[0].provider_settings.as_ref()).enabled);
        for id in [enabled, off] {
            sqlx::query("DELETE FROM account_providers WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
