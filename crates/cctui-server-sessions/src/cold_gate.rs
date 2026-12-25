//! Whether a session's prompt cache has expired: a message would then make it
//! write its whole context again.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

/// A delivery takes this long; the cache may be gone when it lands.
const MARGIN_SECS: i64 = 60;
/// The owner's setting: hold messages at all. Off unless it is `true`.
pub const HOLD_KEY: &str = "coldHold";
/// The owner's setting: smaller contexts are never held.
pub const MIN_TOKENS_KEY: &str = "coldHoldMinTokens";
pub const DEFAULT_MIN_TOKENS: i64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cold {
    pub idle_secs: i64,
    pub ttl_secs: i64,
    /// What the next turn writes again.
    pub est_tokens: i64,
    /// 0 when the model has no price.
    pub est_usd: f64,
}

/// SQL: the account of session `s` turned the one-hour prompt cache off, and
/// its owner holds cold messages: without that, follow-ups reckon with an hour.
macro_rules! short_cache_sql {
    () => {
        "EXISTS (SELECT 1 FROM session_short_cache sc \
           JOIN user_settings cs ON cs.user_id = s.user_id \
          WHERE sc.session_id = s.id AND cs.data->'coldHold' = 'true'::jsonb)"
    };
}
pub(crate) use short_cache_sql;

#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Signals {
    pub adapter_id: Option<String>,
    pub model: Option<String>,
    pub short_cache: bool,
    pub tempo: Option<String>,
    pub agent_state: Option<String>,
    pub last_turn_at: Option<DateTime<Utc>>,
    pub context_tokens: Option<i64>,
    pub catalog: Option<Value>,
    pub settings: Option<Value>,
}

const SIGNALS_SQL: &str = concat!(
    "SELECT s.adapter_id, s.model, ",
    short_cache_sql!(),
    " AS short_cache, s.tempo, s.agent_state, t.created_at AS last_turn_at, t.context_tokens, \
      (SELECT ap.models FROM session_tokens st JOIN account_providers ap ON ap.id = st.account_id \
        WHERE st.session_id = s.id ORDER BY (st.revoked_at IS NULL) DESC, st.created_at DESC \
        LIMIT 1) AS catalog, \
      us.data AS settings \
     FROM sessions s \
     LEFT JOIN user_settings us ON us.user_id = s.user_id \
     LEFT JOIN LATERAL ( \
         SELECT u.created_at, u.input_tokens + u.cache_read_tokens + u.cache_creation_tokens \
                AS context_tokens \
           FROM session_token_usage u WHERE u.session_id = s.id \
          ORDER BY u.created_at DESC LIMIT 1) t ON true \
     WHERE s.id = $1 AND s.status NOT IN ('archived', 'ended', 'failed')"
);

fn holds(settings: Option<&Value>) -> bool {
    settings.and_then(|data| data.get(HOLD_KEY)).and_then(Value::as_bool).unwrap_or(false)
}

fn min_tokens(settings: Option<&Value>) -> i64 {
    settings
        .and_then(|data| data.get(MIN_TOKENS_KEY))
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(DEFAULT_MIN_TOKENS)
}

/// `None`: the owner holds nothing, or the session is warm, in the middle of a
/// turn, or too small to matter. One without a turn has nothing cached to lose.
#[must_use]
pub fn judge(s: &Signals, now: DateTime<Utc>) -> Option<Cold> {
    if !holds(s.settings.as_ref()) {
        return None;
    }
    let running = s.tempo.as_deref() == Some("active")
        || (s.tempo.is_none() && matches!(s.agent_state.as_deref(), Some("working" | "running")));
    if running {
        return None;
    }
    let ttl_secs = i64::from(crate::keepalive::ttl_secs(
        s.adapter_id.as_deref(),
        s.model.as_deref(),
        s.short_cache,
    ));
    let idle = now - s.last_turn_at?;
    if idle < Duration::seconds(ttl_secs - MARGIN_SECS) {
        return None;
    }
    let est_tokens = s.context_tokens.unwrap_or(0).max(0);
    if est_tokens < min_tokens(s.settings.as_ref()) {
        return None;
    }
    let lost = u64::try_from(est_tokens).unwrap_or(0);
    let model = s.model.as_deref();
    let one_hour = crate::cache_bust::one_hour_cache(s.adapter_id.as_deref(), model, s.short_cache);
    Some(Cold {
        idle_secs: idle.num_seconds(),
        ttl_secs,
        est_tokens,
        est_usd: crate::cache_bust::lost_usd(s.catalog.as_ref(), model, lost, one_hour),
    })
}

pub async fn check(pool: &PgPool, session_id: &str) -> sqlx::Result<Option<Cold>> {
    let signals: Option<Signals> =
        sqlx::query_as(SIGNALS_SQL).bind(session_id).fetch_optional(pool).await?;
    Ok(signals.and_then(|s| judge(&s, Utc::now())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle(minutes: i64, now: DateTime<Utc>) -> Signals {
        Signals {
            adapter_id: Some("claude-code".into()),
            last_turn_at: Some(now - Duration::minutes(minutes)),
            context_tokens: Some(331_000),
            settings: Some(serde_json::json!({ HOLD_KEY: true })),
            ..Signals::default()
        }
    }

    #[test]
    fn a_session_is_cold_past_the_time_its_provider_keeps_the_cache() {
        let now = Utc::now();
        assert!(judge(&idle(58, now), now).is_none());
        assert!(judge(&idle(59, now), now).is_some(), "a delivery takes a minute");
        let short = Signals { short_cache: true, ..idle(10, now) };
        assert!(judge(&short, now).is_some(), "the account keeps it for five minutes");
        assert!(judge(&idle(10, now), now).is_none());
        let codex = Signals { adapter_id: Some("codex".into()), ..idle(20, now) };
        assert!(judge(&codex, now).is_some());
        let new = Signals { model: Some("gpt-5.6-sol".into()), ..codex };
        assert!(judge(&new, now).is_none(), "half an hour");
        let other = Signals { adapter_id: Some("opencode".into()), ..new };
        assert!(judge(&other, now).is_none(), "the model decides, not the harness");
    }

    #[test]
    fn the_price_is_that_of_the_cache_the_account_writes() {
        let now = Utc::now();
        let hour = Signals {
            model: Some("claude-opus-5".into()),
            catalog: Some(serde_json::json!([{
                "model": "claude-opus-5",
                "price_input_per_mtok": 15.0,
                "price_cached_input_per_mtok": 1.5,
            }])),
            ..idle(90, now)
        };
        let usd = |s: &Signals| judge(s, now).unwrap().est_usd;
        assert!((usd(&hour) - (331_000.0 * 28.5 / 1_000_000.0)).abs() < 1e-9);
        let short = Signals { short_cache: true, ..hour };
        assert!((usd(&short) - (331_000.0 * 17.25 / 1_000_000.0)).abs() < 1e-9);
    }

    #[test]
    fn a_running_turn_a_first_turn_and_a_small_context_are_never_held() {
        let now = Utc::now();
        let cold = idle(90, now);
        let found = judge(&cold, now).unwrap();
        assert_eq!((found.idle_secs, found.ttl_secs, found.est_tokens), (5400, 3600, 331_000));
        assert!(judge(&Signals { tempo: Some("active".into()), ..cold.clone() }, now).is_none());
        assert!(judge(&Signals { last_turn_at: None, ..cold.clone() }, now).is_none());
        let small = Signals { context_tokens: Some(19_999), ..cold };
        assert!(judge(&small, now).is_none());
        let all = serde_json::json!({ HOLD_KEY: true, MIN_TOKENS_KEY: 0 });
        let all = Signals { settings: Some(all), ..small };
        assert!(judge(&all, now).is_some(), "the owner's setting decides");
    }

    #[test]
    fn nothing_is_held_until_the_owner_switches_it_on() {
        let now = Utc::now();
        let old = serde_json::json!({ MIN_TOKENS_KEY: 0 });
        let odd = serde_json::json!({ HOLD_KEY: "true" });
        for settings in [None, Some(old), Some(odd)] {
            let cold = Signals { settings, ..idle(600, now) };
            assert!(judge(&cold, now).is_none());
        }
    }
}
