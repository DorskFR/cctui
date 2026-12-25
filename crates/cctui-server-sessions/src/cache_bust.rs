//! Per-turn prompt-cache loss.
//!
//! `cache_read_input_tokens` is the exact length of the prefix Anthropic
//! matched, so a turn that should have matched its predecessor's whole context
//! and did not paid to re-write it at the cache-write rate. Parent and subagent
//! turns share a session id, so the predecessor is the previous turn of the same
//! *stream*, found by context size rather than by timestamp.

use chrono::{DateTime, Duration, Utc};

/// A turn's cache read must reach this fraction of the previous turn's context
/// to count as a hit. Well below 1.0: a turn legitimately adds its own tokens
/// above the cached prefix, and Anthropic rounds to block boundaries.
const HIT_FRACTION: f64 = 0.5;

/// How far a stream's context may exceed the incoming turn's and still be
/// considered its predecessor. Contexts grow, but compaction and a dropped
/// system-reminder can shrink one slightly.
const LINEAGE_SLACK: f64 = 1.25;

/// Anthropic bills a write to the five-minute cache at 1.25x the base input
/// rate, and one to the one-hour cache at twice that rate.
const CACHE_WRITE_MULTIPLIER: f64 = 1.25;
const ONE_HOUR_WRITE_MULTIPLIER: f64 = 2.0;

/// Beyond this gap the 1h cache TTL has expired and a miss is expected.
#[must_use]
pub const fn ttl_window() -> Duration {
    Duration::hours(1)
}

#[derive(Debug, Clone)]
pub struct Turn {
    pub message_id: String,
    pub model: Option<String>,
    pub input: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub created_at: DateTime<Utc>,
    /// Set only on Fireworks turns, from when the gateway still reshaped their
    /// bodies; it now forwards every body verbatim and records `false`.
    pub gateway_rewrote_body: bool,
    /// Written to the one-hour cache: see [`one_hour_cache`].
    pub one_hour_cache: bool,
}

/// Whether a session's Claude turns go to the one-hour cache. `short`: its
/// account turned that cache off.
#[must_use]
pub fn one_hour_cache(adapter_id: Option<&str>, model: Option<&str>, short: bool) -> bool {
    let ttl = crate::keepalive::ttl_secs(adapter_id, model, short);
    model.is_some_and(|m| m.to_lowercase().contains("claude"))
        && i64::from(ttl) >= ttl_window().num_seconds()
}

/// The harness of a session, and whether its account turned the one-hour cache
/// off, for [`one_hour_cache`].
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn cache_facts(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> sqlx::Result<(Option<String>, bool)> {
    let facts: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT s.adapter_id, \
                EXISTS (SELECT 1 FROM session_short_cache sc WHERE sc.session_id = s.id) \
         FROM sessions s WHERE s.id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(facts.unwrap_or_default())
}

impl Turn {
    /// Served by Fireworks, whose prompt cache is best-effort: a miss there is
    /// the provider's, not ours. Fireworks model ids are `accounts/<owner>/…`.
    fn provider_cached(&self) -> bool {
        self.gateway_rewrote_body
            || self.model.as_deref().is_some_and(|m| m.starts_with("accounts/"))
    }

    /// Full context this turn carried: what its successor should be able to read
    /// back out of the cache.
    fn context(&self) -> i64 {
        self.input.max(0) + self.cache_read.max(0) + self.cache_creation.max(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bust {
    pub lost_tokens: u64,
    pub lost_usd: f64,
    pub reason: Reason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    TtlExpired,
    ProviderMiss,
    Unknown,
}

impl Reason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TtlExpired => "ttl_expired",
            Self::ProviderMiss => "provider_miss",
            Self::Unknown => "unknown",
        }
    }
}

/// USD wasted re-writing `lost` tokens that should have been read from cache.
#[must_use]
pub fn lost_usd(
    catalog: Option<&serde_json::Value>,
    model: Option<&str>,
    lost: u64,
    one_hour: bool,
) -> f64 {
    let Some(price) = model.and_then(|m| crate::cost::price_for_model(catalog, m)) else {
        return 0.0;
    };
    let write = if one_hour { ONE_HOUR_WRITE_MULTIPLIER } else { CACHE_WRITE_MULTIPLIER };
    let delta = price.input.mul_add(write, -price.cached_input);
    (lost as f64 * delta.max(0.0)) / 1_000_000.0
}

/// Whether `turn` lost a cache it should have hit, given its stream predecessor.
fn judge(prev: &Turn, turn: &Turn) -> Option<(u64, Reason)> {
    let expected = prev.context();
    if expected <= 0 {
        return None;
    }
    let threshold = expected as f64 * HIT_FRACTION;
    if turn.cache_read.max(0) as f64 >= threshold {
        return None;
    }
    let lost = u64::try_from(expected - turn.cache_read.max(0)).unwrap_or(0);
    let reason = if turn.created_at - prev.created_at > ttl_window() {
        Reason::TtlExpired
    } else if turn.provider_cached() {
        Reason::ProviderMiss
    } else {
        Reason::Unknown
    };
    Some((lost, reason))
}

/// The stream `turn` continues: the stream whose head carries the closest
/// context at or below this turn's own, within [`LINEAGE_SLACK`].
///
/// A bust keeps the context roughly constant (the tokens move from `cache_read`
/// into `cache_creation`), so context size separates an interleaved parent and
/// subagent even when one of them just lost its cache.
fn pick_stream(heads: &[usize], turns: &[Turn], i: usize) -> Option<usize> {
    let ceiling = turns[i].context() as f64 * LINEAGE_SLACK;
    heads
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, h)| turns[h].context() as f64 <= ceiling)
        .max_by(|&(_, a), &(_, b)| turns[a].context().cmp(&turns[b].context()).then(a.cmp(&b)))
        .map(|(slot, _)| slot)
}

/// Bust verdicts keyed by `message_id`. `turns` need not be sorted.
#[must_use]
pub fn compute(
    turns: &[Turn],
    catalog: Option<&serde_json::Value>,
) -> std::collections::HashMap<String, Bust> {
    let mut order: Vec<usize> = (0..turns.len()).collect();
    order.sort_by(|&a, &b| {
        turns[a]
            .created_at
            .cmp(&turns[b].created_at)
            .then_with(|| turns[a].message_id.cmp(&turns[b].message_id))
    });

    let mut heads: Vec<usize> = Vec::new();
    let mut out = std::collections::HashMap::new();
    for i in order {
        let Some(slot) = pick_stream(&heads, turns, i) else {
            heads.push(i);
            continue;
        };
        if let Some((lost, reason)) = judge(&turns[heads[slot]], &turns[i]) {
            out.insert(
                turns[i].message_id.clone(),
                Bust {
                    lost_tokens: lost,
                    lost_usd: lost_usd(
                        catalog,
                        turns[i].model.as_deref(),
                        lost,
                        turns[i].one_hour_cache,
                    ),
                    reason,
                },
            );
        }
        heads[slot] = i;
    }
    out
}

/// How many recent rows to reconstruct the session's streams from when judging
/// a turn that has not been persisted yet.
const LIVE_LOOKBACK: i64 = 40;

/// Judge a just-completed turn against the session's recent history. `turn` is
/// not yet in `session_token_usage`, so it is appended to what is.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn judge_latest(pool: &sqlx::PgPool, session_id: &str, mut turn: Turn) -> Option<Bust> {
    type Row = (String, Option<String>, i64, i64, i64, bool, DateTime<Utc>);
    turn.message_id = format!("live-{}", uuid::Uuid::new_v4().simple());
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT message_id, model, input_tokens, cache_read_tokens, cache_creation_tokens, \
                gateway_rewrote_body, created_at \
         FROM session_token_usage WHERE session_id = $1 \
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(session_id)
    .bind(LIVE_LOOKBACK)
    .fetch_all(pool)
    .await
    .ok()?;
    if rows.is_empty() {
        return None;
    }
    let key = turn.message_id.clone();
    let mut turns: Vec<Turn> = rows
        .into_iter()
        .map(|(message_id, model, input, cache_read, cache_creation, rewrote, at)| Turn {
            message_id,
            model,
            input,
            cache_read,
            cache_creation,
            created_at: at,
            gateway_rewrote_body: rewrote,
            // Judged without a catalog: no price is worked out.
            one_hour_cache: false,
        })
        .collect();
    turns.push(turn);
    compute(&turns, None).remove(&key)
}

/// `cache bust: read X of expected Y (reason)` for a trace's status message.
#[must_use]
pub fn status_message(cache_read: i64, bust: &Bust) -> String {
    let read = cache_read.max(0);
    let expected = u64::try_from(read).unwrap_or(0) + bust.lost_tokens;
    let reason = bust.reason.as_str();
    format!("cache bust: read {read} of expected {expected} ({reason})")
}

/// Langfuse `(level, statusMessage)` for a just-completed gateway call, so a
/// bust reads red in the trace view. `(None, None)` when nothing was lost.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn trace_annotation(
    pool: &sqlx::PgPool,
    session_id: Option<&str>,
    model: Option<&str>,
    usage: Option<&serde_json::Value>,
) -> (Option<&'static str>, Option<String>) {
    let (Some(session_id), Some(usage)) = (session_id, usage) else { return (None, None) };
    let field = |key: &str| {
        i64::try_from(usage.get(key).and_then(serde_json::Value::as_u64).unwrap_or(0))
            .unwrap_or(i64::MAX)
    };
    let cache_read = field("cache_read_input_tokens");
    let turn = Turn {
        message_id: String::new(),
        model: model.map(str::to_owned),
        input: field("input"),
        cache_read,
        cache_creation: field("cache_creation_input_tokens"),
        created_at: Utc::now(),
        gateway_rewrote_body: false,
        one_hour_cache: false,
    };
    judge_latest(pool, session_id, turn)
        .await
        .map_or((None, None), |bust| (Some("WARNING"), Some(status_message(cache_read, &bust))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(mins: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 20, 6, 0, 0).unwrap() + Duration::minutes(mins)
    }

    fn turn(id: &str, input: i64, cr: i64, cc: i64, mins: i64) -> Turn {
        Turn {
            message_id: id.into(),
            model: Some("claude-opus-5".into()),
            input,
            cache_read: cr,
            cache_creation: cc,
            created_at: at(mins),
            gateway_rewrote_body: false,
            one_hour_cache: false,
        }
    }

    fn catalog() -> serde_json::Value {
        serde_json::json!([{
            "model": "claude-opus-5",
            "price_input_per_mtok": 15.0,
            "price_cached_input_per_mtok": 1.5,
            "price_output_per_mtok": 75.0,
        }])
    }

    #[test]
    fn a_clean_stream_busts_nothing() {
        let turns = [turn("a", 266, 200_968, 266, 0), turn("b", 300, 201_234, 1154, 2)];
        assert!(compute(&turns, None).is_empty());
    }

    /// The production signature: `cache_read` pinned at tools+system while the
    /// rest of the context is re-written.
    #[test]
    fn a_collapsed_cache_read_is_a_bust() {
        let turns = [turn("a", 266, 200_968, 266, 0), turn("bust", 100, 28_977, 172_992, 2)];
        let busts = compute(&turns, Some(&catalog()));
        let b = busts.get("bust").expect("bust detected");
        assert_eq!(b.reason, Reason::Unknown);
        assert_eq!(b.lost_tokens, 201_500 - 28_977);
        // 15 * 1.25 - 1.5 = 17.25 per mtok.
        assert!((b.lost_usd - (172_523.0 * 17.25 / 1_000_000.0)).abs() < 1e-9);
        assert!(!busts.contains_key("a"));
    }

    #[test]
    fn a_lost_one_hour_cache_costs_twice_the_input_rate() {
        let mut bust = turn("bust", 100, 28_977, 172_992, 2);
        bust.one_hour_cache = true;
        let busts = compute(&[turn("a", 266, 200_968, 266, 0), bust], Some(&catalog()));
        // 15 * 2 - 1.5 = 28.50 per mtok.
        assert!((busts["bust"].lost_usd - (172_523.0 * 28.5 / 1_000_000.0)).abs() < 1e-9);
    }

    #[test]
    fn only_claude_code_on_a_claude_model_writes_the_one_hour_cache() {
        let (cc, claude) = (Some("claude-code"), Some("claude-opus-5"));
        assert!(one_hour_cache(cc, claude, false));
        assert!(!one_hour_cache(cc, claude, true), "the account turned it off");
        assert!(!one_hour_cache(Some("opencode"), claude, false));
        assert!(!one_hour_cache(None, claude, false));
        assert!(!one_hour_cache(cc, Some("accounts/fireworks/models/kimi-k3"), false));
        assert!(!one_hour_cache(Some("codex"), Some("gpt-5.6-sol"), false));
    }

    #[test]
    fn a_long_gap_is_ttl_expiry_not_a_gateway_fault() {
        let turns = [turn("a", 266, 200_968, 266, 0), turn("b", 100, 0, 201_000, 75)];
        assert_eq!(compute(&turns, None)["b"].reason, Reason::TtlExpired);
    }

    fn fireworks(id: &str, input: i64, cr: i64, mins: i64) -> Turn {
        Turn {
            model: Some("accounts/fireworks/models/kimi-k3".into()),
            ..turn(id, input, cr, 0, mins)
        }
    }

    #[test]
    fn a_fireworks_miss_is_the_providers() {
        let turns = [fireworks("a", 500, 40_000, 0), fireworks("miss", 40_600, 0, 2)];
        let b = &compute(&turns, None)["miss"];
        assert_eq!(b.reason, Reason::ProviderMiss);
        assert_eq!(b.lost_tokens, 40_500);
    }

    #[test]
    fn a_fireworks_hit_is_no_bust() {
        let turns = [fireworks("a", 500, 40_000, 0), fireworks("hit", 600, 40_500, 2)];
        assert!(compute(&turns, None).is_empty());
    }

    /// Rows written while the gateway still reshaped Fireworks bodies carry the
    /// flag; the reshape was identical every turn, so the miss was the provider's.
    #[test]
    fn a_historically_rewritten_turn_is_a_provider_miss() {
        let mut miss = turn("miss", 100, 28_977, 172_992, 2);
        miss.gateway_rewrote_body = true;
        let turns = [turn("a", 266, 200_968, 266, 0), miss];
        assert_eq!(compute(&turns, None)["miss"].reason, Reason::ProviderMiss);
    }

    #[test]
    fn a_long_gap_outranks_a_historical_rewrite() {
        let mut late = turn("late", 100, 0, 201_000, 75);
        late.gateway_rewrote_body = true;
        let turns = [turn("a", 266, 200_968, 266, 0), late];
        assert_eq!(compute(&turns, None)["late"].reason, Reason::TtlExpired);
    }

    #[test]
    fn a_long_gap_outranks_the_provider() {
        let turns = [fireworks("a", 500, 40_000, 0), fireworks("late", 40_600, 0, 75)];
        assert_eq!(compute(&turns, None)["late"].reason, Reason::TtlExpired);
    }

    #[test]
    fn an_anthropic_miss_stays_unknown() {
        let turns = [turn("a", 266, 200_968, 266, 0), turn("bust", 100, 28_977, 172_992, 2)];
        assert_eq!(compute(&turns, None)["bust"].reason, Reason::Unknown);
    }

    /// A subagent's small turns interleave with the parent's large ones under
    /// one session id. Judging each against the row before it by time would
    /// call every switch a bust; each must be judged against its own stream.
    #[test]
    fn interleaved_parent_and_subagent_are_judged_separately() {
        let turns = [
            turn("p1", 266, 150_000, 500, 0),
            turn("s1", 200, 8_000, 300, 1),
            turn("p2", 300, 150_766, 400, 2),
            turn("s2", 150, 8_500, 200, 3),
            turn("p3", 300, 151_466, 400, 4),
        ];
        assert!(compute(&turns, None).is_empty(), "no stream lost its cache");
    }

    #[test]
    fn a_subagent_bust_is_attributed_to_the_subagent_turn() {
        let turns = [
            turn("p1", 266, 150_000, 500, 0),
            turn("s1", 200, 8_000, 300, 1),
            turn("p2", 300, 150_766, 400, 2),
            turn("s2", 150, 100, 8_400, 3),
        ];
        let busts = compute(&turns, None);
        assert_eq!(busts.len(), 1);
        assert!(busts.contains_key("s2"));
    }

    #[test]
    fn a_stream_opening_turn_has_no_predecessor_to_lose() {
        let turns = [turn("first", 20_000, 0, 20_000, 0)];
        assert!(compute(&turns, None).is_empty());
    }

    #[test]
    fn an_unpriced_model_still_reports_lost_tokens() {
        let turns = [turn("a", 266, 200_968, 266, 0), turn("bust", 100, 28_977, 172_992, 2)];
        let b = &compute(&turns, None)["bust"];
        assert!(b.lost_tokens > 0);
        assert!(b.lost_usd.abs() < f64::EPSILON);
    }

    #[test]
    fn unsorted_input_is_ordered_before_judging() {
        let forward = [turn("a", 266, 200_968, 266, 0), turn("bust", 100, 28_977, 172_992, 2)];
        let reversed = [forward[1].clone(), forward[0].clone()];
        assert_eq!(compute(&forward, None), compute(&reversed, None));
    }

    #[test]
    fn reason_labels_match_the_api_contract() {
        assert_eq!(Reason::TtlExpired.as_str(), "ttl_expired");
        assert_eq!(Reason::ProviderMiss.as_str(), "provider_miss");
        assert_eq!(Reason::Unknown.as_str(), "unknown");
    }
}
