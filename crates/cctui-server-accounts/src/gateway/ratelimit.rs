//! Per-provider gateway rate limiting, shared by every server replica.
//!
//! Pay-per-token providers hand out an account-wide RPM/TPM tier that every
//! concurrent session shares; left unchecked, parallel dispatch starves the tier
//! or blows through it. The gateway proxies every request, so it is the natural
//! throttle point. Limits are an editable per-provider setting, default OFF (both
//! `None` ⇒ no limiting, and no database work).
//!
//! The budget is one fixed-minute counter row per provider in
//! `gateway_rate_budget`, so the configured limit is the aggregate across
//! replicas. Admission is a single guarded upsert: the request is counted only
//! when the window still has room, and Postgres serialises concurrent admits on
//! the row. A fixed window can admit up to twice the limit across a minute
//! boundary; the provider's own limiter absorbs that.
//!
//! Requests count on admission; tokens count in the window their response lands
//! in, so TPM trails responses still streaming.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

pub use cctui_proto::api::gateway::RateLimits;

const ADMIT: &str = "\
WITH clock AS (SELECT COALESCE($4::timestamptz, now()) AS at), \
bumped AS ( \
    INSERT INTO gateway_rate_budget AS b (provider_id, window_start, requests, tokens) \
    SELECT $1, date_trunc('minute', at), 1, 0 FROM clock \
    ON CONFLICT (provider_id) DO UPDATE SET \
        window_start = GREATEST(b.window_start, EXCLUDED.window_start), \
        requests = CASE WHEN b.window_start < EXCLUDED.window_start THEN 1 \
                        ELSE b.requests + 1 END, \
        tokens = CASE WHEN b.window_start < EXCLUDED.window_start THEN 0 ELSE b.tokens END \
    WHERE b.window_start < EXCLUDED.window_start \
       OR (($2::int IS NULL OR b.requests < $2) AND ($3::bigint IS NULL OR b.tokens < $3)) \
    RETURNING 1) \
SELECT EXISTS (SELECT 1 FROM bumped), \
       ceil(extract(epoch FROM date_trunc('minute', at) + interval '1 minute' - at))::bigint \
FROM clock";

const RECORD_TOKENS: &str = "\
WITH clock AS (SELECT COALESCE($3::timestamptz, now()) AS at) \
INSERT INTO gateway_rate_budget AS b (provider_id, window_start, requests, tokens) \
SELECT $1, date_trunc('minute', at), 0, $2 FROM clock \
ON CONFLICT (provider_id) DO UPDATE SET \
    window_start = GREATEST(b.window_start, EXCLUDED.window_start), \
    requests = CASE WHEN b.window_start < EXCLUDED.window_start THEN 0 ELSE b.requests END, \
    tokens = CASE WHEN b.window_start < EXCLUDED.window_start THEN EXCLUDED.tokens \
                  ELSE b.tokens + EXCLUDED.tokens END";

/// Decide whether a request is admitted, counting it when it is.
///
/// Returns `Err(retry_after_secs)` (≥ 1, the seconds left in the current
/// minute) when the window is already at either limit. A limit left `None`
/// never blocks. A database error admits: the limiter protects a provider
/// tier, and refusing every request during a database blip would be worse.
pub async fn admit(pool: &PgPool, provider: Uuid, limits: &RateLimits) -> Result<(), i64> {
    admit_at(pool, provider, limits, None).await
}

async fn admit_at(
    pool: &PgPool,
    provider: Uuid,
    limits: &RateLimits,
    at: Option<DateTime<Utc>>,
) -> Result<(), i64> {
    let rpm = limits.rpm.map(|n| i32::try_from(n).unwrap_or(i32::MAX));
    let tpm = limits.tpm.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
    let row: Result<(bool, i64), _> =
        sqlx::query_as(ADMIT).bind(provider).bind(rpm).bind(tpm).bind(at).fetch_one(pool).await;
    match row {
        Ok((true, _)) => Ok(()),
        Ok((false, retry_after)) => Err(retry_after.max(1)),
        Err(e) => {
            tracing::warn!(%provider, error = %e, "gateway rate budget unavailable; admitting");
            Ok(())
        }
    }
}

/// Add a response's token count to the provider's current window, so the next
/// [`admit`] gates TPM on the running total. No-op for a zero count.
pub async fn record_tokens(pool: &PgPool, provider: Uuid, tokens: u64) {
    record_tokens_at(pool, provider, tokens, None).await;
}

async fn record_tokens_at(pool: &PgPool, provider: Uuid, tokens: u64, at: Option<DateTime<Utc>>) {
    if tokens == 0 {
        return;
    }
    let tokens = i64::try_from(tokens).unwrap_or(i64::MAX);
    if let Err(e) =
        sqlx::query(RECORD_TOKENS).bind(provider).bind(tokens).bind(at).execute(pool).await
    {
        tracing::warn!(%provider, error = %e, "gateway rate budget: token count lost");
    }
}

#[cfg(test)]
mod tests {
    use super::{RateLimits, admit_at, record_tokens_at};
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use sqlx::PgPool;
    use uuid::Uuid;

    #[test]
    fn from_json_reads_positive_rpm_tpm_and_treats_zero_as_unset() {
        let full = RateLimits::from_json(Some(&serde_json::json!({ "rpm": 30, "tpm": 90_000 })));
        assert_eq!(full, RateLimits { rpm: Some(30), tpm: Some(90_000) });
        assert!(!full.is_unset());

        // Absent, zero, and null all leave the dimension unlimited.
        assert_eq!(RateLimits::from_json(None), RateLimits::default());
        assert!(RateLimits::from_json(None).is_unset());
        let zeroed = RateLimits::from_json(Some(&serde_json::json!({ "rpm": 0, "tpm": 0 })));
        assert!(zeroed.is_unset());
        let partial = RateLimits::from_json(Some(&serde_json::json!({ "rpm": 5 })));
        assert_eq!(partial, RateLimits { rpm: Some(5), tpm: None });
    }

    /// Two pools stand in for two server replicas: they share nothing but the
    /// database.
    async fn replicas(test: &str) -> Option<(PgPool, PgPool, Uuid)> {
        let url = cctui_server_kernel::test_support::db_url(test)?;
        let connect = || async {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db")
        };
        let (a, b) = (connect().await, connect().await);
        let (uid, acct, provider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("rate-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&a)
            .await
            .expect("seed user");
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
            .bind(acct)
            .bind(uid)
            .bind(format!("rate-{uid}"))
            .execute(&a)
            .await
            .expect("seed account");
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'fireworks', 'x', $3)",
        )
        .bind(provider)
        .bind(uid)
        .bind(acct)
        .execute(&a)
        .await
        .expect("seed provider");
        Some((a, b, provider))
    }

    fn minute_mark() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).unwrap()
    }

    #[tokio::test]
    async fn two_replicas_share_one_rpm_budget_and_it_frees_next_minute() {
        let Some((a, b, provider)) =
            replicas("two_replicas_share_one_rpm_budget_and_it_frees_next_minute").await
        else {
            return;
        };
        let limits = RateLimits { rpm: Some(3), tpm: None };
        let t0 = minute_mark() + Duration::seconds(15);
        let mut admitted = 0;
        for i in 0..6 {
            let replica = if i % 2 == 0 { &a } else { &b };
            if admit_at(replica, provider, &limits, Some(t0)).await.is_ok() {
                admitted += 1;
            }
        }
        assert_eq!(admitted, 3, "the limit is the aggregate across replicas, not per replica");
        let retry = admit_at(&b, provider, &limits, Some(t0)).await.expect_err("window is full");
        assert_eq!(retry, 45, "Retry-After counts down to the next minute");

        let next = minute_mark() + Duration::seconds(60);
        assert!(admit_at(&a, provider, &limits, Some(next)).await.is_ok(), "a new minute frees");
    }

    #[tokio::test]
    async fn concurrent_admits_on_two_replicas_never_exceed_the_limit() {
        let Some((a, b, provider)) =
            replicas("concurrent_admits_on_two_replicas_never_exceed_the_limit").await
        else {
            return;
        };
        let limits = RateLimits { rpm: Some(5), tpm: None };
        let at = Some(minute_mark());
        let attempts = (0..20).map(|i| {
            let pool = if i % 2 == 0 { a.clone() } else { b.clone() };
            async move { admit_at(&pool, provider, &limits, at).await.is_ok() }
        });
        let admitted = futures_util::future::join_all(attempts).await;
        assert_eq!(admitted.iter().filter(|ok| **ok).count(), 5);
    }

    #[tokio::test]
    async fn tokens_landed_on_one_replica_gate_tpm_on_the_other() {
        let Some((a, b, provider)) =
            replicas("tokens_landed_on_one_replica_gate_tpm_on_the_other").await
        else {
            return;
        };
        let limits = RateLimits { rpm: None, tpm: Some(1_000) };
        let t0 = minute_mark() + Duration::seconds(5);
        assert!(admit_at(&a, provider, &limits, Some(t0)).await.is_ok());
        record_tokens_at(&a, provider, 600, Some(t0)).await;
        assert!(admit_at(&b, provider, &limits, Some(t0)).await.is_ok(), "600 < 1000");
        record_tokens_at(&b, provider, 400, Some(t0)).await;
        assert!(
            admit_at(&a, provider, &limits, Some(t0)).await.is_err(),
            "both replicas' tokens add up to the limit"
        );

        let next = minute_mark() + Duration::seconds(61);
        assert!(admit_at(&b, provider, &limits, Some(next)).await.is_ok(), "tokens reset");
    }
}
