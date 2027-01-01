use super::{REFRESH_SKEW_SECS, anthropic_client_id, openai_client_id};
pub use cctui_server_kernel::accounts_types::{Account, CredentialContext};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use chrono::Utc;
use dashmap::DashMap;
use tracing::Instrument;
use uuid::Uuid;

/// Raw account row as selected from the join (before decrypt).
pub type AccountRow = (
    Uuid,
    String,
    Option<String>,
    Option<String>,
    Option<chrono::DateTime<Utc>>,
    Option<String>,
    Option<String>,
    String,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
    Option<serde_json::Value>,
);
/// Raw account row by id (no id column, before decrypt).
pub type ReloadRow = (
    String,
    Option<String>,
    Option<String>,
    Option<chrono::DateTime<Utc>>,
    Option<String>,
    Option<String>,
    String,
    Option<serde_json::Value>,
);

/// Resolve a session token to its bound account.
///
/// Three-valued on purpose: `Ok(Some)` = bound and live;
/// `Ok(None)` = the token is genuinely unknown/revoked/unbound (a real orphan);
/// `Err` = the DB lookup itself failed (cold/starved pool on a server restart,
/// transient network). The caller MUST NOT treat `Err` as an orphan: feeding the
/// spam guard on a transient error would block valid tokens for 300s. On `Err`
/// we return a retryable 503 and never touch the orphan block.
pub async fn resolve_account(
    state: &impl CredentialContext,
    session_token: &str,
) -> Result<Option<Account>, sqlx::Error> {
    let hash = cctui_server_kernel::auth::sha256_hex(session_token);
    let row = account_row(state.pool(), &hash, state.service_tokens()).await?;
    let Some((
        id,
        provider,
        enc_access,
        enc_refresh,
        expires_at,
        provider_account_id,
        base_url,
        auth_scheme,
        soft_limits_json,
        provider_settings,
        rate_limits_json,
        usage_notices,
    )) = row
    else {
        return Ok(None);
    };
    let key = state.vault_key();
    let access_token = enc_access.and_then(|e| cctui_crypto::decrypt(&e, &key));
    let refresh_token = enc_refresh.and_then(|e| cctui_crypto::decrypt(&e, &key));
    Ok(Some(Account {
        id,
        provider,
        access_token,
        refresh_token,
        expires_at,
        provider_account_id,
        base_url,
        auth_scheme,
        soft_limits: cctui_proto::api::soft_limit::SoftLimits::from_json(soft_limits_json.as_ref()),
        usage_notices: cctui_proto::api::gateway::UsageNotices::from_json(usage_notices.as_ref()),
        provider_settings,
        rate_limits: cctui_proto::api::gateway::RateLimits::from_json(rate_limits_json.as_ref()),
    }))
}

/// A live session token's account, unless the session's owner or the user the
/// token was minted for is revoked or disabled, that user may no longer use the
/// account — a share revoked since the mint — or the session's machine is revoked:
/// a token minted while that happened is not among those the revoke ended. Until
/// a session registers, its launch names the machine. The row of dispatched workers
/// is no machine; one revoked in the past means nothing.
async fn account_row(
    pool: &sqlx::PgPool,
    hash: &str,
    service_tokens: bool,
) -> Result<Option<AccountRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT a.id, a.provider, a.encrypted_access_token, a.encrypted_refresh_token, \
                    a.expires_at, a.provider_account_id, a.base_url, a.auth_scheme, \
                    a.soft_limits_json, a.provider_settings, a.rate_limits_json, \
                    a.usage_notices \
             FROM session_tokens t JOIN account_providers a ON a.id = t.account_id \
             WHERE t.token_hash = $1 AND t.revoked_at IS NULL \
               AND ($2 OR t.kind <> 'service') \
               AND (t.expires_at IS NULL OR t.expires_at > now()) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM sessions s \
                 LEFT JOIN machines m ON m.id = s.machine_uuid \
                 JOIN users u ON u.id = COALESCE(s.user_id, m.user_id) \
                 WHERE s.id = t.session_id \
                   AND (u.revoked_at IS NOT NULL OR u.disabled_at IS NOT NULL)) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
                 WHERE s.id = t.session_id AND m.revoked_at IS NOT NULL \
                   AND m.kind <> 'dispatch') \
               AND NOT EXISTS ( \
                 SELECT 1 FROM machine_launches l JOIN machines m ON m.id = l.machine_id \
                 WHERE l.session_id = t.session_id AND m.revoked_at IS NOT NULL \
                   AND m.kind <> 'dispatch' \
                   AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = t.session_id)) \
               AND NOT EXISTS ( \
                 SELECT 1 FROM users tu WHERE tu.id = t.user_id \
                   AND (tu.revoked_at IS NOT NULL OR tu.disabled_at IS NOT NULL)) \
               AND (t.user_id IS NULL OR EXISTS ( \
                 SELECT 1 FROM accounts acc \
                  WHERE acc.id = a.account_id \
                    AND (acc.user_id = t.user_id OR EXISTS ( \
                        SELECT 1 FROM resource_shares rs \
                         WHERE rs.resource_type = 'account' AND rs.resource_id = acc.id \
                           AND rs.grantee_id = t.user_id AND rs.revoked_at IS NULL))))",
    )
    .bind(hash)
    .bind(service_tokens)
    .fetch_optional(pool)
    .await
}

#[derive(serde::Deserialize)]
pub struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    /// Anthropic's token response names the organization the credential
    /// belongs to; the limit-reset endpoint is addressed by that uuid.
    #[serde(default)]
    organization: Option<OrganizationRef>,
}

#[derive(serde::Deserialize)]
pub struct OrganizationRef {
    #[serde(default)]
    pub uuid: Option<String>,
}

/// Exchange the refresh token for a fresh access token and persist the rotated
/// pair, under the account's cross-replica refresh lock. Returns the new access
/// token.
pub async fn refresh_account(
    state: &impl CredentialContext,
    acct: &Account,
) -> Result<String, StatusCode> {
    if acct.is_static() {
        return acct.access_token.clone().ok_or(StatusCode::BAD_GATEWAY);
    }
    let refresh_token = acct.refresh_token.as_deref().ok_or(StatusCode::BAD_GATEWAY)?;
    if REFRESH_REJECTIONS.recently_rejected(acct.id, &sha256(refresh_token), Instant::now()) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let tx = lock_refresh(state, acct.id).await?;
    Box::pin(refresh_locked(state, tx, acct)).await
}

fn sha256(token: &str) -> String {
    cctui_server_kernel::auth::sha256_hex(token)
}

/// Serializes refreshes of one account across replicas: refresh tokens are
/// single-use, so two replicas spending the same one lose the account.
async fn lock_refresh(state: &impl CredentialContext, id: Uuid) -> Result<RefreshLock, StatusCode> {
    let locked = async {
        let mut tx = state.pool().begin().await?;
        sqlx::query("SET LOCAL lock_timeout = '30s'").execute(&mut *tx).await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('oauth_refresh'), hashtext($1::uuid::text))",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        Ok::<_, sqlx::Error>(tx)
    };
    locked.await.map_err(|e| {
        tracing::error!(account = %id, "oauth refresh lock failed: {e}");
        StatusCode::SERVICE_UNAVAILABLE
    })
}

async fn refresh_locked(
    state: &impl CredentialContext,
    tx: RefreshLock,
    acct: &Account,
) -> Result<String, StatusCode> {
    let refresh_token = acct.refresh_token.clone().ok_or(StatusCode::BAD_GATEWAY)?;
    let exchange = Exchange {
        request: refresh_request(state, acct, &refresh_token)?,
        tx,
        pool: state.pool().clone(),
        key: state.vault_key(),
        account: acct.id,
        refresh_token: refresh_token.clone(),
    };
    // On its own task: a caller that goes away must not drop the exchange between
    // the provider rotating the pair and the save.
    let running = RUNNING_REFRESHES.begin();
    let task = async move {
        let result = exchange.run().await;
        drop(running);
        result
    };
    let exchanged = tokio::spawn(task.in_current_span()).await.map_err(|e| {
        tracing::error!(account = %acct.id, "oauth refresh task failed: {e}");
        StatusCode::BAD_GATEWAY
    })??;
    match exchanged {
        Exchanged::Refused { mut tx, status, error } => {
            rejected(state, &mut tx, acct, &refresh_token, status, &error).await
        }
        Exchanged::Rotated(rotated) => Ok(rotated.access_token),
    }
}

static RUNNING_REFRESHES: LazyLock<RunningRefreshes> = LazyLock::new(RunningRefreshes::default);

/// How many token refreshes are between their request and the save.
#[derive(Default)]
struct RunningRefreshes(tokio::sync::watch::Sender<usize>);

/// One running refresh, counted until it is dropped.
pub struct RunningRefresh(&'static RunningRefreshes);

impl RunningRefreshes {
    fn begin(&'static self) -> RunningRefresh {
        self.0.send_modify(|n| *n += 1);
        RunningRefresh(self)
    }
}

impl Drop for RunningRefresh {
    fn drop(&mut self) {
        self.0.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// Count a refresh as running without starting one.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn begin_refresh() -> RunningRefresh {
    RUNNING_REFRESHES.begin()
}

/// Wait up to `limit` for the running token refreshes; `false` when one is left.
///
/// The provider has already spent the old refresh token, so a server that stops
/// before the save would lose the account's login.
pub async fn finish_refreshes(limit: Duration) -> bool {
    let mut running = RUNNING_REFRESHES.0.subscribe();
    tokio::time::timeout(limit, running.wait_for(|n| *n == 0)).await.is_ok()
}

/// The transaction that holds an account's refresh lock.
type RefreshLock = sqlx::Transaction<'static, sqlx::Postgres>;

/// One spending of a refresh token, with everything it needs to outlive its caller.
struct Exchange {
    request: reqwest::RequestBuilder,
    tx: RefreshLock,
    pool: sqlx::PgPool,
    key: Vec<u8>,
    account: Uuid,
    refresh_token: String,
}

enum Exchanged {
    /// The new pair, already saved.
    Rotated(Rotated),
    /// The lock is still held.
    Refused { tx: RefreshLock, status: StatusCode, error: String },
}

struct Rotated {
    access_token: String,
    spent_refresh: String,
    enc_access: String,
    enc_refresh: Option<String>,
    expires_at: Option<chrono::DateTime<Utc>>,
    organization: Option<String>,
}

/// Anthropic refreshes with a JSON body; OpenAI/Codex with a form-encoded body (matches the
/// codex CLI + `CLIProxyAPI`).
fn refresh_request(
    state: &impl CredentialContext,
    acct: &Account,
    refresh_token: &str,
) -> Result<reqwest::RequestBuilder, StatusCode> {
    match acct.provider.as_str() {
        "anthropic" => {
            let body = serde_json::json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": anthropic_client_id(),
            });
            Ok(state.http_client().post(state.anthropic_token_url()).json(&body))
        }
        "openai" => {
            let form = [
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", &openai_client_id()),
                ("scope", "openid profile email"),
            ];
            Ok(state.http_client().post(state.openai_token_url()).form(&form))
        }
        _ => Err(StatusCode::BAD_GATEWAY),
    }
}

impl Exchange {
    async fn run(self) -> Result<Exchanged, StatusCode> {
        let Self { request, tx, pool, key, account, refresh_token } = self;
        let resp = request.send().await.map_err(|e| {
            tracing::error!(%account, "oauth refresh transport error: {e}");
            StatusCode::BAD_GATEWAY
        })?;
        if !resp.status().is_success() {
            let status = resp.status();
            // Only the OAuth error code is read from the body, never echoed whole.
            let error = resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|b| b.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned());
            return Ok(Exchanged::Refused { tx, status, error });
        }
        let tok: TokenResponse = resp.json().await.map_err(|e| {
            tracing::error!(%account, "oauth refresh decode error: {e}");
            StatusCode::BAD_GATEWAY
        })?;
        let rotated = Rotated {
            enc_access: cctui_crypto::encrypt(&tok.access_token, &key),
            enc_refresh: tok.refresh_token.as_deref().map(|r| cctui_crypto::encrypt(r, &key)),
            expires_at: tok.expires_in.map(|s| Utc::now() + chrono::Duration::seconds(s)),
            organization: tok.organization.and_then(|o| o.uuid),
            spent_refresh: refresh_token,
            access_token: tok.access_token,
        };
        persist_rotated(&pool, &key, tx, account, &rotated).await;
        Ok(Exchanged::Rotated(rotated))
    }
}

/// A refusal is terminal only when the stored refresh token is still the one
/// refused: a different one means the account was rotated or reconnected.
async fn rejected(
    state: &impl CredentialContext,
    conn: &mut sqlx::PgConnection,
    acct: &Account,
    refresh_token: &str,
    status: StatusCode,
    error: &str,
) -> Result<String, StatusCode> {
    tracing::error!(account = %acct.id, %status, error, "oauth refresh rejected");
    if refresh_refusal_is_passing(status.as_u16()) {
        REFRESH_PAUSES.record(acct.id, sha256(refresh_token), Instant::now());
    }
    if !refresh_rejection_is_terminal(status.as_u16()) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    if let Some(stored) = reload_with(&mut *conn, &state.vault_key(), acct.id).await
        && stored.refresh_token.as_deref().is_some_and(|t| t != refresh_token)
    {
        let fresh =
            access_token_is_fresh(stored.access_token.as_deref(), stored.expires_at, Utc::now());
        return match (fresh, stored.access_token) {
            // Another refresh already stored a fresh pair.
            (true, Some(access)) => Ok(access),
            _ => Err(StatusCode::BAD_GATEWAY),
        };
    }
    REFRESH_REJECTIONS.record(acct.id, sha256(refresh_token), Instant::now());
    super::health::flag_account_reauth(
        state,
        acct.id,
        &format!(
            "OAuth refresh rejected (HTTP {}, {error}): reconnect the account",
            status.as_u16()
        ),
    );
    state.account_signed_out(acct.id);
    Err(StatusCode::BAD_GATEWAY)
}

const SAVE_RETRY_BACKOFF: [Duration; 3] =
    [Duration::from_millis(250), Duration::from_secs(1), Duration::from_secs(3)];

/// The provider already spent the old refresh token, so the rotated pair is
/// retried on fresh connections rather than dropped.
async fn persist_rotated(
    pool: &sqlx::PgPool,
    key: &[u8],
    mut tx: RefreshLock,
    id: Uuid,
    rotated: &Rotated,
) {
    let mut saved = match store_rotated(&mut tx, key, id, rotated).await {
        Ok(stored) => tx.commit().await.map(|()| stored),
        Err(e) => {
            drop(tx);
            Err(e)
        }
    };
    for delay in SAVE_RETRY_BACKOFF {
        let Err(e) = &saved else { break };
        tracing::warn!(account = %id, "persist refreshed token failed, retrying: {e}");
        tokio::time::sleep(delay).await;
        let attempt = async {
            let mut tx = pool.begin().await?;
            let stored = store_rotated(&mut tx, key, id, rotated).await?;
            tx.commit().await.map(|()| stored)
        };
        saved = attempt.await;
    }
    match saved {
        Ok(true) => tracing::info!(account = %id, "refreshed oauth access token"),
        Ok(false) => {
            tracing::info!(account = %id, "kept a refresh token stored during the refresh");
        }
        Err(e) => tracing::error!(account = %id, "persist refreshed token failed: {e}"),
    }
}

/// Compare-and-swap on the spent refresh token: a pair stored since (a
/// reconnect) is newer and kept, with its organization; `false` then.
async fn store_rotated(
    conn: &mut sqlx::PgConnection,
    key: &[u8],
    id: Uuid,
    rotated: &Rotated,
) -> sqlx::Result<bool> {
    let stored: Option<Option<String>> = sqlx::query_scalar(
        "SELECT encrypted_refresh_token FROM account_providers WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let current = stored.flatten().and_then(|e| cctui_crypto::decrypt(&e, key));
    if current.is_some_and(|c| c != rotated.spent_refresh) {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE account_providers SET encrypted_access_token = $2, \
                encrypted_refresh_token = COALESCE($3, encrypted_refresh_token), \
                expires_at = $4, \
                organization_uuid = COALESCE($5, organization_uuid) WHERE id = $1",
    )
    .bind(id)
    .bind(&rotated.enc_access)
    .bind(&rotated.enc_refresh)
    .bind(rotated.expires_at)
    .bind(&rotated.organization)
    .execute(&mut *conn)
    .await?;
    Ok(true)
}

/// How long a refresh token the provider refused is not sent again. An idle
/// account is still polled for usage every few seconds; without this every poll
/// replays the same dead token against the provider's token endpoint.
const REFRESH_REJECTION_BACKOFF: Duration = Duration::from_mins(10);

static REFRESH_REJECTIONS: LazyLock<RefreshRejections> = LazyLock::new(RefreshRejections::default);

/// How long forced refreshes pause after a 429 or 5xx of the token endpoint:
/// every request the provider answers with a 401 would ask it again.
const FORCED_REFRESH_PAUSE: Duration = Duration::from_secs(30);

/// Refresh tokens whose last use met a passing refusal. Only a forced refresh
/// waits for it: a token past its expiry has no other way to work again.
static REFRESH_PAUSES: LazyLock<RefreshRejections> = LazyLock::new(RefreshRejections::default);

/// Access tokens the provider refused right after a forced refresh issued them:
/// refreshing again would not help, so for a while it is not tried.
static REFUSED_FRESH_TOKENS: LazyLock<RefreshRejections> =
    LazyLock::new(RefreshRejections::default);

/// Note that `fresh`, a token a forced refresh just returned, was refused too.
pub fn hold_forced_refresh(account: Uuid, fresh: &str) {
    REFUSED_FRESH_TOKENS.record(account, sha256(fresh), Instant::now());
}

/// Whether a forced refresh for the refused token `rejected` is held back by
/// [`hold_forced_refresh`]. Any other token, a new login's included, is not.
#[must_use]
pub fn forced_refresh_held(account: Uuid, rejected: &str) -> bool {
    REFUSED_FRESH_TOKENS.recently_rejected(account, &sha256(rejected), Instant::now())
}

/// A 400 (`invalid_grant`: revoked, rotated elsewhere or expired) or 401 from
/// the token endpoint will not heal on retry; a 429 or 5xx might.
#[must_use]
pub const fn refresh_rejection_is_terminal(status: u16) -> bool {
    matches!(status, 400 | 401)
}

/// A 429 or 5xx from the token endpoint says nothing about the refresh token.
#[must_use]
pub const fn refresh_refusal_is_passing(status: u16) -> bool {
    matches!(status, 429 | 500..=599)
}

/// Refresh tokens the provider refused, by account, keyed on the token's
/// fingerprint so a reconnect (a new token) is tried at once.
#[derive(Default)]
pub struct RefreshRejections(DashMap<Uuid, (String, Instant)>);

impl RefreshRejections {
    pub fn record(&self, account: Uuid, fingerprint: String, at: Instant) {
        self.0.insert(account, (fingerprint, at));
    }

    #[must_use]
    pub fn recently_rejected(&self, account: Uuid, fingerprint: &str, now: Instant) -> bool {
        self.rejected_within(REFRESH_REJECTION_BACKOFF, account, fingerprint, now)
    }

    fn rejected_within(
        &self,
        hold: Duration,
        account: Uuid,
        fingerprint: &str,
        now: Instant,
    ) -> bool {
        self.0
            .get(&account)
            .is_some_and(|r| r.0 == fingerprint && now.saturating_duration_since(r.1) < hold)
    }
}

/// Persist the organization uuid a profile payload named. Best-effort.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %id))]
pub async fn remember_organization_uuid(state: &impl CredentialContext, id: Uuid, org: &str) {
    if let Err(e) = sqlx::query(
        "UPDATE account_providers SET organization_uuid = $2 \
         WHERE id = $1 AND organization_uuid IS DISTINCT FROM $2",
    )
    .bind(id)
    .bind(org)
    .execute(state.pool())
    .await
    {
        tracing::warn!(account = %id, "persist organization uuid failed: {e}");
    }
}

/// A NULL expiry counts as stale (not fresh-forever) so an unbounded OAuth
/// token is refreshed rather than forwarded until it dies upstream and 401s the
/// whole account.
#[must_use]
pub fn access_token_is_fresh(
    access_token: Option<&str>,
    expires_at: Option<chrono::DateTime<Utc>>,
    now: chrono::DateTime<Utc>,
) -> bool {
    access_token.is_some_and(|t| !t.is_empty())
        && expires_at.is_some_and(|exp| exp > now + chrono::Duration::seconds(REFRESH_SKEW_SECS))
}

/// A valid access token for the account, refreshed if absent or near expiry.
///
/// Serialized per account, in process and across replicas, so concurrent
/// sessions don't double-refresh a single-use refresh token.
pub async fn current_access_token(
    state: &impl CredentialContext,
    acct: &Account,
) -> Result<String, StatusCode> {
    if acct.is_static() {
        return acct.access_token.clone().filter(|t| !t.is_empty()).ok_or(StatusCode::UNAUTHORIZED);
    }
    let fresh = access_token_is_fresh(acct.access_token.as_deref(), acct.expires_at, Utc::now());
    if let (true, Some(t)) = (fresh, &acct.access_token) {
        return Ok(t.clone());
    }

    refresh_unless_stored(state, acct, None).await
}

/// A new access token after the provider refused `rejected` before its expiry.
///
/// One another request already stored is adopted, otherwise the refresh token
/// is spent. Serialized like [`current_access_token`].
pub async fn refresh_after_rejection(
    state: &impl CredentialContext,
    acct: &Account,
    rejected: &str,
) -> Result<String, StatusCode> {
    if acct.is_static() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    refresh_unless_stored(state, acct, Some(rejected)).await
}

async fn refresh_unless_stored(
    state: &impl CredentialContext,
    acct: &Account,
    rejected: Option<&str>,
) -> Result<String, StatusCode> {
    let lock = state
        .account_locks()
        .entry(acct.id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let _guard = lock.lock().await;
    let mut tx = lock_refresh(state, acct.id).await?;

    // Re-read under the lock: another task or replica may have just refreshed.
    let reloaded = reload_with(&mut *tx, &state.vault_key(), acct.id).await;
    let current = reloaded.as_ref().unwrap_or(acct);
    if let Some(t) = current.access_token.as_deref().filter(|t| {
        Some(*t) != rejected && access_token_is_fresh(Some(t), current.expires_at, Utc::now())
    }) {
        return Ok(t.to_owned());
    }
    let spent = sha256(current.refresh_token.as_deref().ok_or(StatusCode::BAD_GATEWAY)?);
    let now = Instant::now();
    let paused = rejected.is_some()
        && REFRESH_PAUSES.rejected_within(FORCED_REFRESH_PAUSE, acct.id, &spent, now);
    if paused || REFRESH_REJECTIONS.recently_rejected(acct.id, &spent, now) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Box::pin(refresh_locked(state, tx, current)).await
}

pub async fn reload_account(state: &impl CredentialContext, id: Uuid) -> Option<Account> {
    reload_with(state.pool(), &state.vault_key(), id).await
}

async fn reload_with<'e>(db: impl sqlx::PgExecutor<'e>, key: &[u8], id: Uuid) -> Option<Account> {
    let row: Option<ReloadRow> = sqlx::query_as(
        "SELECT provider, encrypted_access_token, encrypted_refresh_token, expires_at, \
                    provider_account_id, base_url, auth_scheme, provider_settings \
             FROM account_providers WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let (
        provider,
        enc_access,
        enc_refresh,
        expires_at,
        provider_account_id,
        base_url,
        auth_scheme,
        provider_settings,
    ) = row?;
    Some(Account {
        id,
        provider,
        access_token: enc_access.and_then(|e| cctui_crypto::decrypt(&e, key)),
        refresh_token: enc_refresh.and_then(|e| cctui_crypto::decrypt(&e, key)),
        expires_at,
        provider_account_id,
        base_url,
        auth_scheme,
        // Only the token-refresh and usage-fetch paths reload; soft limits run
        // off `resolve_account`. The usage fetch reads the billing key name.
        soft_limits: cctui_proto::api::soft_limit::SoftLimits::default(),
        usage_notices: cctui_proto::api::gateway::UsageNotices::default(),
        provider_settings,
        rate_limits: cctui_proto::api::gateway::RateLimits::default(),
    })
}

#[cfg(test)]
mod refresh_rejection_tests {
    use std::time::{Duration, Instant};

    use uuid::Uuid;

    use super::{
        FORCED_REFRESH_PAUSE, REFRESH_REJECTION_BACKOFF, RefreshRejections,
        refresh_refusal_is_passing, refresh_rejection_is_terminal,
    };

    #[test]
    fn only_bad_request_and_unauthorized_are_terminal() {
        assert!(refresh_rejection_is_terminal(400));
        assert!(refresh_rejection_is_terminal(401));
        for transient in [403, 408, 429, 500, 502, 503] {
            assert!(!refresh_rejection_is_terminal(transient), "{transient}");
        }
    }

    #[test]
    fn a_rejected_token_is_held_back_until_the_backoff_lapses() {
        let rejections = RefreshRejections::default();
        let account = Uuid::new_v4();
        let at = Instant::now();
        rejections.record(account, "dead".into(), at);
        assert!(rejections.recently_rejected(account, "dead", at + Duration::from_secs(5)));
        assert!(!rejections.recently_rejected(account, "dead", at + REFRESH_REJECTION_BACKOFF));
    }

    #[test]
    fn only_a_rate_limit_and_server_errors_pause_forced_refreshes() {
        for passing in [429, 500, 502, 503, 529] {
            assert!(refresh_refusal_is_passing(passing), "{passing}");
        }
        for other in [400, 401, 403] {
            assert!(!refresh_refusal_is_passing(other), "{other}");
        }
        let pauses = RefreshRejections::default();
        let account = Uuid::new_v4();
        let at = Instant::now();
        pauses.record(account, "live".into(), at);
        let held = |now| pauses.rejected_within(FORCED_REFRESH_PAUSE, account, "live", now);
        assert!(held(at + Duration::from_secs(29)));
        assert!(!held(at + FORCED_REFRESH_PAUSE));
    }

    #[test]
    fn a_new_token_or_another_account_is_tried_at_once() {
        let rejections = RefreshRejections::default();
        let account = Uuid::new_v4();
        let at = Instant::now();
        rejections.record(account, "dead".into(), at);
        assert!(!rejections.recently_rejected(account, "reconnected", at));
        assert!(!rejections.recently_rejected(Uuid::new_v4(), "dead", at));
    }
}

#[cfg(test)]
mod owner_revocation_tests {
    use uuid::Uuid;

    use super::account_row;

    #[tokio::test]
    async fn revoked_owner_session_token_is_not_resolved() {
        let Some(url) = cctui_server_kernel::test_support::db_url(
            "revoked_owner_session_token_is_not_resolved",
        ) else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let uid = Uuid::new_v4();
        let acct = Uuid::new_v4();
        let prov = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("revoke-gw-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'revoke-gw')")
            .bind(acct)
            .bind(uid)
            .execute(&pool)
            .await
            .expect("seed account");
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'anthropic', 'x', $3)",
        )
        .bind(prov)
        .bind(uid)
        .bind(acct)
        .execute(&pool)
        .await
        .expect("seed provider");
        let session = format!("revoke-gw-{uid}");
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir, user_id, adapter_id) \
             VALUES ($1, 'm1', '/w', $2, 'opencode')",
        )
        .bind(&session)
        .bind(uid)
        .execute(&pool)
        .await
        .expect("seed session");
        let hash = format!("revoke-gw-tok-{uid}");
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(&hash)
        .bind(&session)
        .bind(prov)
        .execute(&pool)
        .await
        .expect("seed token");

        assert!(account_row(&pool, &hash, true).await.unwrap().is_some(), "live owner resolves");
        assert!(
            account_row(&pool, &hash, false).await.unwrap().is_some(),
            "a session token resolves with service tokens off"
        );

        sqlx::query("UPDATE users SET disabled_at = now() WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_none(),
            "disabled owner is refused"
        );

        sqlx::query("UPDATE users SET disabled_at = NULL, revoked_at = now() WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_none(),
            "revoked owner is refused"
        );

        sqlx::query("UPDATE users SET revoked_at = NULL WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        cctui_server_kernel::store::tokens::revoke_by_user(&pool, uid).await.unwrap();
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_none(),
            "revoked token is refused"
        );

        sqlx::query("DELETE FROM session_tokens WHERE token_hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .ok();
        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&session).execute(&pool).await.ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    /// A service token has no session row: the disabled-user check must follow
    /// the user the token was minted for.
    #[tokio::test]
    async fn disabled_user_service_token_is_not_resolved() {
        let Some(url) = cctui_server_kernel::test_support::db_url(
            "disabled_user_service_token_is_not_resolved",
        ) else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let uid = Uuid::new_v4();
        let acct = Uuid::new_v4();
        let prov = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("svc-gw-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'svc-gw')")
            .bind(acct)
            .bind(uid)
            .execute(&pool)
            .await
            .expect("seed account");
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'anthropic', 'x', $3)",
        )
        .bind(prov)
        .bind(uid)
        .bind(acct)
        .execute(&pool)
        .await
        .expect("seed provider");
        let (token, row) =
            cctui_server_kernel::store::tokens::mint_service(&pool, uid, prov, "svc")
                .await
                .unwrap();
        let hash = cctui_server_kernel::auth::sha256_hex(&token);

        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_some(),
            "live service token resolves"
        );

        sqlx::query("UPDATE users SET disabled_at = now() WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_none(),
            "disabled user is refused"
        );

        sqlx::query("UPDATE users SET disabled_at = NULL WHERE id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_some(),
            "re-enabled user resolves"
        );

        assert!(
            cctui_server_kernel::store::tokens::revoke_service(&pool, acct, row.id).await.unwrap()
        );
        assert!(
            account_row(&pool, &hash, true).await.unwrap().is_none(),
            "revoked token is refused"
        );

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }
}

#[cfg(test)]
mod host_boundary_tests {
    use super::*;
    use cctui_server_kernel::test_support::spans::{CapturedSpan, SpanCapture};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Host {
        pool: sqlx::PgPool,
        client: reqwest::Client,
        locks: DashMap<Uuid, Arc<tokio::sync::Mutex<()>>>,
        reauth: DashMap<Uuid, ()>,
        told: std::sync::Mutex<Vec<&'static str>>,
        key_reads: AtomicUsize,
        token_url: String,
        service_tokens: bool,
    }

    impl CredentialContext for Host {
        fn pool(&self) -> &sqlx::PgPool {
            &self.pool
        }
        fn http_client(&self) -> &reqwest::Client {
            &self.client
        }
        fn account_locks(&self) -> &DashMap<Uuid, Arc<tokio::sync::Mutex<()>>> {
            &self.locks
        }
        fn account_reauth(&self) -> &DashMap<Uuid, ()> {
            &self.reauth
        }
        fn account_signed_out(&self, _: Uuid) {
            self.told.lock().unwrap().push("out");
        }
        fn account_signed_in(&self, _: Uuid) {
            self.told.lock().unwrap().push("in");
        }
        fn vault_key(&self) -> Vec<u8> {
            self.key_reads.fetch_add(1, Ordering::SeqCst);
            vec![42; 32]
        }
        fn openai_token_url(&self) -> String {
            self.token_url.clone()
        }
        fn service_tokens(&self) -> bool {
            self.service_tokens
        }
    }

    impl Host {
        fn new(pool: sqlx::PgPool, token_url: String) -> Self {
            cctui_tls::install_crypto_provider();
            Self {
                pool,
                token_url,
                client: reqwest::Client::builder().no_proxy().build().unwrap(),
                locks: DashMap::new(),
                reauth: DashMap::new(),
                told: std::sync::Mutex::default(),
                key_reads: AtomicUsize::new(0),
                service_tokens: true,
            }
        }
    }

    #[tokio::test]
    async fn the_gateway_refuses_a_service_token_with_service_tokens_off() {
        let Some(url) = cctui_server_kernel::test_support::db_url("gateway_service_tokens_switch")
        else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let (uid, acct, prov) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("svc-switch-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .expect("seed user");
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'svc-switch')")
            .bind(acct)
            .bind(uid)
            .execute(&pool)
            .await
            .expect("seed account");
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, $2, 'anthropic', 'x', $3)",
        )
        .bind(prov)
        .bind(uid)
        .bind(acct)
        .execute(&pool)
        .await
        .expect("seed provider");
        let (token, _) = cctui_server_kernel::store::tokens::mint_service(&pool, uid, prov, "svc")
            .await
            .unwrap();

        let mut host = Host::new(pool.clone(), "http://127.0.0.1:1/unused".into());
        let on = resolve_account(&host, &token).await.unwrap();
        assert_eq!(on.map(|a| a.id), Some(prov), "accepted with service_tokens on");
        host.service_tokens = false;
        assert!(
            resolve_account(&host, &token).await.unwrap().is_none(),
            "refused exactly like an unknown token with service_tokens off"
        );

        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    fn account(auth_scheme: &str) -> Account {
        Account {
            id: Uuid::new_v4(),
            provider: "openai".into(),
            access_token: Some("static-credential".into()),
            refresh_token: None,
            expires_at: None,
            provider_account_id: None,
            base_url: None,
            auth_scheme: auth_scheme.into(),
            soft_limits: cctui_proto::api::soft_limit::SoftLimits::default(),
            usage_notices: cctui_proto::api::gateway::UsageNotices::default(),
            provider_settings: None,
            rate_limits: cctui_proto::api::gateway::RateLimits::default(),
        }
    }

    #[tokio::test]
    async fn static_credentials_need_neither_database_nor_vault_nor_refresh() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused")
            .unwrap();
        pool.close().await;
        let host = Host::new(pool, "http://127.0.0.1:1/unused".into());
        for scheme in ["api_key", "bearer"] {
            let mut acct = account(scheme);
            assert_eq!(current_access_token(&host, &acct).await.unwrap(), "static-credential");
            assert_eq!(refresh_account(&host, &acct).await.unwrap(), "static-credential");
            acct.access_token = None;
            assert_eq!(current_access_token(&host, &acct).await, Err(StatusCode::UNAUTHORIZED));
        }
        assert_eq!(host.key_reads.load(Ordering::SeqCst), 0);
        assert!(host.locks.is_empty());
    }

    async fn provider_pool(test_name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(test_name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path = pg_temp").execute(conn).await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        sqlx::query("CREATE TEMP TABLE account_providers (LIKE public.account_providers INCLUDING DEFAULTS INCLUDING GENERATED)")
            .execute(&pool).await.unwrap();
        Some(pool)
    }

    async fn token(
        axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
        axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
    ) -> axum::Json<serde_json::Value> {
        assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
        assert_eq!(form.get("refresh_token").map(String::as_str), Some("old-refresh"));
        calls.fetch_add(1, Ordering::SeqCst);
        axum::Json(serde_json::json!({
            "access_token": "fresh-access", "refresh_token": "rotated-refresh", "expires_in": 3600,
        }))
    }

    #[tokio::test]
    async fn concurrent_refreshes_rotate_once_without_workspace_storage() {
        let Some(pool) = provider_pool("core_concurrent_refresh").await else { return };
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/token", axum::routing::post(token))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool, token_url);
        let mut acct = account("oauth");
        acct.access_token = None;
        acct.refresh_token = Some("old-refresh".into());
        sqlx::query("INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, encrypted_refresh_token)
            VALUES ($1, $2, $3, 'openai', 'oauth', $4)")
            .bind(acct.id).bind(Uuid::new_v4()).bind(Uuid::new_v4())
            .bind(cctui_crypto::encrypt("old-refresh", &[42; 32]))
            .execute(&host.pool).await.unwrap();
        let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(current_access_token(&host, &acct), current_access_token(&host, &acct))
        })
        .await
        .expect("refresh must not deadlock");
        assert_eq!(first.unwrap(), "fresh-access");
        assert_eq!(second.unwrap(), "fresh-access");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let persisted = reload_account(&host, acct.id).await.unwrap();
        assert_eq!(persisted.access_token.as_deref(), Some("fresh-access"));
        assert_eq!(persisted.refresh_token.as_deref(), Some("rotated-refresh"));
        assert!(access_token_is_fresh(
            persisted.access_token.as_deref(),
            persisted.expires_at,
            Utc::now()
        ));
        server.abort();
        host.pool.close().await;
    }
    #[tokio::test]
    async fn rejected_refresh_is_flagged_and_backed_off_without_workspace_storage() {
        let Some(pool) = provider_pool("core_refresh_reauth").await else { return };
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post({
                let calls = calls.clone();
                move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async {
                        (
                            StatusCode::BAD_REQUEST,
                            axum::Json(serde_json::json!({"error": "invalid_grant"})),
                        )
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool, token_url);
        let mut acct = account("oauth");
        acct.access_token = None;
        acct.refresh_token = Some("rejected-refresh".into());
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider)
            VALUES ($1, $2, $3, 'openai')",
        )
        .bind(acct.id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .execute(&host.pool)
        .await
        .unwrap();
        for _ in 0..2 {
            assert_eq!(refresh_account(&host, &acct).await, Err(StatusCode::BAD_GATEWAY));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a rejected token is not replayed");
        assert!(host.reauth.contains_key(&acct.id));
        let error = wait_for_reauth(&host, acct.id, true).await.unwrap();
        assert!(error.contains("invalid_grant"));
        assert_eq!(*host.told.lock().unwrap(), ["out"]);
        super::super::health::flag_account_reauth(&host, acct.id, "redundant");
        let stored: Option<String> =
            sqlx::query_scalar("SELECT last_auth_error FROM account_providers WHERE id = $1")
                .bind(acct.id)
                .fetch_one(&host.pool)
                .await
                .unwrap();
        assert_eq!(stored.as_deref(), Some(error.as_str()));
        super::super::health::clear_account_reauth(&host, acct.id);
        assert!(!host.reauth.contains_key(&acct.id));
        assert!(wait_for_reauth(&host, acct.id, false).await.is_none());
        assert_eq!(*host.told.lock().unwrap(), ["out", "in"]);
        server.abort();
        host.pool.close().await;
    }

    #[tokio::test]
    async fn a_passing_refusal_pauses_forced_refreshes_only() {
        let Some(pool) = provider_pool("core_refresh_pause").await else { return };
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post({
                let calls = calls.clone();
                move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::TOO_MANY_REQUESTS }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool, token_url);
        let acct = account("oauth");
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, \
                 encrypted_access_token, encrypted_refresh_token) \
             VALUES ($1, $2, $3, 'openai', 'oauth', $4, $5)",
        )
        .bind(acct.id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(cctui_crypto::encrypt("revoked-access", &[42; 32]))
        .bind(cctui_crypto::encrypt("busy-refresh", &[42; 32]))
        .execute(&host.pool)
        .await
        .unwrap();

        for _ in 0..3 {
            let refused = refresh_after_rejection(&host, &acct, "revoked-access").await;
            assert_eq!(refused, Err(StatusCode::BAD_GATEWAY));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the endpoint is left alone for a while");

        assert!(current_access_token(&host, &acct).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "a token past its expiry is still refreshed");

        sqlx::query("UPDATE account_providers SET encrypted_refresh_token = $2 WHERE id = $1")
            .bind(acct.id)
            .bind(cctui_crypto::encrypt("new-login", &[42; 32]))
            .execute(&host.pool)
            .await
            .unwrap();
        assert!(refresh_after_rejection(&host, &acct, "revoked-access").await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3, "a new login is tried at once");
        assert!(host.told.lock().unwrap().is_empty(), "a busy provider signed nobody out");
        server.abort();
        host.pool.close().await;
    }

    #[tokio::test]
    async fn a_reloaded_account_names_its_billing_key() {
        let Some(pool) = provider_pool("core_reload_provider_settings").await else { return };
        let host = Host::new(pool, "http://127.0.0.1:1/unused".into());
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, \
                 provider_settings) \
             VALUES ($1, $2, $3, 'fireworks', 'bearer', $4)",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(serde_json::json!({ "billing_api_key_name": "cctui" }))
        .execute(&host.pool)
        .await
        .unwrap();

        let acct = reload_account(&host, id).await.unwrap();
        let settings = super::super::FireworksSettings::resolve(acct.provider_settings.as_ref());
        assert_eq!(
            settings.billing_api_key_name.as_deref(),
            Some("cctui"),
            "the usage read reconciles against this key's billing"
        );
        host.pool.close().await;
    }

    /// Account and text of this crate's own log lines.
    fn logged(logs: &SpanCapture) -> Vec<(String, String)> {
        let field = |line: &CapturedSpan, name| line.field(name).unwrap_or_default().to_owned();
        logs.events()
            .iter()
            .filter(|line| line.target.starts_with(env!("CARGO_CRATE_NAME")))
            .map(|line| (field(line, "account"), field(line, "message")))
            .collect()
    }

    async fn organization(pool: &sqlx::PgPool, id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT organization_uuid FROM account_providers WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn slow_token(
        axum::extract::State(calls): axum::extract::State<Arc<AtomicUsize>>,
        axum::Form(form): axum::Form<std::collections::HashMap<String, String>>,
    ) -> axum::Json<serde_json::Value> {
        assert_eq!(form.get("refresh_token").map(String::as_str), Some("old-refresh"));
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(300)).await;
        axum::Json(serde_json::json!({
            "access_token": "fresh-access", "refresh_token": "rotated-refresh", "expires_in": 3600,
            "organization": { "uuid": "fresh-org" },
        }))
    }

    async fn seed_shared_provider(pool: &sqlx::PgPool, refresh: &str) -> (Uuid, Uuid) {
        let (uid, acct, prov) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("replica-refresh-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'replica-refresh')")
            .bind(acct)
            .bind(uid)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO account_providers \
                 (id, user_id, account_id, provider, auth_scheme, encrypted_refresh_token) \
             VALUES ($1, $2, $3, 'openai', 'oauth', $4)",
        )
        .bind(prov)
        .bind(uid)
        .bind(acct)
        .bind(cctui_crypto::encrypt(refresh, &[42; 32]))
        .execute(pool)
        .await
        .unwrap();
        (uid, prov)
    }

    #[tokio::test]
    async fn two_replicas_spend_a_refresh_token_once() {
        let Some(url) = cctui_server_kernel::test_support::db_url("gateway_replica_refresh") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (uid, prov) = seed_shared_provider(&pool, "old-refresh").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/token", axum::routing::post(slow_token))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (a, b) =
            (Host::new(pool.clone(), token_url.clone()), Host::new(pool.clone(), token_url));
        let mut acct = account("oauth");
        acct.id = prov;
        acct.access_token = None;
        acct.refresh_token = Some("old-refresh".into());

        let (first, second) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(current_access_token(&a, &acct), current_access_token(&b, &acct))
        })
        .await
        .expect("cross-replica refresh must not deadlock");
        assert_eq!(first.unwrap(), "fresh-access");
        assert_eq!(second.unwrap(), "fresh-access");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the refresh token is spent once");
        assert!(a.reauth.is_empty() && b.reauth.is_empty());
        let stored = reload_account(&a, prov).await.unwrap();
        assert_eq!(stored.refresh_token.as_deref(), Some("rotated-refresh"));
        server.abort();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn a_caller_that_goes_away_mid_refresh_does_not_lose_the_rotated_pair() {
        let Some(url) = cctui_server_kernel::test_support::db_url("gateway_dropped_refresh") else {
            return;
        };
        let logs = SpanCapture::default();
        let _capturing = logs.install();
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (uid, prov) = seed_shared_provider(&pool, "old-refresh").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/token", axum::routing::post(slow_token))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool.clone(), token_url);
        let mut acct = account("oauth");
        acct.id = prov;
        acct.access_token = None;
        acct.refresh_token = Some("old-refresh".into());

        let spent = async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            token = current_access_token(&host, &acct) => {
                panic!("the refresh ended before its caller left: {token:?}")
            }
            () = spent => {}
        }

        let next =
            tokio::time::timeout(Duration::from_secs(10), current_access_token(&host, &acct))
                .await
                .expect("the next caller must not hang");
        assert_eq!(next.unwrap(), "fresh-access", "the next caller finds the saved pair");
        assert!(finish_refreshes(Duration::from_secs(10)).await);
        assert_eq!(organization(&pool, prov).await.as_deref(), Some("fresh-org"));
        let refreshed = (prov.to_string(), "refreshed oauth access token".to_owned());
        assert_eq!(logged(&logs), [refreshed]);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the spent token is not sent again");
        let stored = reload_account(&host, prov).await.unwrap();
        assert_eq!(stored.refresh_token.as_deref(), Some("rotated-refresh"));
        server.abort();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn the_stop_waits_until_a_refresh_without_a_caller_is_saved() {
        let Some(url) = cctui_server_kernel::test_support::db_url("gateway_refresh_at_stop") else {
            return;
        };
        let pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await.unwrap();
        let (uid, prov) = seed_shared_provider(&pool, "old-refresh").await;
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route("/token", axum::routing::post(slow_token))
            .with_state(calls.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool.clone(), token_url.clone());
        let mut acct = account("oauth");
        acct.id = prov;
        acct.access_token = None;
        acct.refresh_token = Some("old-refresh".into());

        let spent = async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            token = current_access_token(&host, &acct) => {
                panic!("the refresh ended before its caller left: {token:?}")
            }
            () = spent => {}
        }

        assert!(!finish_refreshes(Duration::from_millis(1)).await, "the wait is bounded");
        assert!(finish_refreshes(Duration::from_secs(10)).await);
        let stored = reload_account(&host, prov).await.unwrap();
        assert_eq!(stored.refresh_token.as_deref(), Some("rotated-refresh"));

        // The next server read the account before the save.
        let next_pool =
            sqlx::postgres::PgPoolOptions::new().max_connections(2).connect(&url).await.unwrap();
        let next = Host::new(next_pool, token_url);
        assert_eq!(current_access_token(&next, &acct).await.unwrap(), "fresh-access");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the spent token is not sent again");
        assert!(next.reauth.is_empty(), "the login stands");
        server.abort();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
    }

    #[tokio::test]
    async fn a_refusal_after_a_rotation_elsewhere_adopts_the_stored_pair() {
        let Some(pool) = provider_pool("core_refresh_adopts_rotation").await else { return };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/token",
            axum::routing::post(|| async {
                (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({"error": "invalid_grant"})))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = Host::new(pool, token_url);
        let mut acct = account("oauth");
        acct.access_token = None;
        acct.refresh_token = Some("spent-refresh".into());
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider, auth_scheme, \
                 encrypted_access_token, encrypted_refresh_token, expires_at) \
             VALUES ($1, $2, $3, 'openai', 'oauth', $4, $5, now() + interval '1 hour')",
        )
        .bind(acct.id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(cctui_crypto::encrypt("winner-access", &[42; 32]))
        .bind(cctui_crypto::encrypt("winner-refresh", &[42; 32]))
        .execute(&host.pool)
        .await
        .unwrap();

        assert_eq!(refresh_account(&host, &acct).await.unwrap(), "winner-access");
        assert!(host.reauth.is_empty(), "a rotated account is not flagged for reauth");
        server.abort();
        host.pool.close().await;
    }

    #[tokio::test]
    async fn a_pair_stored_during_the_refresh_is_kept() {
        let Some(pool) = provider_pool("core_refresh_cas").await else { return };
        let id = Uuid::new_v4();
        let key = [42; 32];
        sqlx::query(
            "INSERT INTO account_providers (id, user_id, account_id, provider, \
                 encrypted_refresh_token) VALUES ($1, $2, $3, 'openai', $4)",
        )
        .bind(id)
        .bind(Uuid::new_v4())
        .bind(Uuid::new_v4())
        .bind(cctui_crypto::encrypt("reconnected-refresh", &key))
        .execute(&pool)
        .await
        .unwrap();
        let rotated = Rotated {
            access_token: "late-access".into(),
            spent_refresh: "spent-refresh".into(),
            enc_access: cctui_crypto::encrypt("late-access", &key),
            enc_refresh: Some(cctui_crypto::encrypt("late-refresh", &key)),
            expires_at: None,
            organization: Some("late-org".into()),
        };
        let logs = SpanCapture::default();
        let _capturing = logs.install();
        let tx = pool.begin().await.unwrap();
        persist_rotated(&pool, &key, tx, id, &rotated).await;
        let stored = reload_with(&pool, &key, id).await.unwrap();
        assert_eq!(stored.refresh_token.as_deref(), Some("reconnected-refresh"));
        assert_eq!(stored.access_token, None);
        assert_eq!(organization(&pool, id).await, None, "the reconnected login's own");
        let kept = (id.to_string(), "kept a refresh token stored during the refresh".to_owned());
        assert_eq!(logged(&logs), std::slice::from_ref(&kept));

        let rotated = Rotated { spent_refresh: "reconnected-refresh".into(), ..rotated };
        let tx = pool.begin().await.unwrap();
        persist_rotated(&pool, &key, tx, id, &rotated).await;
        let stored = reload_with(&pool, &key, id).await.unwrap();
        assert_eq!(stored.refresh_token.as_deref(), Some("late-refresh"));
        assert_eq!(stored.access_token.as_deref(), Some("late-access"));
        assert_eq!(organization(&pool, id).await.as_deref(), Some("late-org"));
        let refreshed = (id.to_string(), "refreshed oauth access token".to_owned());
        assert_eq!(logged(&logs), [kept, refreshed]);
    }

    async fn wait_for_reauth(host: &Host, id: Uuid, expected: bool) -> Option<String> {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (flagged, error): (bool, Option<String>) = sqlx::query_as(
                    "SELECT needs_reauth, last_auth_error FROM account_providers WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&host.pool)
                .await
                .unwrap();
                if flagged == expected {
                    return error;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("credential flag write must finish")
    }
}
