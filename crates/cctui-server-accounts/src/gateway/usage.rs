use super::credentials::{
    Account, current_access_token, forced_refresh_held, hold_forced_refresh,
    refresh_after_rejection, reload_account,
};
use super::{Family, FireworksSettings};
use cctui_proto::api::soft_limit;
pub use cctui_server_kernel::accounts_types::{
    AccountUsageCache, CachedUsage, USAGE_CACHE_TTL, UsageContext, anthropic_reset_status_url,
    anthropic_usage_url, openai_reset_credits_url, openai_usage_url, usage_cache_stale,
};
use cctui_server_kernel::cost::TokenUsage;

use axum::http::StatusCode;
use chrono::Utc;
use uuid::Uuid;

/// Cache before invoking optional reporting, retaining the reading timestamp.
pub fn cache_usage(
    cache: &dashmap::DashMap<Uuid, CachedUsage>,
    id: Uuid,
    usage: Option<serde_json::Value>,
) {
    cache.insert(id, CachedUsage { fetched_at: std::time::Instant::now(), usage });
}

/// The reset programs change on the scale of a grant's lifetime, not a usage
/// window's, so their own cache is much slower than [`USAGE_CACHE_TTL`].
pub const RESET_STATUS_CACHE_TTL: std::time::Duration = std::time::Duration::from_mins(30);

/// The keys [`anthropic_reset_status_url`] answers and the usage poll cannot.
pub const RESET_STATUS_KEYS: [&str; 2] = ["cedar_ember", "juniper_tide"];

#[derive(Clone)]
struct CachedResetStatus {
    fetched_at: std::time::Instant,
    status: Option<serde_json::Value>,
}

fn reset_status_cache() -> &'static dashmap::DashMap<Uuid, CachedResetStatus> {
    static CACHE: std::sync::OnceLock<dashmap::DashMap<Uuid, CachedResetStatus>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(dashmap::DashMap::new)
}

/// Copy the reset-program blocks of a status payload into a usage payload, so
/// `AccountUsage.limit_reset` keeps being derived from one JSON value. A `null`
/// block carries no information and is left out.
pub fn merge_reset_status(usage: &mut serde_json::Value, status: &serde_json::Value) {
    let Some(obj) = usage.as_object_mut() else {
        return;
    };
    for key in RESET_STATUS_KEYS {
        if let Some(v) = status.get(key).filter(|v| !v.is_null()) {
            obj.insert(key.to_owned(), v.clone());
        }
    }
}

/// A status read this soon after a claim was sent may still offer the claimed reset.
const CLAIM_SETTLES_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether a reset was claimed, on any server, since a status that is `age` old was read.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
async fn claimed_since(
    state: &impl UsageContext,
    account_id: Uuid,
    age: std::time::Duration,
) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_limit_resets \
         WHERE provider_id = $1 AND outcome <> 'pending' \
           AND at >= now() - make_interval(secs => $2))",
    )
    .bind(account_id)
    .bind((age + CLAIM_SETTLES_WITHIN).as_secs_f64())
    .fetch_one(state.pool())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(account = %account_id, "looking up claimed resets failed: {e}");
        false
    })
}

/// The account's limit-reset programs, from the per-account cache unless `force`,
/// the entry is older than [`RESET_STATUS_CACHE_TTL`], or a claim came after it.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn reset_status(
    state: &impl UsageContext,
    acct: &Account,
    access_token: &str,
    force: bool,
) -> Option<serde_json::Value> {
    let hit = reset_status_cache().get(&acct.id).map(|hit| hit.clone());
    if !force
        && let Some(hit) = hit
        && hit.fetched_at.elapsed() < RESET_STATUS_CACHE_TTL
        && !claimed_since(state, acct.id, hit.fetched_at.elapsed()).await
    {
        return hit.status;
    }
    let status = fetch_reset_status(state, acct, access_token).await;
    reset_status_cache().insert(
        acct.id,
        CachedResetStatus { fetched_at: std::time::Instant::now(), status: status.clone() },
    );
    status
}

#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
async fn fetch_reset_status(
    state: &impl UsageContext,
    acct: &Account,
    access_token: &str,
) -> Option<serde_json::Value> {
    let resp = state
        .http_client()
        .get(state.anthropic_reset_status_url())
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {access_token}"))
        .header(reqwest::header::USER_AGENT, anthropic_usage_user_agent())
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .await
        .map_err(|e| tracing::warn!(account = %acct.id, "reset status transport error: {e}"))
        .ok()?;
    if !resp.status().is_success() {
        tracing::warn!(account = %acct.id, status = %resp.status(), "reset status fetch rejected");
        return None;
    }
    resp.json().await.ok()
}

/// The Claude Code release the Anthropic `User-Agent` claims. Release builds
/// bake in upstream latest (`scripts/release-build-server.sh`); this is the
/// fallback for builds that did not resolve it.
const CLAUDE_CLI_VERSION: &str = match option_env!("CCTUI_BUILD_CLAUDE_CLI_VERSION") {
    Some(v) => v,
    None => "2.1.286",
};

/// The Claude Code CLI's own `User-Agent`.
///
/// Upstream reads the caller surface from it: any other shape lands in an aggressively rate-limited
/// bucket, and `cedar_ember` answers `ineligible_reason: "surface"` with no grants. A stale version
/// is not eligible either.
fn claude_cli_user_agent(version: &str) -> String {
    format!("claude-cli/{version} (external, cli)")
}

/// `User-Agent` for the usage, reset-status and claim endpoints. Overridable so
/// it can be changed without a code redeploy.
#[must_use]
pub fn anthropic_usage_user_agent() -> String {
    std::env::var("CCTUI_ANTHROPIC_USAGE_USER_AGENT")
        .unwrap_or_else(|_| claude_cli_user_agent(CLAUDE_CLI_VERSION))
}

/// Normalize embedded or standalone reset credits to the shared credit shape.
///
/// Accepts snake or camel case fields and returns `None` if no credit block exists.
pub fn map_reset_credits(body: &serde_json::Value) -> Option<serde_json::Value> {
    let block = body
        .get("rate_limit_reset_credits")
        .or_else(|| body.get("rateLimitResetCredits"))
        .unwrap_or(body);
    let credits = block.get("credits")?.as_array()?;
    let pick = |c: &serde_json::Value, snake: &str, camel: &str| {
        c.get(snake).or_else(|| c.get(camel)).cloned().unwrap_or(serde_json::Value::Null)
    };
    let credits: Vec<_> = credits
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": pick(c, "id", "id"),
                "status": pick(c, "status", "status"),
                "reset_type": pick(c, "reset_type", "resetType"),
                "granted_at": pick(c, "granted_at", "grantedAt"),
                "expires_at": pick(c, "expires_at", "expiresAt"),
                "title": pick(c, "title", "title"),
            })
        })
        .collect();
    let available_count = block
        .get("available_count")
        .or_else(|| block.get("availableCount"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| {
            credits
                .iter()
                .filter(|c| {
                    c.get("status").and_then(serde_json::Value::as_str) == Some("available")
                })
                .count()
                .try_into()
                .unwrap_or(i64::MAX)
        });
    Some(serde_json::json!({ "available_count": available_count, "credits": credits }))
}

/// Map the `ChatGPT` `wham/usage` body to our provider-agnostic `{five_hour, seven_day}` usage
/// shape, plus `reset_credits` when the body embeds them.
///
/// `primary_window` is the 5h window, `secondary_window` the 7d one; `used_percent` →
/// `utilization`, `reset_at` (unix epoch seconds) → `resets_at` (rfc3339). Returns `None` if the
/// body has no `rate_limit` or is missing either window, so the caller can fall back to the local
/// tally.
#[must_use]
pub fn map_wham_usage(body: &serde_json::Value) -> Option<serde_json::Value> {
    let rate_limit = body.get("rate_limit")?;
    let window = |w: &serde_json::Value| {
        let utilization = w.get("used_percent").and_then(serde_json::Value::as_f64);
        let resets_at = w
            .get("reset_at")
            .and_then(serde_json::Value::as_i64)
            .and_then(|s| chrono::DateTime::<chrono::Utc>::from_timestamp(s, 0))
            .map(|dt| dt.to_rfc3339());
        // Some plans report a weekly-only primary window; the slot does not imply the duration.
        let window_seconds = w.get("limit_window_seconds").and_then(serde_json::Value::as_i64);
        serde_json::json!({
            "utilization": utilization,
            "resets_at": resets_at,
            "window_seconds": window_seconds
        })
    };
    let five_hour = window(rate_limit.get("primary_window")?);
    let seven_day = window(rate_limit.get("secondary_window")?);
    let mut usage = serde_json::json!({ "five_hour": five_hour, "seven_day": seven_day });
    if let Some(credits) = map_reset_credits(body) {
        usage["reset_credits"] = credits;
    }
    Some(usage)
}

/// Standalone read of the account's reset credits, for a `wham/usage` body
/// that did not embed them. Best-effort: `None` on any failure.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn fetch_openai_reset_credits(
    state: &impl UsageContext,
    acct: &Account,
    access_token: &str,
) -> Option<serde_json::Value> {
    let account_id = acct.provider_account_id.as_deref()?;
    let resp = state
        .http_client()
        .get(state.openai_reset_credits_url())
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {access_token}"))
        .header("chatgpt-account-id", account_id)
        .header(reqwest::header::ACCEPT, "*/*")
        .send()
        .await
        .map_err(
            |e| tracing::debug!(account = %acct.id, "openai reset credits transport error: {e}"),
        )
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!(account = %acct.id, status = %resp.status(), "openai reset credits rejected");
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    map_reset_credits(&body)
}

async fn send_openai_usage(
    state: &impl UsageContext,
    acct: &Account,
    account_id: &str,
    access_token: &str,
) -> Result<reqwest::Response, StatusCode> {
    state
        .http_client()
        .get(state.openai_usage_url())
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {access_token}"))
        .header("chatgpt-account-id", account_id)
        .header(reqwest::header::ACCEPT, "*/*")
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(account = %acct.id, "openai usage transport error: {e}");
            StatusCode::BAD_GATEWAY
        })
}

/// Fetch an OpenAI/codex account's real 5h/7d usage from `wham/usage`.
///
/// Uses only stored OAuth data: a fresh Bearer via [`current_access_token`] and the account's
/// `chatgpt-account-id`.
///
/// Errs when the token can't be refreshed, the call fails, or the body has no rate-limit windows,
/// logging the reason in each case. No inference request, costs no tokens.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn fetch_openai_usage(
    state: &impl UsageContext,
    acct: &Account,
    account_id: &str,
) -> Result<serde_json::Value, StatusCode> {
    let mut access_token = current_access_token(state, acct).await?;
    let mut resp = send_openai_usage(state, acct, account_id, &access_token).await?;
    if let Some(fresh) = refreshed_after(state, acct, &access_token, resp.status()).await {
        access_token = fresh;
        resp = send_openai_usage(state, acct, account_id, &access_token).await?;
        note_refreshed_read(acct, &access_token, resp.status());
    }
    if !resp.status().is_success() {
        tracing::warn!(account = %acct.id, status = %resp.status(), "openai usage rejected");
        usage_rejected(state, acct, &resp);
        return Err(StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY));
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| {
        tracing::warn!(account = %acct.id, "openai usage decode error: {e}");
        StatusCode::BAD_GATEWAY
    })?;
    let Some(mut usage) = map_wham_usage(&body) else {
        tracing::warn!(account = %acct.id, "openai usage body has no rate-limit windows");
        return Err(StatusCode::BAD_GATEWAY);
    };
    super::health::clear_account_reauth(state, acct.id);
    if usage.get("reset_credits").is_none()
        && let Some(credits) = fetch_openai_reset_credits(state, acct, &access_token).await
    {
        usage["reset_credits"] = credits;
    }
    Ok(usage)
}

#[derive(Debug, PartialEq, Eq)]
enum CacheLookup {
    Fresh(Option<serde_json::Value>),
    Stale(Option<serde_json::Value>),
    Cold,
}

fn lookup(
    cache: &dashmap::DashMap<Uuid, CachedUsage>,
    account_id: Uuid,
    ttl: std::time::Duration,
) -> CacheLookup {
    cache.get(&account_id).map_or(CacheLookup::Cold, |hit| {
        if usage_cache_stale(Some(hit.fetched_at.elapsed()), ttl) {
            CacheLookup::Stale(hit.usage.clone())
        } else {
            CacheLookup::Fresh(hit.usage.clone())
        }
    })
}

fn cached(
    cache: &dashmap::DashMap<Uuid, CachedUsage>,
    account_id: Uuid,
) -> Option<serde_json::Value> {
    cache.get(&account_id).and_then(|h| h.usage.clone())
}

/// One account's refresh slot: the lock admits one upstream read at a time,
/// and `attempts` tells a caller that queued behind it that a read finished.
#[derive(Default)]
struct Flight {
    lock: tokio::sync::Mutex<()>,
    attempts: std::sync::atomic::AtomicU64,
}

fn flight(account_id: Uuid) -> std::sync::Arc<Flight> {
    static FLIGHTS: std::sync::OnceLock<dashmap::DashMap<Uuid, std::sync::Arc<Flight>>> =
        std::sync::OnceLock::new();
    FLIGHTS.get_or_init(dashmap::DashMap::new).entry(account_id).or_default().clone()
}

fn refresh_in_flight(account_id: Uuid) -> bool {
    flight(account_id).lock.try_lock().is_err()
}

#[derive(Debug, PartialEq, Eq)]
enum Refresh {
    Fetched {
        provider: String,
        usage: Option<serde_json::Value>,
    },
    /// Another caller's read settled it, even by failing: the cached value.
    Shared(Option<serde_json::Value>),
}

/// Refresh the cache entry with at most one upstream read per account in flight.
///
/// A caller that queued behind a read takes that read's result, success or
/// failure, instead of reading again.
async fn refresh_once<Fut>(
    cache: &dashmap::DashMap<Uuid, CachedUsage>,
    account_id: Uuid,
    ttl: std::time::Duration,
    fetch: impl FnOnce() -> Fut + Send,
) -> Refresh
where
    Fut: std::future::Future<Output = Result<(String, Option<serde_json::Value>), StatusCode>>
        + Send,
{
    use std::sync::atomic::Ordering;
    let flight = flight(account_id);
    let seen = flight.attempts.load(Ordering::Acquire);
    let turn = flight.lock.lock().await;
    if flight.attempts.load(Ordering::Acquire) != seen
        || matches!(lookup(cache, account_id, ttl), CacheLookup::Fresh(_))
    {
        drop(turn);
        return Refresh::Shared(cached(cache, account_id));
    }
    let result = fetch().await;
    if let Ok((_, usage)) = &result {
        cache_usage(cache, account_id, usage.clone());
    }
    flight.attempts.fetch_add(1, Ordering::Release);
    drop(turn);
    match result {
        Ok((provider, usage)) => Refresh::Fetched { provider, usage },
        // Upstream hiccup (429/refresh fail): fall back to the last cached value.
        Err(_) => Refresh::Shared(cached(cache, account_id)),
    }
}

async fn refresh_and_report(
    state: &impl UsageContext,
    account_id: Uuid,
    ttl: std::time::Duration,
) -> Option<serde_json::Value> {
    let refresh = refresh_once(state.usage_cache(), account_id, ttl, || {
        fetch_usage_with_provider(state, account_id)
    })
    .await;
    match refresh {
        Refresh::Fetched { provider, usage } => {
            state.usage_updated(account_id, provider, usage.as_ref()).await;
            usage
        }
        Refresh::Shared(usage) => usage,
    }
}

/// Usage payload for the soft-limit check on the dispatch hot path.
///
/// Serves the per-account usage cache, refreshing it from upstream when it is cold or older than
/// [`USAGE_CACHE_TTL`]. Concurrent callers share one upstream read per account, so the
/// rate-limited endpoint is never spammed.
///
/// On a fetch error it falls back to the last cached value, else `None` (fail open). Unlike the
/// accounts-page route, this exists so the cap holds even when no human is viewing the account.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn usage_for_soft_limit(
    state: &impl UsageContext,
    account_id: Uuid,
) -> Option<serde_json::Value> {
    let ttl = USAGE_CACHE_TTL.to_std().unwrap_or_default();
    match lookup(state.usage_cache(), account_id, ttl) {
        CacheLookup::Fresh(usage) => usage,
        CacheLookup::Stale(_) | CacheLookup::Cold => {
            refresh_and_report(state, account_id, ttl).await
        }
    }
}

/// Stale-while-revalidate: a stale entry is served at once and refreshed in the background.
async fn serve_or_revalidate<Fut>(
    cache: &dashmap::DashMap<Uuid, CachedUsage>,
    account_id: Uuid,
    ttl: std::time::Duration,
    refresh: impl FnOnce() -> Fut + Send,
    spawn: impl FnOnce(Fut) + Send,
) -> Option<serde_json::Value>
where
    Fut: std::future::Future<Output = Option<serde_json::Value>> + Send,
{
    match lookup(cache, account_id, ttl) {
        CacheLookup::Fresh(usage) => usage,
        CacheLookup::Cold => refresh().await,
        CacheLookup::Stale(usage) => {
            if !refresh_in_flight(account_id) {
                spawn(refresh());
            }
            usage
        }
    }
}

/// [`usage_for_soft_limit`] for a live gateway request: only a cold cache waits on upstream.
///
/// A stale entry is served as is while one background refresh replaces it, so a soft cap can
/// lag by one refresh.
pub async fn usage_for_soft_limit_nonblocking<S>(
    state: &S,
    account_id: Uuid,
) -> Option<serde_json::Value>
where
    S: UsageContext + Clone + Send + 'static,
{
    let ttl = USAGE_CACHE_TTL.to_std().unwrap_or_default();
    serve_or_revalidate(
        state.usage_cache(),
        account_id,
        ttl,
        || {
            let state = state.clone();
            async move { refresh_and_report(&state, account_id, ttl).await }
        },
        |refresh| {
            tokio::spawn(refresh);
        },
    )
    .await
}

/// Fetch the Anthropic OAuth usage windows for an account.
///
/// Reloads + decrypts the account, ensures a fresh access token (refreshing under the per-account
/// mutex if needed), and calls Anthropic's free usage endpoint.
///
/// Returns `Ok(Some(json))` for windows read upstream (or, for a codex account without a
/// chatgpt-account-id, tallied locally), `Ok(None)` for no such account, and `Err(status)` when
/// the token refresh failed or upstream rejected the read.
///
/// This makes NO inference request and costs no tokens. Upstream reads go through
/// [`super::usage_gate::ReadGate`]; a closed gate answers `Err(429)` without a request.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn fetch_account_usage(
    state: &impl UsageContext,
    account_id: Uuid,
) -> Result<Option<serde_json::Value>, StatusCode> {
    fetch_usage_with_provider(state, account_id).await.map(|(_, usage)| usage)
}

/// [`fetch_account_usage`] plus the provider it resolved, which the broadcast
/// needs to normalize the windows without decrypting the account a second time.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn fetch_usage_with_provider(
    state: &impl UsageContext,
    account_id: Uuid,
) -> Result<(String, Option<serde_json::Value>), StatusCode> {
    let Some(acct) = reload_account(state, account_id).await else {
        return Ok((String::new(), None));
    };
    let provider = acct.provider.clone();
    // Boxed: inlined, this future nests too deep for the gateway's `admit` layout.
    Box::pin(usage_for_account(state, acct)).await.map(|usage| (provider, usage))
}

enum UsageSource {
    Probe(String),
    OpenAi(String),
    Anthropic,
}

async fn usage_for_account(
    state: &impl UsageContext,
    acct: Account,
) -> Result<Option<serde_json::Value>, StatusCode> {
    let account_id = acct.id;
    // Pay-per-token: dollars, not percent of a subscription window. Metered
    // locally, then reconciled upward against the provider's billing API.
    if Family::from_provider(&acct.provider).is_metered() {
        return fireworks_usd_windows(state, &acct).await;
    }
    let source: Option<UsageSource> = match acct.provider.as_str() {
        // A compatible endpoint measures itself only if the operator named a probe;
        // a probe failure returns an error so the caller degrades to "usage unknown"
        // rather than to an unmeasured credential that looks wide open.
        "anthropic-compatible" | "openai-compatible" => {
            usage_probe_id(state, account_id).await.map(UsageSource::Probe)
        }
        // A failed real read must stay an error: the local tally against an
        // arbitrary budget reads as thousands of percent on cache-heavy sessions.
        // Only accounts without a chatgpt-account-id, which have no real
        // endpoint, are measured by the tally.
        "openai" => acct.provider_account_id.clone().map(UsageSource::OpenAi),
        "anthropic" => Some(UsageSource::Anthropic),
        _ => None,
    };
    let Some(source) = source else {
        return local_usage_windows(state, account_id).await;
    };
    let gate = super::usage_gate::ReadGate::global();
    if let Err(wait) = gate.claim(account_id, std::time::Instant::now()) {
        tracing::debug!(account = %account_id, wait_secs = wait.as_secs(), "usage read deferred");
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let failures = match claim_shared_read(state, account_id).await {
        SharedRead::Mine(failures) => failures,
        SharedRead::Theirs(served) => return served,
    };
    let result = match source {
        UsageSource::Probe(id) => probe_usage_windows(state, &acct, &id).await,
        UsageSource::OpenAi(chatgpt_account_id) => {
            fetch_openai_usage(state, &acct, &chatgpt_account_id).await.map(Some)
        }
        UsageSource::Anthropic => fetch_anthropic_usage(state, &acct).await,
    };
    settle_read(state, account_id, failures, &result).await;
    result
}

enum SharedRead {
    /// This replica reads; the shared failure count, when the database answered.
    Mine(Option<u32>),
    /// Another replica holds the read: its fresh reading, or a deferral.
    Theirs(Result<Option<serde_json::Value>, StatusCode>),
}

/// A database error leaves the in-process gate alone in charge.
async fn claim_shared_read(state: &impl UsageContext, account_id: Uuid) -> SharedRead {
    use super::usage_gate::{READ_INTERVAL, ReadGate, shared};
    match shared::claim(state.pool(), account_id, READ_INTERVAL).await {
        Ok(shared::Claim::Read { failures }) => SharedRead::Mine(Some(failures)),
        Ok(shared::Claim::Held { wait, reading }) => {
            ReadGate::global().hold(account_id, std::time::Instant::now() + wait);
            let ttl = USAGE_CACHE_TTL.to_std().unwrap_or_default();
            match reading {
                Some((usage, age)) if age < ttl => SharedRead::Theirs(Ok(usage)),
                _ => {
                    tracing::debug!(account = %account_id, wait_secs = wait.as_secs(), "usage read held by another replica");
                    SharedRead::Theirs(Err(StatusCode::TOO_MANY_REQUESTS))
                }
            }
        }
        Err(e) => {
            tracing::warn!(account = %account_id, "shared usage gate unavailable: {e}");
            SharedRead::Mine(None)
        }
    }
}

async fn settle_read(
    state: &impl UsageContext,
    account_id: Uuid,
    failures: Option<u32>,
    result: &Result<Option<serde_json::Value>, StatusCode>,
) {
    use super::usage_gate::{READ_INTERVAL, ReadGate, exponential, shared};
    let gate = ReadGate::global();
    let now = std::time::Instant::now();
    let pool = state.pool();
    let written = match result {
        Ok(usage) => {
            gate.succeeded(account_id, now);
            match failures {
                Some(_) => shared::succeeded(pool, account_id, usage.as_ref(), READ_INTERVAL).await,
                None => Ok(()),
            }
        }
        Err(status) => {
            let local = gate.failed(account_id, now);
            let shared_failures = failures.map(|f| f.saturating_add(1));
            let backoff = shared_failures.map_or(local, |f| local.max(exponential(f)));
            gate.hold(account_id, now + backoff);
            tracing::info!(account = %account_id, %status, backoff_secs = backoff.as_secs(), "usage reads paused");
            match shared_failures {
                Some(f) => shared::failed(pool, account_id, f, backoff).await,
                None => Ok(()),
            }
        }
    };
    if let Err(e) = written {
        tracing::warn!(account = %account_id, "shared usage gate not updated: {e}");
    }
}

/// A usage read is often the first to meet a revoked access token, on an idle
/// account: refresh it like the proxy does instead of asking for a new login.
async fn refreshed_after(
    state: &impl UsageContext,
    acct: &Account,
    refused: &str,
    status: reqwest::StatusCode,
) -> Option<String> {
    if status != reqwest::StatusCode::UNAUTHORIZED
        || acct.is_static()
        || forced_refresh_held(acct.id, refused)
    {
        return None;
    }
    refresh_after_rejection(state, acct, refused).await.ok()
}

fn note_refreshed_read(acct: &Account, fresh: &str, status: reqwest::StatusCode) {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        hold_forced_refresh(acct.id, fresh);
    }
}

fn usage_rejected(state: &impl UsageContext, acct: &Account, resp: &reqwest::Response) {
    if let Some(wait) = super::usage_gate::parse_retry_after(resp.headers()) {
        super::usage_gate::ReadGate::global().retry_after(acct.id, wait);
    }
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        super::health::flag_account_reauth(
            state,
            acct.id,
            "usage endpoint rejected account credentials",
        );
    }
}

async fn send_anthropic_usage(
    state: &impl UsageContext,
    acct: &Account,
    access_token: &str,
) -> Result<reqwest::Response, StatusCode> {
    state
        .http_client()
        .get(state.anthropic_usage_url())
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {access_token}"))
        .header(reqwest::header::USER_AGENT, anthropic_usage_user_agent())
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(account = %acct.id, "usage fetch transport error: {e}");
            StatusCode::BAD_GATEWAY
        })
}

#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
async fn fetch_anthropic_usage(
    state: &impl UsageContext,
    acct: &Account,
) -> Result<Option<serde_json::Value>, StatusCode> {
    let account_id = acct.id;
    let mut access_token = current_access_token(state, acct).await?;
    let mut resp = send_anthropic_usage(state, acct, &access_token).await?;
    if let Some(fresh) = refreshed_after(state, acct, &access_token, resp.status()).await {
        access_token = fresh;
        resp = send_anthropic_usage(state, acct, &access_token).await?;
        note_refreshed_read(acct, &access_token, resp.status());
    }
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    if !status.is_success() {
        tracing::warn!(account = %account_id, %status, "usage fetch rejected");
        usage_rejected(state, acct, &resp);
        return Err(status);
    }
    let mut json: serde_json::Value = resp.json().await.map_err(|e| {
        tracing::warn!(account = %account_id, "usage decode error: {e}");
        StatusCode::BAD_GATEWAY
    })?;
    // A measured window proves the credential works, even on an idle account
    // the gateway never proxies for.
    super::health::clear_account_reauth(state, account_id);
    if let Some(status) = reset_status(state, acct, &access_token, false).await {
        merge_reset_status(&mut json, &status);
    }
    Ok(Some(json))
}

/// The probe named on a credential, for the compatible endpoints that may carry
/// one. Read separately from the account load so the shared `Account` shape
/// stays as the gateway's hot path needs it.
async fn usage_probe_id(state: &impl UsageContext, account_id: Uuid) -> Option<String> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT usage_probe FROM account_providers WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(state.pool())
    .await
    .ok()
    .flatten()
    .flatten()
    .filter(|id| !id.is_empty())
}

/// Run a named probe for a credential and shape its windows like an upstream
/// usage payload, so the cache, the history samples and the soft limit consume
/// it unchanged.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %acct.id, probe_id = %probe_id)
)]
async fn probe_usage_windows(
    state: &impl UsageContext,
    acct: &Account,
    probe_id: &str,
) -> Result<Option<serde_json::Value>, StatusCode> {
    let Some(probe) = crate::usage_probe::probe(probe_id) else {
        tracing::warn!(account = %acct.id, probe_id, "unknown usage probe on a credential");
        return Ok(None);
    };
    let Some(token) = acct.access_token.as_deref() else {
        return Err(StatusCode::BAD_GATEWAY);
    };
    // The probe's base comes off the credential row, so it is as user-supplied as
    // the proxy's `base_url`: same guard, same redirect-less resolver-checked client.
    let base = acct.base_url.as_deref().filter(|u| !u.trim().is_empty());
    if let Some(base) = base
        && let Err(e) = state.probe_url_permitted(base)
    {
        tracing::warn!(account = %acct.id, probe_id, "usage probe base_url refused ({e})");
        return Err(StatusCode::BAD_GATEWAY);
    }
    match crate::usage_probe::run(state.probe_client(), probe, base, token, chrono::Utc::now())
        .await
    {
        Ok(windows) => Ok(Some(crate::usage_probe::windows_to_usage_json(&windows))),
        Err(e) => {
            tracing::warn!(account = %acct.id, probe_id, "usage probe failed: {e}");
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

/// Per-window token budget an OpenAI/codex account's local utilization is measured against.
///
/// Codex exposes no free usage endpoint, so we can't read a real quota — utilization is
/// `tokens_used_in_window / budget`. The budgets are arbitrary-but-tunable so the soft-limit %
/// stays meaningful per plan; override via env to match whatever ChatGPT/codex tier the account is
/// on.
#[must_use]
pub fn openai_5h_token_budget() -> i64 {
    std::env::var("CCTUI_OPENAI_5H_TOKEN_BUDGET")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(8_000_000)
}

#[must_use]
pub fn openai_7d_token_budget() -> i64 {
    std::env::var("CCTUI_OPENAI_7D_TOKEN_BUDGET")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(80_000_000)
}

/// Compute provider-agnostic 5h/7d usage windows from cctui's own recorded token usage.
///
/// Sums every token kind across the account's sessions inside each rolling window and divides by
/// the configured budget for a utilization percent. `resets_at` is when the oldest contributing
/// usage ages out of the window (i.e. when capacity frees up). Emits the same JSON shape as the
/// Anthropic usage endpoint so [`cctui_proto::api::soft_limit`] and the accounts UI consume it
/// unchanged.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn local_usage_windows(
    state: &impl UsageContext,
    account_id: Uuid,
) -> Result<Option<serde_json::Value>, StatusCode> {
    let five_hour = local_window(state, account_id, "5 hours", openai_5h_token_budget()).await?;
    let seven_day = local_window(state, account_id, "7 days", openai_7d_token_budget()).await?;
    Ok(Some(serde_json::json!({
        "five_hour": five_hour,
        "seven_day": seven_day,
    })))
}

#[must_use]
pub fn window_utilization(tokens: i64, budget: i64) -> f64 {
    (tokens as f64 / budget as f64) * 100.0
}

/// An account's usage rows of the last `$2`: what it served itself, a
/// session's later move to another account notwithstanding, rows without a
/// recorded provider of the sessions bound to it, its service tokens' calls, and
/// what sessions deleted since had used of it.
const ACCOUNT_USAGE: &str = "\
    SELECT model, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, \
           created_at \
      FROM session_token_usage \
     WHERE provider_id = $1 AND created_at >= now() - $2::interval \
    UNION ALL \
    SELECT stu.model, stu.input_tokens, stu.output_tokens, stu.cache_read_tokens, \
           stu.cache_creation_tokens, stu.created_at \
      FROM (SELECT DISTINCT session_id FROM session_tokens WHERE account_id = $1) st \
      JOIN session_token_usage stu ON stu.session_id = st.session_id \
     WHERE stu.provider_id IS NULL AND stu.created_at >= now() - $2::interval \
    UNION ALL \
    SELECT model, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, \
           created_at \
      FROM service_token_usage \
     WHERE provider_id = $1 AND created_at >= now() - $2::interval \
    UNION ALL \
    SELECT NULLIF(model, ''), input_tokens, output_tokens, cache_read_tokens, \
           cache_creation_tokens, used_at \
      FROM purged_usage \
     WHERE $1 = ANY (charged) AND used_at >= now() - $2::interval";

/// One rolling window's `{utilization, resets_at}` from `ACCOUNT_USAGE`.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, interval = %interval)
)]
pub async fn local_window(
    state: &impl UsageContext,
    account_id: Uuid,
    interval: &str,
    budget: i64,
) -> Result<serde_json::Value, StatusCode> {
    // SUM() over bigint returns NUMERIC; cast back to bigint or sqlx fails to
    // decode into i64. `oldest` is the earliest in-window usage row.
    let sql = format!(
        "SELECT COALESCE(SUM(stu.input_tokens + stu.output_tokens \
                + stu.cache_read_tokens + stu.cache_creation_tokens), 0)::bigint AS tokens, \
                MIN(stu.created_at) AS oldest \
         FROM ({ACCOUNT_USAGE}) stu"
    );
    let row: (i64, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(account_id)
            .bind(interval)
            .fetch_one(state.pool())
            .await
            .map_err(|e| {
                tracing::warn!(account = %account_id, "local usage query error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
    let (tokens, oldest) = row;
    let utilization = window_utilization(tokens, budget);
    // The window frees up when the oldest contributing row falls out of it.
    let resets_at = oldest.map(|t| {
        let secs = if interval == "5 hours" { 5 * 3600 } else { 7 * 86400 };
        (t + chrono::Duration::seconds(secs)).to_rfc3339()
    });
    Ok(serde_json::json!({
        "utilization": utilization,
        "resets_at": resets_at,
    }))
}

/// The provider row's model catalog — the only source of prices.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn account_catalog(
    state: &impl UsageContext,
    account_id: Uuid,
) -> Option<serde_json::Value> {
    sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT models FROM account_providers WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(state.pool())
    .await
    .ok()
    .flatten()
    .flatten()
}

/// One raw usage-tally row: model, non-cached input, cached input, output,
/// oldest contributing timestamp.
pub type TallyRow = (Option<String>, i64, i64, i64, Option<chrono::DateTime<Utc>>);

/// One model's tallied usage in a window, with the oldest contributing row.
pub type ModelTally = (Option<String>, TokenUsage, Option<chrono::DateTime<Utc>>);

/// Per-model token tallies of the sessions bound to one account.
///
/// Restricted by an SQL predicate on `stu` bound to `$2`. A session counts whole, whichever
/// account served it: for a session's own cap, not for the account's windows
/// ([`window_tallies`]).
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn model_tallies(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    filter: &str,
    bind: &str,
) -> Vec<ModelTally> {
    let sql = format!(
        "SELECT stu.model, \
                COALESCE(SUM(stu.input_tokens + stu.cache_creation_tokens), 0)::bigint, \
                COALESCE(SUM(stu.cache_read_tokens), 0)::bigint, \
                COALESCE(SUM(stu.output_tokens), 0)::bigint, \
                MIN(stu.created_at) \
         FROM (SELECT DISTINCT session_id FROM session_tokens WHERE account_id = $1) st \
         JOIN session_token_usage stu ON stu.session_id = st.session_id \
         WHERE {filter} \
         GROUP BY stu.model"
    );
    fetch_tallies(pool, account_id, sql, bind).await
}

/// Per-model token tallies of what `account_id` itself served in `interval`.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn window_tallies(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    interval: &str,
) -> Vec<ModelTally> {
    let sql = format!(
        "SELECT stu.model, \
                COALESCE(SUM(stu.input_tokens + stu.cache_creation_tokens), 0)::bigint, \
                COALESCE(SUM(stu.cache_read_tokens), 0)::bigint, \
                COALESCE(SUM(stu.output_tokens), 0)::bigint, \
                MIN(stu.created_at) \
         FROM ({ACCOUNT_USAGE}) stu \
         GROUP BY stu.model"
    );
    fetch_tallies(pool, account_id, sql, interval).await
}

async fn fetch_tallies(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    sql: String,
    bind: &str,
) -> Vec<ModelTally> {
    let rows: Vec<TallyRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(account_id)
        .bind(bind)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(account = %account_id, "usd usage query error: {e}");
            Vec::new()
        });
    rows.into_iter()
        .map(|(model, input, cached, output, oldest)| {
            (model, TokenUsage { input, cached_input: cached, output }, oldest)
        })
        .collect()
}

#[must_use]
pub fn priced(catalog: Option<&serde_json::Value>, rows: &[ModelTally]) -> f64 {
    let tallies: Vec<_> = rows.iter().map(|(m, u, _)| (m.clone(), *u)).collect();
    cctui_server_kernel::cost::tallies_cost_usd(catalog, &tallies)
}

/// The dearest single session under this account within `interval`, priced from
/// the catalog.
///
/// `session_usd` caps a session, not the account, so the account-level figure
/// that means anything is the session closest to that cap. Windowed so the scan
/// stays bounded; `None` when nothing was metered.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %account_id))]
pub async fn max_session_spend_usd(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    catalog: Option<&serde_json::Value>,
    interval: &str,
) -> Option<f64> {
    let rows: Vec<(String, Option<String>, i64, i64, i64)> = sqlx::query_as(
        "SELECT st.session_id, stu.model, \
                COALESCE(SUM(stu.input_tokens + stu.cache_creation_tokens), 0)::bigint, \
                COALESCE(SUM(stu.cache_read_tokens), 0)::bigint, \
                COALESCE(SUM(stu.output_tokens), 0)::bigint \
         FROM (SELECT DISTINCT session_id FROM session_tokens WHERE account_id = $1) st \
         JOIN session_token_usage stu ON stu.session_id = st.session_id \
         WHERE stu.created_at >= now() - $2::interval \
         GROUP BY st.session_id, stu.model",
    )
    .bind(account_id)
    .bind(interval)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(account = %account_id, "session usd usage query error: {e}");
        Vec::new()
    });
    if rows.is_empty() {
        return None;
    }
    let mut per_session: std::collections::HashMap<String, Vec<(Option<String>, _)>> =
        std::collections::HashMap::new();
    for (session_id, model, input, cached, output) in rows {
        per_session
            .entry(session_id)
            .or_default()
            .push((model, TokenUsage { input, cached_input: cached, output }));
    }
    per_session
        .into_values()
        .map(|tallies| cctui_server_kernel::cost::tallies_cost_usd(catalog, &tallies))
        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
}

/// USD spent by one session under this account, priced from the catalog.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(account_id = %account_id, session_id = %session_id)
)]
pub async fn session_spend_usd(
    state: &impl UsageContext,
    account_id: Uuid,
    session_id: &str,
) -> Option<f64> {
    let catalog = account_catalog(state, account_id).await;
    let rows = model_tallies(state.pool(), account_id, "stu.session_id = $2", session_id).await;
    Some(priced(catalog.as_ref(), &rows))
}

const SPEND_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const SPEND_CACHE_SWEEP_AT: usize = 4096;

type SpendCache = dashmap::DashMap<(Uuid, String), (std::time::Instant, f64)>;

static SESSION_SPEND_CACHE: std::sync::LazyLock<SpendCache> =
    std::sync::LazyLock::new(SpendCache::new);

/// [`session_spend_usd`] behind a short TTL, for the per-request soft-limit gate.
pub async fn session_spend_usd_cached(
    state: &impl UsageContext,
    account_id: Uuid,
    session_id: &str,
) -> Option<f64> {
    let key = (account_id, session_id.to_owned());
    let now = std::time::Instant::now();
    if let Some(hit) = SESSION_SPEND_CACHE.get(&key)
        && now.duration_since(hit.0) < SPEND_CACHE_TTL
    {
        return Some(hit.1);
    }
    let spent = session_spend_usd(state, account_id, session_id).await?;
    if SESSION_SPEND_CACHE.len() >= SPEND_CACHE_SWEEP_AT {
        SESSION_SPEND_CACHE.retain(|_, (at, _)| now.duration_since(*at) < SPEND_CACHE_TTL);
    }
    SESSION_SPEND_CACHE.insert(key, (now, spent));
    Some(spent)
}

/// cctui's own 7d spend as Fireworks billed it, priced through the account
/// catalog because every upstream row reports `costNanoUsd: 0`.
///
/// `None` whenever the figure cannot be trusted — no billing key name configured, no resolvable
/// account slug, or any upstream failure — leaving the caller on its locally metered number.
///
/// A reconciliation that cannot be attributed must never fall back to the whole account: the spend
/// would be someone else's.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn fireworks_upstream_7d_usd(
    state: &impl UsageContext,
    acct: &Account,
    catalog: Option<&serde_json::Value>,
) -> Option<f64> {
    let key_name = FireworksSettings::resolve(acct.provider_settings.as_ref())
        .billing_api_key_name
        .or_else(|| {
            tracing::debug!(account = %acct.id, "fireworks billing reconciliation off: no api key name");
            None
        })?;
    let api_key = current_access_token(state, acct).await.ok()?;
    let slug = fireworks_account_slug(state, acct, &api_key).await?;
    let end = Utc::now();
    let start = end - chrono::Duration::days(7);
    let resp = state
        .http_client()
        .get(format!("{}/accounts/{slug}/billingUsage", crate::fireworks_billing::billing_base()))
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"))
        .query(&[
            ("startTime", start.to_rfc3339()),
            ("endTime", end.to_rfc3339()),
            ("usageType", "SERVERLESS".into()),
            ("groupBy", "api_key_name".into()),
            ("groupBy", "model_name".into()),
        ])
        .send()
        .await
        .map_err(|e| tracing::warn!(account = %acct.id, "fireworks billing transport error: {e}"))
        .ok()?;
    if !resp.status().is_success() {
        tracing::warn!(account = %acct.id, status = %resp.status(), "fireworks billing rejected");
        return None;
    }
    let body = resp.bytes().await.ok()?;
    let rows = crate::fireworks_billing::parse_billing_usage(&body, &key_name);
    if rows.is_empty() {
        return None;
    }
    let tallies: Vec<_> = rows.into_iter().map(|(m, u)| (Some(m), u)).collect();
    Some(cctui_server_kernel::cost::tallies_cost_usd(catalog, &tallies))
}

/// The account slug the billing API is addressed by, cached on the provider row.
///
/// A Fireworks API key does not name its account, so the first call resolves it from `/accounts`
/// and persists it; an ambiguous listing resolves to nothing rather than guessing which account to
/// bill against.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn fireworks_account_slug(
    state: &impl UsageContext,
    acct: &Account,
    api_key: &str,
) -> Option<String> {
    if let Some(slug) = acct.provider_account_id.as_deref().filter(|s| !s.trim().is_empty()) {
        return Some(slug.to_owned());
    }
    let resp = state
        .http_client()
        .get(format!("{}/accounts", crate::fireworks_billing::billing_base()))
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"))
        .send()
        .await
        .ok()?;
    let json: serde_json::Value = resp.json().await.ok()?;
    let accounts = json.get("accounts")?.as_array()?;
    let [only] = accounts.as_slice() else {
        tracing::warn!(account = %acct.id, n = accounts.len(), "fireworks account slug ambiguous");
        return None;
    };
    let slug = only.get("name")?.as_str()?.strip_prefix("accounts/")?.to_owned();
    let _ = sqlx::query("UPDATE account_providers SET provider_account_id = $2 WHERE id = $1")
        .bind(acct.id)
        .bind(&slug)
        .execute(state.pool())
        .await;
    Some(slug)
}

/// Rolling dollar-spend windows for a pay-per-token account.
///
/// Price recorded usage against the catalog and reconcile upward against billing,
/// so each window reads at least what was billed. Use the common usage shape.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %acct.id))]
pub async fn fireworks_usd_windows(
    state: &impl UsageContext,
    acct: &Account,
) -> Result<Option<serde_json::Value>, StatusCode> {
    let account_id = acct.id;
    let catalog = account_catalog(state, account_id).await;
    let upstream_7d = fireworks_upstream_7d_usd(state, acct, catalog.as_ref()).await;
    let mut local = std::collections::BTreeMap::new();
    let mut out = serde_json::Map::new();
    for (key, interval, secs) in [
        (soft_limit::KEY_USD_5H, "5 hours", 5 * 3600_i64),
        (soft_limit::KEY_USD_7D, "7 days", 7 * 86400),
    ] {
        let rows = window_tallies(state.pool(), account_id, interval).await;
        let resets_at = rows
            .iter()
            .filter_map(|(_, _, oldest)| *oldest)
            .min()
            .map(|t| (t + chrono::Duration::seconds(secs)).to_rfc3339());
        local.insert(key, priced(catalog.as_ref(), &rows));
        out.insert(key.to_owned(), serde_json::json!({ "resets_at": resets_at }));
    }
    let recent = local.get(soft_limit::KEY_USD_5H).copied().unwrap_or_default();
    let week = local.get(soft_limit::KEY_USD_7D).copied().unwrap_or_default();
    for (key, amount) in [
        (soft_limit::KEY_USD_5H, crate::fireworks_billing::reconcile_5h(recent, week, upstream_7d)),
        (soft_limit::KEY_USD_7D, crate::fireworks_billing::reconcile_7d(week, upstream_7d)),
    ] {
        if let Some(w) = out.get_mut(key).and_then(serde_json::Value::as_object_mut) {
            w.insert("amount_usd".into(), serde_json::json!(amount));
        }
    }
    // Emitted unconditionally, like the 5h/7d windows: an account that metered
    // nothing has spent $0, which is a report. Omitting it renders a configured
    // cap as "not currently reported" forever.
    let top = max_session_spend_usd(state.pool(), account_id, catalog.as_ref(), "5 hours")
        .await
        .unwrap_or(0.0);
    out.insert(
        soft_limit::KEY_SESSION_USD.to_owned(),
        serde_json::json!({ "amount_usd": top, "resets_at": serde_json::Value::Null }),
    );
    Ok(Some(serde_json::Value::Object(out)))
}

/// Persist one metered response's usage (Fireworks, Google).
///
/// Filed under the provider that served it. A service token has no session, so its calls go to
/// their own table. Idempotent on `(session_id, message_id)`; a response without an upstream id
/// gets a synthetic one, so a retry of the same call is counted once per response, not per attempt.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn record_metered_usage(
    pool: sqlx::PgPool,
    provider: Uuid,
    family: Family,
    session_id: String,
    model: Option<String>,
    captured: cctui_server_kernel::cost::CapturedUsage,
) {
    let family = family.label();
    let message_id = captured
        .message_id
        .unwrap_or_else(|| format!("{family}-{}", uuid::Uuid::new_v4().simple()));
    let u = captured.usage;
    let sql = if cctui_server_kernel::store::tokens::is_service_session(&session_id) {
        "INSERT INTO service_token_usage \
             (token_session_id, message_id, input_tokens, output_tokens, cache_read_tokens, \
              model, provider_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (token_session_id, message_id) DO NOTHING"
    } else {
        "INSERT INTO session_token_usage \
             (session_id, message_id, input_tokens, output_tokens, cache_read_tokens, model, \
              provider_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (session_id, message_id) DO NOTHING"
    };
    if let Err(e) = sqlx::query(sql)
        .bind(&session_id)
        .bind(&message_id)
        .bind(u.input)
        .bind(u.output)
        .bind(u.cached_input)
        .bind(model)
        .bind(provider)
        .execute(&pool)
        .await
    {
        // A foreign-key violation here is not transient: the session id the
        // gateway meters under has no `sessions` row, so every request for this
        // session records nothing and its spend silently reads $0.
        let unmetered = e
            .as_database_error()
            .is_some_and(|db| db.is_foreign_key_violation() || db.is_check_violation());
        if unmetered {
            tracing::error!(
                session = %session_id,
                "{family} usage record rejected — session is unknown to the sessions table, \
                 so its spend will never be metered: {e}"
            );
        } else {
            tracing::warn!(session = %session_id, "{family} usage record failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CLAUDE_CLI_VERSION, claude_cli_user_agent};

    #[test]
    fn user_agent_is_the_cli_surface() {
        assert_eq!(claude_cli_user_agent("2.1.286"), "claude-cli/2.1.286 (external, cli)");
    }

    #[test]
    fn configured_cli_version_reaches_the_usage_user_agent() {
        if let Some(version) = option_env!("CCTUI_CLAUDE_CLI_VERSION") {
            let version = version.trim();
            let parts: Vec<_> = version.split('.').collect();
            if parts.len() == 3
                && parts.iter().all(|part| !part.is_empty() && part.parse::<u32>().is_ok())
            {
                assert_eq!(CLAUDE_CLI_VERSION, version);
            }
        }
    }

    #[test]
    fn baked_cli_version_is_semver() {
        let parts: Vec<&str> = CLAUDE_CLI_VERSION.split('.').collect();
        assert_eq!(parts.len(), 3, "{CLAUDE_CLI_VERSION}");
        assert!(parts.iter().all(|n| n.parse::<u32>().is_ok()), "{CLAUDE_CLI_VERSION}");
    }
}

#[cfg(test)]
mod revalidate_tests {
    use super::{CacheLookup, CachedUsage, Refresh, lookup, refresh_once, serve_or_revalidate};
    use axum::http::StatusCode;
    use dashmap::DashMap;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tokio::sync::Semaphore;
    use uuid::Uuid;

    const TTL: Duration = Duration::from_mins(3);
    const CALLERS: usize = 8;

    fn cache_with(id: Uuid, usage: Option<Value>) -> Arc<DashMap<Uuid, CachedUsage>> {
        let cache = Arc::new(DashMap::new());
        if let Some(usage) = usage {
            let at = Instant::now().checked_sub(TTL + Duration::from_secs(1)).unwrap();
            cache.insert(id, CachedUsage { fetched_at: at, usage: Some(usage) });
        }
        cache
    }

    async fn gated(
        calls: &AtomicUsize,
        gate: &Semaphore,
        result: Result<Value, StatusCode>,
    ) -> Result<(String, Option<Value>), StatusCode> {
        calls.fetch_add(1, Ordering::SeqCst);
        drop(gate.acquire().await.unwrap());
        result.map(|usage| ("anthropic".to_owned(), Some(usage)))
    }

    async fn until_fetching(calls: &AtomicUsize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the refresh starts");
    }

    async fn let_waiters_queue() {
        for _ in 0..(4 * CALLERS) {
            tokio::task::yield_now().await;
        }
    }

    fn spawn_refreshes(
        cache: &Arc<DashMap<Uuid, CachedUsage>>,
        id: Uuid,
        calls: &Arc<AtomicUsize>,
        gate: &Arc<Semaphore>,
        result: &Result<Value, StatusCode>,
    ) -> Vec<tokio::task::JoinHandle<Refresh>> {
        (0..CALLERS)
            .map(|_| {
                let (cache, calls, gate) = (cache.clone(), calls.clone(), gate.clone());
                let result = result.clone();
                tokio::spawn(async move {
                    refresh_once(&cache, id, TTL, || gated(&calls, &gate, result)).await
                })
            })
            .collect()
    }

    #[tokio::test]
    async fn a_stale_entry_is_served_at_once_and_refreshed_once_in_the_background() {
        let id = Uuid::new_v4();
        let cache = cache_with(id, Some(json!({"utilization": 1})));
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let mut spawned = Vec::new();
        for caller in 0..CALLERS {
            let refresh = || {
                let (cache, calls, gate) = (cache.clone(), calls.clone(), gate.clone());
                async move {
                    let fresh = json!({"utilization": 2});
                    match refresh_once(&cache, id, TTL, || gated(&calls, &gate, Ok(fresh))).await {
                        Refresh::Fetched { usage, .. } | Refresh::Shared(usage) => usage,
                    }
                }
            };
            let served = tokio::time::timeout(
                Duration::from_secs(1),
                serve_or_revalidate(&cache, id, TTL, refresh, |r| spawned.push(tokio::spawn(r))),
            )
            .await
            .expect("a stale entry never waits on upstream");
            assert_eq!(served, Some(json!({"utilization": 1})), "caller {caller}");
            if caller == 0 {
                until_fetching(&calls).await;
            }
        }
        assert_eq!(spawned.len(), 1, "callers during a refresh start no second one");
        gate.add_permits(CALLERS);
        for task in spawned {
            assert_eq!(task.await.unwrap(), Some(json!({"utilization": 2})));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(lookup(&cache, id, TTL), CacheLookup::Fresh(Some(json!({"utilization": 2}))));
    }

    #[tokio::test]
    async fn a_cold_cache_blocks_and_concurrent_callers_share_one_fetch() {
        let id = Uuid::new_v4();
        let cache = cache_with(id, None);
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let fresh = json!({"utilization": 7});
        let tasks = spawn_refreshes(&cache, id, &calls, &gate, &Ok(fresh.clone()));
        until_fetching(&calls).await;
        let_waiters_queue().await;
        assert!(tasks.iter().all(|t| !t.is_finished()), "a cold cache waits on the read");
        gate.add_permits(CALLERS);
        let mut fetched = 0;
        for task in tasks {
            match task.await.unwrap() {
                Refresh::Fetched { provider, usage } => {
                    fetched += 1;
                    assert_eq!(provider, "anthropic");
                    assert_eq!(usage.as_ref(), Some(&fresh));
                }
                Refresh::Shared(usage) => assert_eq!(usage.as_ref(), Some(&fresh)),
            }
        }
        assert_eq!(fetched, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn waiters_share_a_failed_read_instead_of_retrying_it() {
        let id = Uuid::new_v4();
        let previous = json!({"utilization": 75});
        let cache = cache_with(id, Some(previous.clone()));
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let tasks = spawn_refreshes(&cache, id, &calls, &gate, &Err(StatusCode::TOO_MANY_REQUESTS));
        until_fetching(&calls).await;
        let_waiters_queue().await;
        gate.add_permits(CALLERS);
        for task in tasks {
            assert_eq!(task.await.unwrap(), Refresh::Shared(Some(previous.clone())));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(lookup(&cache, id, TTL), CacheLookup::Stale(Some(previous)));
    }
}
