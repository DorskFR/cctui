//! `/api/v1/accounts` — account identities + provider credentials.
//!
//! An **account** is an identity (e.g. `personal`, `enterprise`): a name, an
//! owner, optional extra environment, and sharing grants. Each account holds
//! zero or more **providers** (`account_providers`, née `oauth_accounts`):
//! one credential per provider family (anthropic | openai | fireworks | google) — a
//! native OAuth subscription, a compatible endpoint, or a static provider key.
//! OAuth refresh tokens
//! are encrypted at rest with the vault key (`cctui_crypto`, same as
//! `api_keys`/`dispatchers`) and are **never** returned over the API —
//! list/get only ever surface provider/expiry/last-used + lightweight stats.
//! Accounts belong to the registering user and are visible/usable only by that
//! user (the `Human` route policy + `owner_filter`).

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use base64::Engine;
use cctui_telemetry::db::traced;
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use tracing::field::Empty;
use uuid::Uuid;

pub use cctui_proto::api::accounts::{
    AccountInfo, AccountModel, AccountUsage, AccountUsageEntry, CreateAccount, GrantShare,
    OAuthFinish, OAuthStartResponse, ProviderInfo, ProviderSpec, SettingsCatalogResponse,
    ShareInfo, UpdateAccount, UpdateProvider, UsageWindowView,
};

use crate::gateway;
use crate::gateway::limits::LimitContext;
use crate::gateway::usage::UsageContext;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::error::{AppError, err};
pub use cctui_server_kernel::headers::percent_encode as urlencoding;
use cctui_server_kernel::resource_owners::{Shareable, shareable_owner};

pub trait AccountsContext: UsageContext + LimitContext {}

/// How long a pending "Sign in with Claude" login stays valid.
pub const PENDING_OAUTH_TTL: Duration = Duration::minutes(10);

/// A pending "Sign in with Claude" login: the PKCE verifier we generated and the user it
/// belongs to.
///
/// Stored in `oauth_pending_logins` so start and finish may reach different replicas, and
/// deleted on finish (single-use). `account_id` carries an optional attach target: when set,
/// the finished credential lands as a provider under that existing account instead of
/// creating a new identity.
#[derive(Clone, sqlx::FromRow)]
pub struct PendingOAuthLogin {
    pub user_id: Uuid,
    pub provider: String,
    pub code_verifier: String,
    pub account_id: Option<Uuid>,
}

/// Resolve which user an account operation targets.
///
/// A user token always acts as itself; the env admin token has no user identity, so it must
/// name the owner explicitly (`user_id` in the request). This is what lets an admin-authed
/// webui run the "Sign in with Claude/ChatGPT" flows instead of bouncing off "user token
/// required".
pub fn resolve_owner(
    ctx: &AuthContext,
    explicit: Option<Uuid>,
) -> Result<Uuid, (StatusCode, Json<serde_json::Value>)> {
    if ctx.is_admin() {
        explicit.ok_or_else(|| {
            err(StatusCode::BAD_REQUEST, "user_id required when using the admin token")
        })
    } else {
        Ok(ctx.user_id)
    }
}

/// Seed catalog for a new `fireworks` provider.
///
/// DATA, not policy: it is written to the row at create and fully editable afterwards — no
/// spawn, dispatch, entrypoint, or worker path may hardcode a model id.
#[must_use]
pub fn fireworks_default_models() -> serde_json::Value {
    serde_json::json!([{
        "model": "accounts/fireworks/models/kimi-k3",
        "label": "Kimi K3",
        "price_input_per_mtok": 3.0,
        "price_cached_input_per_mtok": 0.3,
        "price_output_per_mtok": 15.0,
        "context_length": 1_048_576,
    }])
}

/// Seed catalog for a new `google` provider: data on the row, fully editable.
#[must_use]
pub fn google_default_models() -> serde_json::Value {
    serde_json::json!([{
        "model": "gemini-2.5-pro",
        "label": "Gemini 2.5 Pro",
        "price_input_per_mtok": 1.25,
        "price_cached_input_per_mtok": 0.31,
        "price_output_per_mtok": 10.0,
        "context_length": 1_048_576,
    }, {
        "model": "gemini-2.5-flash",
        "label": "Gemini 2.5 Flash",
        "price_input_per_mtok": 0.3,
        "price_cached_input_per_mtok": 0.075,
        "price_output_per_mtok": 2.5,
        "context_length": 1_048_576,
    }])
}

/// Identity-row projection (`accounts` + owner name); providers are attached
/// separately from [`PROVIDER_SELECT`].
#[derive(Debug, sqlx::FromRow)]
pub struct AccountRow {
    id: Uuid,
    name: String,
    emoji: Option<String>,
    user_id: Uuid,
    user_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    /// Encrypted extra-env blob; decrypted to NAMES only for the API.
    env_json: Option<String>,
    pool_eligible: bool,
    pool_weight: f32,
}

impl AccountRow {
    #[must_use]
    pub fn into_info(self, providers: Vec<ProviderInfo>, key: &[u8]) -> AccountInfo {
        let env_names = env_names_from_enc(self.env_json.as_deref(), key);
        AccountInfo {
            id: self.id,
            name: self.name,
            emoji: self.emoji,
            user_id: self.user_id,
            user_name: self.user_name,
            pool_eligible: self.pool_eligible,
            pool_weight: self.pool_weight,
            created_at: self.created_at,
            updated_at: self.updated_at,
            providers,
            env_names,
        }
    }
}

/// Shared SELECT for [`ProviderInfo`]: per-provider token totals + a rough USD cost
/// estimate.
///
/// Totals are read from `account_provider_usage_totals`, kept per provider and model by
/// triggers on `session_usage_totals` and `session_tokens`, so a read costs a few rows
/// per provider whatever the history. `SUM()` over bigint returns NUMERIC, so cast back
/// to bigint for the i64 columns. Cost uses a per-provider blended per-million rate
/// (input/output/cache weighted), or the declared per-model prices for fireworks and
/// google: an estimate, not a meter. Append a `WHERE`/`ORDER BY` clause before use.
macro_rules! provider_select {
    () => {
        "SELECT p.id, p.account_id, p.provider, p.family, p.models, p.model_aliases, \
            p.managed, p.base_url, p.auth_scheme, p.provider_account_id, \
            p.expires_at, p.created_at, p.last_used_at, \
            p.request_count, p.bytes_transferred, \
            p.soft_limits_json AS soft_limits, p.usage_notices, p.header_pin, \
            p.needs_reauth, p.last_auth_error, p.last_auth_error_at, p.settings_json, \
            p.provider_settings, p.rate_limits_json AS rate_limits, p.usage_probe, \
            (COALESCE(t.input_tokens,0) + COALESCE(t.output_tokens,0) \
             + COALESCE(t.cache_read_tokens,0) + COALESCE(t.cache_creation_tokens,0))::bigint \
              AS total_tokens, \
            (CASE \
               WHEN p.family IN ('fireworks', 'google') THEN COALESCE(fw.usd, 0) * 1000000.0 \
               WHEN p.provider = 'openai' THEN \
                 COALESCE(t.input_tokens,0)*1.25 + COALESCE(t.output_tokens,0)*10 \
                 + COALESCE(t.cache_read_tokens,0)*0.125 + COALESCE(t.cache_creation_tokens,0)*1.25 \
               ELSE \
                 COALESCE(t.input_tokens,0)*3 + COALESCE(t.output_tokens,0)*15 \
                 + COALESCE(t.cache_read_tokens,0)*0.3 + COALESCE(t.cache_creation_tokens,0)*3.75 \
             END / 1000000.0)::double precision AS est_cost_usd \
     FROM account_providers p \
     LEFT JOIN LATERAL ( \
         SELECT SUM(u.input_tokens)          AS input_tokens, \
                SUM(u.output_tokens)         AS output_tokens, \
                SUM(u.cache_read_tokens)     AS cache_read_tokens, \
                SUM(u.cache_creation_tokens) AS cache_creation_tokens \
         FROM account_provider_usage_totals u \
         WHERE u.provider_id = p.id \
     ) t ON true \
     LEFT JOIN LATERAL ( \
         SELECT SUM(( \
                  (u.input_tokens + u.cache_creation_tokens) \
                    * COALESCE((m.value->>'price_input_per_mtok')::double precision, 0) \
                  + u.cache_read_tokens \
                    * COALESCE((m.value->>'price_cached_input_per_mtok')::double precision, 0) \
                  + u.output_tokens \
                    * COALESCE((m.value->>'price_output_per_mtok')::double precision, 0) \
                ) / 1000000.0) AS usd \
         FROM account_provider_usage_totals u \
         JOIN jsonb_array_elements( \
                CASE WHEN jsonb_typeof(p.models) = 'array' THEN p.models ELSE '[]'::jsonb END \
              ) m ON m.value->>'model' = u.model \
         WHERE u.provider_id = p.id \
     ) fw ON p.family IN ('fireworks', 'google')"
    };
}

/// The SQL of `provider_select!`.
pub const PROVIDER_SELECT: &str = provider_select!();

/// Identity SELECT for [`AccountRow`]. Append a `WHERE`/`ORDER BY` before use.
macro_rules! account_select {
    () => {
        "SELECT a.id, a.name, a.emoji, a.user_id, u.name AS user_name, a.created_at, \
            a.updated_at, a.env_json, a.pool_eligible, a.pool_weight \
         FROM accounts a JOIN users u ON u.id = a.user_id"
    };
}

/// Fetch one account (owner-scoped: `owner` NULL = admin sees all) with its
/// providers. `Ok(None)` = no such account for that scope.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %id))]
pub async fn fetch_account_info(
    state: &impl AccountsContext,
    id: Uuid,
    owner: Option<Uuid>,
) -> Result<Option<AccountInfo>, sqlx::Error> {
    let pool = state.pool();
    let row: Option<AccountRow> = traced(
        concat!(account_select!(), " WHERE a.id = $1 AND ($2::uuid IS NULL OR a.user_id = $2)"),
        |sql| sqlx::query_as(sql).bind(id).bind(owner).fetch_optional(pool),
    )
    .await?;
    let Some(row) = row else { return Ok(None) };
    let providers: Vec<ProviderInfo> =
        traced(concat!(provider_select!(), " WHERE p.account_id = $1 ORDER BY p.family"), |sql| {
            sqlx::query_as(sql).bind(id).fetch_all(pool)
        })
        .await?;
    let key = state.vault_key();
    Ok(Some(row.into_info(providers, &key)))
}

/// Fetch one provider row by id. `Ok(None)` = no such provider.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %id))]
pub async fn fetch_provider_info(
    pool: &sqlx::PgPool,
    id: Uuid,
) -> Result<Option<ProviderInfo>, sqlx::Error> {
    traced(concat!(provider_select!(), " WHERE p.id = $1"), |sql| {
        sqlx::query_as(sql).bind(id).fetch_optional(pool)
    })
    .await
}

/// Request to move a provider between accounts of the same owner.
///
/// `POST /api/v1/accounts/{id}/providers/{provider_id}/move` payload:
/// re-parent a provider credential onto another account owned by the same user
/// (the manual merge path for the migration's one-account-per-old-row backfill).
#[derive(Debug, serde::Deserialize)]
pub struct MoveProvider {
    pub target_account_id: Uuid,
}

/// Validate a canonical-key soft-limit map into the JSONB blob to store, folding in any
/// legacy scalar fields.
///
/// Returns `Ok(None)` when the result is empty (clears the column). Rejects out-of-range
/// caps/bypasses and non-canonical keys (which could otherwise inject markup or collide).
pub fn build_soft_limits_json(
    map: Option<&serde_json::Value>,
    legacy_session_cap: Option<i32>,
    legacy_weekly_cap: Option<i32>,
    legacy_session_bypass: Option<i32>,
    legacy_weekly_bypass: Option<i32>,
) -> Result<Option<serde_json::Value>, AppError> {
    use std::collections::BTreeMap;
    let mut out: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    let mut insert = |key: &str,
                      cap: Option<i32>,
                      cap_usd: Option<f64>,
                      bypass: Option<i32>,
                      pace_cap: Option<f64>| {
        if let Some(c) = cap
            && !(0..=100).contains(&c)
        {
            return Err(AppError::bad_request("soft-limit cap must be 0-100"));
        }
        // Below 1x is a cap tighter than an even spend, which would refuse an
        // idle-then-work account forever; above 100x can never trigger.
        if let Some(p) = pace_cap
            && (!p.is_finite() || !(1.0..=100.0).contains(&p))
        {
            return Err(AppError::bad_request("soft-limit pace_cap must be 1-100"));
        }
        if let Some(c) = cap_usd
            && (!c.is_finite() || c < 0.0)
        {
            return Err(AppError::bad_request("soft-limit cap_usd must be >= 0"));
        }
        if let Some(b) = bypass
            && b < 0
        {
            return Err(AppError::bad_request("soft-limit bypass must be >= 0"));
        }
        if cap.is_none() && cap_usd.is_none() && bypass.is_none() && pace_cap.is_none() {
            return Ok(());
        }
        let Some(canon) = cctui_proto::api::soft_limit::canonicalize_key(key) else {
            return Err(AppError::bad_request("unknown soft-limit window key"));
        };
        // A dollar cap belongs only to a dollar window, and vice versa: storing
        // the wrong one would read as an unenforceable cap in the UI.
        let usd_window = cctui_proto::api::soft_limit::is_usd_key(&canon);
        let mut entry = serde_json::Map::new();
        if let Some(c) = cap.filter(|_| !usd_window) {
            entry.insert("cap_pct".into(), serde_json::json!(c));
        }
        if let Some(c) = cap_usd.filter(|_| usd_window) {
            entry.insert("cap_usd".into(), serde_json::json!(c));
        }
        if let Some(b) = bypass {
            entry.insert("bypass_minutes".into(), serde_json::json!(b));
        }
        if let Some(p) = pace_cap.filter(|_| !usd_window) {
            entry.insert("pace_cap".into(), serde_json::json!(p));
        }
        if entry.is_empty() {
            return Ok(());
        }
        out.insert(canon, serde_json::Value::Object(entry));
        Ok(())
    };

    if let Some(obj) = map.and_then(serde_json::Value::as_object) {
        for (key, v) in obj {
            let cap = v.get("cap_pct").and_then(serde_json::Value::as_i64).map(|n| n as i32);
            let cap_usd = v.get("cap_usd").and_then(serde_json::Value::as_f64);
            let bypass =
                v.get("bypass_minutes").and_then(serde_json::Value::as_i64).map(|n| n as i32);
            let pace_cap = v.get("pace_cap").and_then(serde_json::Value::as_f64);
            insert(key, cap, cap_usd, bypass, pace_cap)?;
        }
    } else if map.is_some_and(|v| !v.is_null()) {
        return Err(AppError::bad_request("soft_limits must be an object"));
    } else {
        // No map supplied — fold the legacy scalar fields.
        insert(
            cctui_proto::api::soft_limit::KEY_SESSION,
            legacy_session_cap,
            None,
            legacy_session_bypass,
            None,
        )?;
        insert(
            cctui_proto::api::soft_limit::KEY_WEEKLY_ALL,
            legacy_weekly_cap,
            None,
            legacy_weekly_bypass,
            None,
        )?;
    }

    Ok((!out.is_empty()).then(|| serde_json::to_value(out).unwrap_or(serde_json::Value::Null)))
}

/// Validate a `{ rpm?, tpm? }` rate-limit object into the JSONB blob to store.
///
/// A zero or omitted dimension clears that limit; `Ok(None)` when neither is set (clears
/// the column). Rejects negative / non-integer values and a non-object.
pub fn build_rate_limits_json(
    map: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>, AppError> {
    let Some(map) = map.filter(|v| !v.is_null()) else { return Ok(None) };
    let Some(obj) = map.as_object() else {
        return Err(AppError::bad_request("rate_limits must be an object"));
    };
    let mut out = serde_json::Map::new();
    for key in ["rpm", "tpm"] {
        match obj.get(key) {
            None | Some(serde_json::Value::Null) => {}
            Some(v) => {
                let Some(n) = v.as_u64() else {
                    return Err(AppError::bad_request("rate limit must be a whole number >= 0"));
                };
                if n > 0 {
                    out.insert(key.to_owned(), serde_json::json!(n));
                }
            }
        }
    }
    Ok((!out.is_empty()).then_some(serde_json::Value::Object(out)))
}

/// A compatible endpoint's `base_url` must not reach internal addresses.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn check_base_url(raw: &str) -> Result<(), AppError> {
    cctui_server_kernel::outbound::validate_upstream_url(raw).await.map_err(|e| {
        AppError::bad_request(format!(
            "base_url {e}; an admin can allow a trusted host in Settings \
                     (allowed upstream hosts) or with CCTUI_UPSTREAM_ALLOWED_HOSTS"
        ))
    })
}

/// Which family's catalog to serve. Absent = anthropic (Claude Code).
#[derive(serde::Deserialize)]
pub struct SettingsCatalogQuery {
    pub family: Option<String>,
}

/// `GET /accounts/settings-catalog` — serve the per-account settings catalog for `?family=`
/// (anthropic | openai).
///
/// Read-only, embedded data; no tenant scoping needed (the catalog is the same for everyone
/// and contains no secrets).
pub fn settings_catalog(q: &SettingsCatalogQuery) -> Json<SettingsCatalogResponse> {
    let family = q
        .family
        .as_deref()
        .and_then(crate::gateway::Family::from_label)
        .unwrap_or(crate::gateway::Family::Anthropic);
    let c = crate::settings_catalog::for_family(family);
    let mut preset = c.quiet_defaults().clone();
    preset.settings.retain(|name, _| {
        c.key(name).is_some_and(crate::settings_catalog::SettingKey::account_exposable)
    });
    Json(SettingsCatalogResponse {
        keys: c.exposable_keys().cloned().collect(),
        env: c.env_allowlist().to_vec(),
        preset,
        blocked: c.blocked_key_names().map(str::to_owned).collect(),
    })
}

/// Longest accepted glyph in scalar values: a family ZWJ sequence with skin
/// tones sits well inside this, a pasted sentence does not.
pub const EMOJI_MAX_SCALARS: usize = 8;

#[must_use]
pub const fn is_emoji_base(c: char) -> bool {
    matches!(c as u32,
        0x203C | 0x2049 | 0x2122 | 0x2139
        | 0x2190..=0x21FF
        | 0x2300..=0x23FF
        | 0x25AA..=0x25FF
        | 0x2600..=0x27BF
        | 0x2934 | 0x2935
        | 0x2B00..=0x2BFF
        | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0x1F000..=0x1FAFF)
}

/// Modifiers that decorate a base without starting a new glyph: variation
/// selectors, skin tones, the keycap enclosure and tag characters.
#[must_use]
pub const fn is_emoji_modifier(c: char) -> bool {
    matches!(c as u32, 0xFE0E | 0xFE0F | 0x20E3 | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

#[must_use]
pub const fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// Normalize an account's identity glyph: trimmed, and either a single emoji grapheme or
/// nothing.
///
/// Accepts ZWJ sequences (👨‍👩‍👧), skin-tone modifiers and two-scalar regional-indicator
/// flags; rejects plain text, two glyphs stuck together, and anything longer than
/// [`EMOJI_MAX_SCALARS`] scalar values. A blank input is [`None`] — "clear it".
pub fn normalize_emoji(raw: &str) -> Result<Option<String>, &'static str> {
    const BAD: &str = "emoji must be a single emoji character";
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() > EMOJI_MAX_SCALARS {
        return Err(BAD);
    }
    if is_regional_indicator(chars[0]) {
        return if chars.len() == 2 && is_regional_indicator(chars[1]) {
            Ok(Some(trimmed.to_owned()))
        } else {
            Err(BAD)
        };
    }
    let mut want_base = true;
    for &c in &chars {
        if want_base {
            if !is_emoji_base(c) {
                return Err(BAD);
            }
            want_base = false;
        } else if c == '\u{200D}' {
            want_base = true;
        } else if !is_emoji_modifier(c) {
            return Err(BAD);
        }
    }
    if want_base {
        return Err(BAD);
    }
    Ok(Some(trimmed.to_owned()))
}

/// [`normalize_emoji`] as an API-level check.
pub fn emoji_field(raw: Option<&str>) -> Result<Option<String>, AppError> {
    raw.map_or(Ok(None), |v| normalize_emoji(v).map_err(AppError::bad_request))
}

/// Validate a pasted `settings_json` blob before persisting it via the settings catalog:
/// MANAGED and SYSTEM keys are rejected, keys the catalog does not know pass through as out
/// of schema.
///
/// Fail-closed — any violation aborts the whole write.
pub fn validate_settings_json(provider: &str, value: &serde_json::Value) -> Result<(), AppError> {
    let report = crate::settings_catalog::for_provider(provider).validate_settings(value);
    if report.ok() {
        return Ok(());
    }
    let detail = report.violations.iter().map(|v| v.key.as_str()).collect::<Vec<_>>().join(", ");
    Err(AppError::bad_request(format!(
        "settings_json rejected — not settable per-account: {detail}"
    )))
}

/// Validate account environment variables before encryption.
///
/// Validate the account-level free-form extra-env map before it is
/// encrypted and stored: any well-formed env var name is accepted EXCEPT a
/// denylist of session-critical / gateway-managed vars (values are arbitrary and
/// may be secrets). Fail-closed with a per-name reason.
pub fn validate_env_json<S: std::hash::BuildHasher>(
    env: &std::collections::HashMap<String, String, S>,
) -> Result<(), AppError> {
    let map: std::collections::BTreeMap<String, String> =
        env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let report = crate::settings_catalog::catalog().validate_free_env(&map);
    if report.ok() {
        return Ok(());
    }
    let detail = report
        .violations
        .iter()
        .map(|v| format!("{}: {}", v.key, v.reason))
        .collect::<Vec<_>>()
        .join("; ");
    Err(AppError::bad_request(format!("env_json rejected — {detail}")))
}

/// Decrypt a stored `env_json` blob to its var NAMES only (sorted), never the values.
///
/// A missing/undecryptable/malformed blob yields an empty list — the names are a display
/// convenience, never a hard dependency.
#[must_use]
pub fn env_names_from_enc(enc: Option<&str>, key: &[u8]) -> Vec<String> {
    env_map_from_enc(enc, key).into_keys().collect()
}

/// Decrypt a stored `env_json` blob to its full map, server-side only.
/// Missing/undecryptable/malformed ⇒ empty map.
#[must_use]
pub fn env_map_from_enc(
    enc: Option<&str>,
    key: &[u8],
) -> std::collections::BTreeMap<String, String> {
    let Some(enc) = enc else { return std::collections::BTreeMap::new() };
    let Some(json) = cctui_crypto::decrypt(enc, key) else {
        return std::collections::BTreeMap::new();
    };
    serde_json::from_str(&json).unwrap_or_default()
}

/// Validate + encrypt an extra-env map. Empty ⇒ `None` (clears).
pub fn encrypt_env<S: std::hash::BuildHasher>(
    env: Option<&std::collections::HashMap<String, String, S>>,
    key: &[u8],
) -> Result<Option<String>, AppError> {
    let Some(map) = env.filter(|m| !m.is_empty()) else { return Ok(None) };
    validate_env_json(map)?;
    Ok(Some(cctui_crypto::encrypt(&serde_json::to_string(map).unwrap_or_default(), key)))
}

/// A validated, encrypted provider payload ready to INSERT.
pub struct ProviderWrite {
    pub provider: String,
    pub enc_refresh: Option<String>,
    pub enc_access: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub base_url: Option<String>,
    pub auth_scheme: String,
    pub models: Option<serde_json::Value>,
    pub model_aliases: Option<serde_json::Value>,
    pub soft_limits_json: Option<serde_json::Value>,
    pub settings_json: Option<serde_json::Value>,
    pub provider_settings: Option<serde_json::Value>,
    pub rate_limits_json: Option<serde_json::Value>,
    pub usage_probe: Option<String>,
}

/// Validate a [`ProviderSpec`] into a [`ProviderWrite`] (shared by the one-shot account
/// create and `POST /accounts/{id}/providers`).
///
/// Native subscription providers require an OAuth refresh token (`auth_scheme` = oauth);
/// compatible endpoints a base URL + a static credential stored in
/// `encrypted_access_token`, no refresh token, `auth_scheme` = `bearer|api_key`.
// Linear validator: one branch per optional field, no nesting.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(target = "otel", skip_all)]
pub async fn prepare_provider_write(
    spec: &ProviderSpec,
    key: &[u8],
) -> Result<ProviderWrite, AppError> {
    let Some(provider) = spec.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(AppError::bad_request("provider required"));
    };
    if !matches!(
        provider,
        "anthropic"
            | "openai"
            | "anthropic-compatible"
            | "openai-compatible"
            | "fireworks"
            | "google"
    ) {
        return Err(AppError::bad_request(
            "provider must be anthropic|openai|anthropic-compatible|openai-compatible|fireworks|google",
        ));
    }
    let fireworks = provider == "fireworks";
    let google = provider == "google";
    // `fireworks` carries a static `fw_...` bearer and `google` a static API
    // key like a compatible endpoint, but their upstream is built in — a base
    // URL is an override, not a requirement.
    let builtin_upstream = fireworks || google;
    let compatible =
        builtin_upstream || matches!(provider, "anthropic-compatible" | "openai-compatible");

    let (enc_refresh, enc_access, base_url, auth_scheme): (
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    );
    if compatible {
        let base = spec.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let base = match base {
            Some(b) => Some(b),
            None if builtin_upstream => None,
            None => {
                return Err(AppError::bad_request("base_url required for a compatible endpoint"));
            }
        };
        if let Some(b) = base {
            check_base_url(b).await?;
        }
        let scheme = spec.auth_scheme.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let scheme = scheme.unwrap_or(if google { "api_key" } else { "bearer" });
        if !matches!(scheme, "bearer" | "api_key") {
            return Err(AppError::bad_request("auth_scheme must be bearer|api_key"));
        }
        // A static credential is optional (an open proxy accepts any value); when
        // absent we still store a dummy so the gateway has a bearer to forward.
        let cred = spec
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("sk-dummy");
        enc_refresh = None;
        enc_access = Some(cctui_crypto::encrypt(cred, key));
        base_url = base.map(str::to_owned);
        auth_scheme = scheme.to_owned();
    } else {
        let refresh = spec.refresh_token.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let Some(refresh) = refresh else {
            return Err(AppError::bad_request("refresh_token required"));
        };
        enc_refresh = Some(cctui_crypto::encrypt(refresh, key));
        enc_access = spec.access_token.as_deref().map(|t| cctui_crypto::encrypt(t, key));
        base_url = None;
        auth_scheme = "oauth".to_owned();
    }
    let expires_at = spec.expires_at.and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
    let models = spec
        .models
        .as_ref()
        .filter(|m| !m.is_empty())
        .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null))
        .or_else(|| fireworks.then(fireworks_default_models))
        .or_else(|| google.then(google_default_models));
    // Alias map: an empty map stores NULL (no remapping).
    let model_aliases = spec
        .model_aliases
        .as_ref()
        .filter(|m| !m.is_empty())
        .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null));
    if let Some(s) = spec.settings_json.as_ref().filter(|v| !v.is_null()) {
        validate_settings_json(provider, s)?;
    }
    let settings_json = spec.settings_json.as_ref().filter(|v| !v.is_null()).cloned();
    let provider_settings = match spec.provider_settings.as_ref().filter(|v| !v.is_null()) {
        Some(v) => Some(validate_provider_settings(v)?),
        None => fireworks.then(crate::gateway::fireworks_default_settings),
    };

    Ok(ProviderWrite {
        provider: provider.to_owned(),
        enc_refresh,
        enc_access,
        expires_at,
        base_url,
        auth_scheme,
        models,
        model_aliases,
        soft_limits_json: build_soft_limits_json(
            spec.soft_limits.as_ref(),
            spec.soft_limit_5h_pct,
            spec.soft_limit_7d_pct,
            spec.soft_limit_bypass_5h_minutes.or(spec.soft_limit_bypass_minutes),
            spec.soft_limit_bypass_7d_minutes.or(spec.soft_limit_bypass_minutes),
        )?,
        settings_json,
        provider_settings,
        rate_limits_json: build_rate_limits_json(spec.rate_limits.as_ref())?,
        usage_probe: validate_usage_probe(spec.usage_probe.as_deref(), compatible)?,
    })
}

/// Validate a compatible endpoint's usage probe.
///
/// A stored `usage_probe` must name a registered probe, and only a
/// compatible-endpoint credential can carry one — a native subscription has a
/// real usage API and a probe there would silently shadow it. An empty string
/// clears the column.
pub fn validate_usage_probe(
    raw: Option<&str>,
    compatible: bool,
) -> Result<Option<String>, AppError> {
    let Some(id) = raw.map(str::trim) else { return Ok(None) };
    if id.is_empty() {
        return Ok(None);
    }
    if !compatible {
        return Err(AppError::bad_request("usage_probe is only settable on a compatible provider"));
    }
    if crate::usage_probe::probe(id).is_none() {
        return Err(AppError::bad_request(format!(
            "unknown usage_probe; expected one of {}",
            crate::usage_probe::ids().join("|")
        )));
    }
    Ok(Some(id.to_owned()))
}

/// Gateway settings must be a JSON object — the gateway deep-merges them over the family
/// defaults, and a scalar/array would silently replace the whole blob instead of overriding
/// one knob.
///
/// `thinking_display` is dropped: the gateway forwards bytes verbatim and cannot apply it.
pub fn validate_provider_settings(v: &serde_json::Value) -> Result<serde_json::Value, AppError> {
    v.as_object().map_or_else(
        || Err(AppError::bad_request("provider_settings must be a JSON object")),
        |obj| {
            let mut obj = obj.clone();
            obj.remove("thinking_display");
            Ok(serde_json::Value::Object(obj))
        },
    )
}

/// INSERT one provider row under an account. Bubbles the raw `sqlx::Error` so
/// callers can map a unique violation on `(account_id, family)` to a 409.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, account_id = %account_id)
)]
pub async fn insert_provider(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    account_id: Uuid,
    w: &ProviderWrite,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO account_providers \
            (user_id, account_id, provider, encrypted_refresh_token, encrypted_access_token, \
             expires_at, base_url, models, auth_scheme, model_aliases, \
             soft_limits_json, settings_json, provider_settings, rate_limits_json, usage_probe) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) \
         RETURNING id",
    )
    .bind(user_id)
    .bind(account_id)
    .bind(&w.provider)
    .bind(&w.enc_refresh)
    .bind(&w.enc_access)
    .bind(w.expires_at)
    .bind(&w.base_url)
    .bind(&w.models)
    .bind(&w.auth_scheme)
    .bind(&w.model_aliases)
    .bind(&w.soft_limits_json)
    .bind(&w.settings_json)
    .bind(&w.provider_settings)
    .bind(&w.rate_limits_json)
    .bind(&w.usage_probe)
    .fetch_one(conn)
    .await
}

/// `GET /api/v1/accounts` — the caller's own accounts with their providers
/// (tokens never returned). Admin sees every account, with the owner's name
/// joined in.
#[tracing::instrument(target = "otel", skip_all, fields(accounts = Empty, providers = Empty))]
pub async fn list_accounts<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Vec<AccountInfo>>, AppError> {
    let pool = state.pool();
    let owner = ctx.owner_filter();
    let (accounts, providers): (Vec<AccountRow>, Vec<ProviderInfo>) = tokio::try_join!(
        traced(
            concat!(
                account_select!(),
                " WHERE $1::uuid IS NULL OR a.user_id = $1 \
                   OR EXISTS (SELECT 1 FROM resource_shares s \
                              WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                                AND s.grantee_id = $1 AND s.revoked_at IS NULL) \
                 ORDER BY a.name"
            ),
            |sql| sqlx::query_as(sql).bind(owner).fetch_all(pool),
        ),
        traced(
            concat!(
                provider_select!(),
                " WHERE $1::uuid IS NULL OR p.user_id = $1 \
                   OR EXISTS (SELECT 1 FROM resource_shares s \
                              WHERE s.resource_type = 'account' AND s.resource_id = p.account_id \
                                AND s.grantee_id = $1 AND s.revoked_at IS NULL) \
                 ORDER BY p.family"
            ),
            |sql| sqlx::query_as(sql).bind(owner).fetch_all(pool),
        ),
    )?;
    tracing::Span::current()
        .record("accounts", accounts.len())
        .record("providers", providers.len());
    Ok(Json(group_providers(accounts, providers, &state.vault_key())))
}

/// Attach each provider to its account, in the accounts' order.
fn group_providers(
    accounts: Vec<AccountRow>,
    providers: Vec<ProviderInfo>,
    key: &[u8],
) -> Vec<AccountInfo> {
    let mut by_account: HashMap<Uuid, Vec<ProviderInfo>> = HashMap::new();
    for p in providers {
        by_account.entry(p.account_id).or_default().push(p);
    }
    accounts
        .into_iter()
        .map(|a| {
            let providers = by_account.remove(&a.id).unwrap_or_default();
            a.into_info(providers, key)
        })
        .collect()
}

/// `GET /api/v1/accounts/{id}` — one account with its providers (owner-scoped;
/// admin sees any).
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, account_id = %id))]
pub async fn get_account<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<Json<AccountInfo>, AppError> {
    fetch_account_info(&state, id, ctx.owner_filter())
        .await?
        .map(Json)
        .ok_or_else(|| AppError::not_found("no such account"))
}

/// `POST /api/v1/accounts` — register an account identity, optionally with its
/// first provider credential in the same call (the legacy one-shot shape: a
/// body carrying `provider` + credential fields).
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create_account<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<CreateAccount>,
) -> Result<(StatusCode, Json<AccountInfo>), AppError> {
    let uid = resolve_owner(&ctx, req.user_id)
        .map_err(|(s, Json(v))| AppError::new(s, v["error"].as_str().unwrap_or_default()))?;
    if req.name.trim().is_empty() {
        return Err(AppError::bad_request("name required"));
    }
    let emoji = emoji_field(req.emoji.as_deref())?;
    let enc_env = encrypt_env(req.env_json.as_ref(), &state.vault_key())?;
    // Validate the optional provider payload BEFORE creating the identity so a
    // bad credential body doesn't leave an empty account behind.
    let provider_write = if req.provider.provider.is_some() {
        Some(prepare_provider_write(&req.provider, &state.vault_key()).await?)
    } else {
        None
    };

    let mut tx = state.pool().begin().await?;
    let account_id: Uuid = match sqlx::query_scalar(
        "INSERT INTO accounts (user_id, name, env_json, emoji) VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(uid)
    .bind(req.name.trim())
    .bind(&enc_env)
    .bind(&emoji)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(id) => id,
        Err(e) => return Err(AppError::or_conflict(e, "an account with that name already exists")),
    };
    if let Some(w) = &provider_write
        && let Err(e) = insert_provider(&mut tx, uid, account_id, w).await
    {
        // A fresh account can't collide on (account_id, family); any error here
        // is a genuine DB failure. The tx rollback drops the parent too.
        return Err(AppError::from(e));
    }
    tx.commit().await?;

    let info = fetch_account_info(&state, account_id, None).await?.ok_or_else(|| {
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR, "account vanished after create")
    })?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// `PATCH /api/v1/accounts/{id}` — rename the identity and/or replace its extra env.
///
/// Provider fields moved to the provider routes; sending them here 400s with a pointer.
/// Accounts holding a managed provider (the litellm shim) are read-only.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, account_id = %id))]
pub async fn update_account<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateAccount>,
) -> Result<Json<AccountInfo>, AppError> {
    if req.base_url.is_some()
        || req.auth_scheme.is_some()
        || req.models.is_some()
        || req.model_aliases.is_some()
        || req.access_token.is_some()
        || req.soft_limits.is_some()
        || req.settings_json.is_some()
        || req.defaults.is_some()
    {
        return Err(AppError::bad_request(
            "provider fields moved: use PATCH /api/v1/accounts/:id/providers/:provider_id",
        ));
    }
    if let Some(name) = req.name.as_deref()
        && name.trim().is_empty()
    {
        return Err(AppError::bad_request("name required"));
    }
    let name = req.name.as_deref().map(str::trim).map(str::to_owned);
    if let Some(w) = req.pool_weight
        && !(w.is_finite() && w > 0.0)
    {
        return Err(AppError::bad_request("pool_weight must be a positive number"));
    }
    // emoji: provided → set (a blank string clears it); absent → unchanged.
    let emoji_provided = req.emoji.is_some();
    let emoji = emoji_field(req.emoji.as_deref())?;
    // env_json: provided → re-encrypt + replace (empty map clears); absent →
    // unchanged. COALESCE can't distinguish those, so carry a provided-flag.
    let (env_provided, enc_env) = if req.env_json.is_none()
        && let Some(remove) = req.env_remove.as_ref().filter(|r| !r.is_empty())
    {
        let stored: Option<Option<String>> = sqlx::query_scalar(
            "SELECT env_json FROM accounts              WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
        )
        .bind(id)
        .bind(ctx.owner_filter())
        .fetch_optional(state.pool())
        .await?;
        let key = state.vault_key();
        let mut map = env_map_from_enc(stored.flatten().as_deref(), &key);
        map.retain(|name, _| !remove.contains(name));
        let enc = (!map.is_empty())
            .then(|| cctui_crypto::encrypt(&serde_json::to_string(&map).unwrap_or_default(), &key));
        (true, enc)
    } else {
        (req.env_json.is_some(), encrypt_env(req.env_json.as_ref(), &state.vault_key())?)
    };

    // The owner's pool veto is set on its own: it is a property of lending the
    // account out, not of its credentials, so it stays editable on a managed
    // account (which the identity update below refuses to touch).
    if let Some(eligible) = req.pool_eligible {
        set_pool_eligible(&state, id, ctx.owner_filter(), eligible).await?;
    }
    // Same for the pool weight: a statement about the plan, not the credential.
    if let Some(weight) = req.pool_weight {
        set_pool_weight(&state, id, ctx.owner_filter(), weight).await?;
    }
    if req.pool_eligible.is_some() || req.pool_weight.is_some() {
        // Nothing else to change: don't run the identity update, whose managed
        // guard would 404 an account the pool fields just applied to cleanly.
        if name.is_none() && !env_provided && !emoji_provided {
            let info = fetch_account_info(&state, id, None)
                .await?
                .ok_or_else(|| AppError::not_found("no such account"))?;
            return Ok(Json(info));
        }
    }

    let updated: Option<Uuid> = sqlx::query_scalar(
        "UPDATE accounts SET \
            name = COALESCE($3, name), \
            env_json = CASE WHEN $4 THEN $5 ELSE env_json END, \
            emoji = CASE WHEN $6 THEN $7 ELSE emoji END, \
            updated_at = now() \
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) \
           AND NOT EXISTS (SELECT 1 FROM account_providers p \
                           WHERE p.account_id = accounts.id AND p.managed) \
         RETURNING id",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .bind(&name)
    .bind(env_provided)
    .bind(&enc_env)
    .bind(emoji_provided)
    .bind(&emoji)
    .fetch_optional(state.pool())
    .await
    .map_err(|e| AppError::or_conflict(e, "an account with that name already exists"))?;
    if updated.is_none() {
        return Err(AppError::not_found("no such account"));
    }
    let info = fetch_account_info(&state, id, None)
        .await?
        .ok_or_else(|| AppError::not_found("no such account"))?;
    Ok(Json(info))
}

/// Set an account's relative plan size for pool aggregates (owner-scoped, like
/// the veto). Validated by the caller: finite and positive.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %id))]
pub async fn set_pool_weight(
    state: &impl AccountsContext,
    id: Uuid,
    owner: Option<Uuid>,
    weight: f32,
) -> Result<(), AppError> {
    let touched = sqlx::query(
        "UPDATE accounts SET pool_weight = $3, updated_at = now() \
          WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
    )
    .bind(id)
    .bind(owner)
    .bind(weight)
    .execute(state.pool())
    .await?;
    if touched.rows_affected() == 0 {
        return Err(AppError::not_found("no such account"));
    }
    Ok(())
}

/// Set an account's pool veto, and prune the memberships it withdraws.
///
/// Clearing the flag retires the account from every pool it does not belong to
/// by ownership: leaving those rows would let it come back the moment the flag
/// flipped, which is not what "stop lending this out" means. The prune is
/// best-effort — [`crate::store::account_pools::usable_members`] re-checks the
/// flag at every election, so a failed prune costs tidiness, not safety.
#[tracing::instrument(target = "otel", skip_all, fields(account_id = %id))]
pub async fn set_pool_eligible(
    state: &impl AccountsContext,
    id: Uuid,
    owner: Option<Uuid>,
    eligible: bool,
) -> Result<(), AppError> {
    let touched = sqlx::query(
        "UPDATE accounts SET pool_eligible = $3, updated_at = now() \
          WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
    )
    .bind(id)
    .bind(owner)
    .bind(eligible)
    .execute(state.pool())
    .await?;
    if touched.rows_affected() == 0 {
        return Err(AppError::not_found("no such account"));
    }
    if !eligible
        && let Err(e) = sqlx::query(
            "DELETE FROM account_pool_members m \
              USING account_pools p, accounts a \
              WHERE m.pool_id = p.id AND a.id = m.account_id \
                AND m.account_id = $1 AND p.user_id <> a.user_id",
        )
        .bind(id)
        .execute(state.pool())
        .await
    {
        tracing::warn!(account_id = %id, error = %e, "pruning pool memberships failed");
    }
    Ok(())
}

/// `DELETE /api/v1/accounts/{id}` — delete the identity (cascades its providers
/// and their `session_tokens`).
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, account_id = %id))]
pub async fn delete_account<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    // Admin (`ctx.user_id` = NULL) may delete any account; a user only its own.
    // Accounts holding a managed provider (litellm shim) are read-only.
    let res = sqlx::query(
        "DELETE FROM accounts WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2) \
           AND NOT EXISTS (SELECT 1 FROM account_providers p \
                           WHERE p.account_id = accounts.id AND p.managed)",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .execute(state.pool())
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::not_found("no such account"));
    }
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------------------
// Provider routes: add / edit / remove / move one credential under an
// account identity.
// ----------------------------------------------------------------------------

/// Attach a provider credential to an existing account.
///
/// `POST /api/v1/accounts/{id}/providers` — attach a provider credential to an
/// existing account (pasted-token / compatible-endpoint path; the OAuth flows
/// attach via `oauth/start`'s `account_id`). 409 if the account already has a
/// provider of that family.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, account_id = %id))]
pub async fn add_provider<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<ProviderSpec>,
) -> Result<(StatusCode, Json<ProviderInfo>), AppError> {
    let owner = require_account_owner(&state, &ctx, id).await?;
    let w = prepare_provider_write(&req, &state.vault_key()).await?;

    let mut conn = state.pool().acquire().await?;
    let pid = insert_provider(&mut conn, owner, id, &w).await.map_err(|e| {
        AppError::or_conflict(e, "the account already has a provider of that family")
    })?;
    drop(conn);
    let info = fetch_provider_info(state.pool(), pid).await?.ok_or_else(|| {
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR, "provider vanished after create")
    })?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// Whether the payload touches a field only a compatible endpoint has.
/// `models` is deliberately not one: a declared model list is honoured for
/// every provider kind, native subscriptions included.
#[must_use]
pub const fn endpoint_fields_present(req: &UpdateProvider) -> bool {
    req.base_url.is_some() || req.auth_scheme.is_some() || req.access_token.is_some()
}

/// The provider PATCH's single UPDATE.
///
/// COALESCE keeps each column when its bind is NULL, so an absent field is a no-op; the
/// `CASE WHEN $n` pairs carry an explicit provided-flag for the columns whose "clear" is
/// also NULL. Admin (`ctx.user_id` = NULL) may edit any provider, a user only its own;
/// managed rows are excluded.
pub const UPDATE_PROVIDER_SQL: &str = "UPDATE account_providers SET \
            base_url = COALESCE($4, base_url), \
            auth_scheme = COALESCE($5, auth_scheme), \
            models = COALESCE($6, models), \
            encrypted_access_token = COALESCE($7, encrypted_access_token), \
            model_aliases = CASE WHEN $8 THEN $9 ELSE model_aliases END, \
            soft_limits_json = CASE WHEN $10 THEN $11 ELSE soft_limits_json END, \
            settings_json = CASE WHEN $12 THEN $13 ELSE settings_json END, \
            provider_settings = CASE WHEN $14 THEN $15 ELSE provider_settings END, \
            rate_limits_json = CASE WHEN $16 THEN $17 ELSE rate_limits_json END, \
            usage_notices = CASE WHEN $18 THEN $19 ELSE usage_notices END, \
            header_pin = COALESCE($20, header_pin), \
            usage_probe = CASE WHEN $21 THEN $22 ELSE usage_probe END \
         WHERE id = $1 AND account_id = $2 \
           AND ($3::uuid IS NULL OR user_id = $3) AND NOT managed \
         RETURNING id";

/// Edit a provider credential and its execution settings.
///
/// `PATCH /api/v1/accounts/{id}/providers/{provider_id}` — edit a provider
/// — compatible endpoints may change
/// base URL / auth scheme / credential; the declared model list, aliases, soft
/// limits, and settings are editable for every provider. Managed providers are read-only.
// Linear handler: per-field optional updates built into one dynamic UPDATE.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, account_id = %id, provider_id = %provider_id)
)]
pub async fn update_provider<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((id, provider_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateProvider>,
) -> Result<Json<ProviderInfo>, AppError> {
    // Resolve the target (scoped to the caller; admin sees all) so we can tell a
    // compatible endpoint from a native one and reject editing managed rows.
    let provider = crate::store::account_providers::provider_owner_scoped(
        state.pool(),
        provider_id,
        id,
        ctx.owner_filter(),
    )
    .await?;
    let provider = provider.ok_or_else(|| AppError::not_found("no such provider"))?;
    let compatible = cctui_proto::provider::is_static_credential(&provider);

    // Endpoint fields are rejected for native providers so the edit form can't
    // silently no-op against a subscription credential.
    if !compatible && endpoint_fields_present(&req) {
        return Err(AppError::bad_request(
            "endpoint fields are only editable for a compatible provider",
        ));
    }

    let key = state.vault_key();
    // Normalise the optional compatible-endpoint fields. base_url/auth_scheme are
    // validated like create; a blank credential keeps the stored one (NULL bind →
    // COALESCE no-op in SQL). models replaces the list wholesale when provided.
    let base_url = match req.base_url.as_deref().map(str::trim) {
        Some(b) if !b.is_empty() => {
            check_base_url(b).await?;
            Some(b.to_owned())
        }
        _ => None,
    };
    let auth_scheme = match req.auth_scheme.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => {
            if !matches!(s, "bearer" | "api_key") {
                return Err(AppError::bad_request("auth_scheme must be bearer|api_key"));
            }
            Some(s.to_owned())
        }
        _ => None,
    };
    let models =
        req.models.as_ref().map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null));
    // Aliases: COALESCE can't distinguish "clear" from "unchanged"
    // (both would bind NULL), so carry an explicit provided-flag — provided +
    // empty clears the column, provided + non-empty replaces it.
    let aliases_provided = req.model_aliases.is_some();
    let model_aliases = req
        .model_aliases
        .as_ref()
        .filter(|m| !m.is_empty())
        .map(|m| serde_json::to_value(m).unwrap_or(serde_json::Value::Null));
    let enc_access = req
        .access_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|c| cctui_crypto::encrypt(c, &key));
    // Soft limits: a provided map replaces the whole JSONB column (an
    // empty object clears it); absent leaves it untouched. Validated before
    // persist. Carry a provided-flag so CASE-WHEN distinguishes clear/unchanged.
    let soft_provided = req.soft_limits.is_some();
    let soft_limits_json =
        build_soft_limits_json(req.soft_limits.as_ref(), None, None, None, None)?;
    // Settings: provided replaces (empty clears), absent untouched;
    // validated against the catalog allowlist before persist.
    let settings_provided = req.settings_json.is_some();
    if let Some(s) = req.settings_json.as_ref().filter(|v| !v.is_null()) {
        validate_settings_json(&provider, s)?;
    }
    let settings_json = req.settings_json.as_ref().filter(|v| !v.is_null()).cloned();
    let gateway_settings_provided = req.provider_settings.is_some();
    let provider_settings = match req.provider_settings.as_ref().filter(|v| !v.is_null()) {
        Some(v) => Some(validate_provider_settings(v)?),
        None => None,
    };
    let rate_limits_provided = req.rate_limits.is_some();
    let rate_limits_json = build_rate_limits_json(req.rate_limits.as_ref())?;
    let usage_probe_provided = req.usage_probe.is_some();
    let usage_probe = validate_usage_probe(req.usage_probe.as_deref(), compatible)?;
    let usage_notices_provided = req.usage_notices.is_some();
    let usage_notices =
        cctui_proto::api::gateway::UsageNotices::build_json(req.usage_notices.as_ref())
            .map_err(AppError::bad_request)?;

    let updated: Option<Uuid> = sqlx::query_scalar(UPDATE_PROVIDER_SQL)
        .bind(provider_id)
        .bind(id)
        .bind(ctx.owner_filter())
        .bind(&base_url)
        .bind(&auth_scheme)
        .bind(&models)
        .bind(&enc_access)
        .bind(aliases_provided)
        .bind(&model_aliases)
        .bind(soft_provided)
        .bind(&soft_limits_json)
        .bind(settings_provided)
        .bind(&settings_json)
        .bind(gateway_settings_provided)
        .bind(&provider_settings)
        .bind(rate_limits_provided)
        .bind(&rate_limits_json)
        .bind(usage_notices_provided)
        .bind(&usage_notices)
        .bind(req.header_pin)
        .bind(usage_probe_provided)
        .bind(&usage_probe)
        .fetch_optional(state.pool())
        .await?;
    if updated.is_none() {
        return Err(AppError::not_found("no such provider"));
    }
    if soft_provided {
        let caps = cctui_proto::api::soft_limit::SoftLimits::from_json(soft_limits_json.as_ref());
        reevaluate_soft_limit_block(&state, provider_id, &caps).await;
    }
    let info = fetch_provider_info(state.pool(), provider_id)
        .await?
        .ok_or_else(|| AppError::not_found("no such provider"))?;
    Ok(Json(info))
}

/// Sessions bound to `provider_id` that currently carry a soft-limit block. The
/// session row owns the block, so a block another replica set is visible here.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn soft_limit_blocked_sessions(
    pool: &sqlx::PgPool,
    provider_id: Uuid,
) -> Result<Vec<(String, Option<String>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT DISTINCT s.id, s.soft_limit_key FROM sessions s \
         JOIN session_tokens t ON t.session_id = s.id AND t.revoked_at IS NULL \
         WHERE t.account_id = $1 AND s.soft_limit_reason IS NOT NULL",
    )
    .bind(provider_id)
    .fetch_all(pool)
    .await
}

/// Blocked sessions among `candidates` whose own block `caps` now lifts.
///
/// Each candidate is judged against the limit that blocked it, so a session over
/// its own `session_usd` budget stays blocked however high the account cap goes.
/// A `None` key is judged against the whole config. Clear-only (no re-block); pure so it is unit-testable.
#[must_use]
pub fn soft_limit_blocks_to_clear(
    candidates: &[(String, Option<String>)],
    windows: &[cctui_proto::api::soft_limit::UsageWindow],
    caps: &cctui_proto::api::soft_limit::SoftLimits,
    now: DateTime<Utc>,
) -> Vec<String> {
    let all_allow = matches!(
        cctui_proto::api::soft_limit::evaluate_soft_limit(windows, caps, None, now),
        cctui_proto::api::soft_limit::Decision::Allow
    );
    candidates
        .iter()
        .filter(|(_, key)| {
            key.as_ref().map_or(all_allow, |k| {
                cctui_proto::api::soft_limit::block_lifted_by(k, windows, caps, now)
            })
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// After a provider's soft-limit config is raised, lift the blocks it holds that
/// are now under cap. Best-effort: any DB/usage error is swallowed so
/// the surrounding PATCH still succeeds.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn reevaluate_soft_limit_block(
    state: &impl AccountsContext,
    provider_id: Uuid,
    caps: &cctui_proto::api::soft_limit::SoftLimits,
) {
    let candidates = match soft_limit_blocked_sessions(state.pool(), provider_id).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(%provider_id, error = %e, "soft-limit re-eval: session lookup failed");
            return;
        }
    };
    if candidates.is_empty() {
        return;
    }
    let usage = gateway::usage::usage_for_soft_limit(state, provider_id).await;
    let windows = usage
        .as_ref()
        .map(cctui_proto::api::soft_limit::normalize_usage_windows)
        .unwrap_or_default();
    let to_clear = soft_limit_blocks_to_clear(&candidates, &windows, caps, Utc::now());
    for session_id in to_clear {
        gateway::limits::clear_soft_limit_block(state, &session_id).await;
    }
}

/// `DELETE /api/v1/accounts/{id}/providers/{provider_id}` — remove one provider
/// credential (cascades its `session_tokens`). The identity and its other
/// providers stay.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, account_id = %id, provider_id = %provider_id)
)]
pub async fn delete_provider<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((id, provider_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let removed = crate::store::account_providers::delete_owner_scoped(
        state.pool(),
        provider_id,
        id,
        ctx.owner_filter(),
    )
    .await?;
    if removed == 0 {
        return Err(AppError::not_found("no such provider"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/accounts/{id}/providers/{provider_id}/move` — re-parent a provider onto
/// another account of the SAME owner — manual merge for e.g.
///
/// "alice (anthropic)" + "alice (openai)" → one "alice". 409 if the target already has a
/// provider of that family.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, account_id = %id, provider_id = %provider_id)
)]
pub async fn move_provider(
    state: &impl AccountsContext,
    ctx: &AuthContext,
    (id, provider_id): (Uuid, Uuid),
    req: MoveProvider,
) -> Result<Json<ProviderInfo>, AppError> {
    let src_owner = require_account_owner(state, ctx, id).await?;
    let tgt_owner = require_account_owner(state, ctx, req.target_account_id)
        .await
        .map_err(|_| AppError::not_found("no such target account"))?;
    // Same-owner only: shares confer `use`, never re-homing a credential onto
    // another user's identity (which would also flip whose sessions bill it).
    if src_owner != tgt_owner {
        return Err(AppError::forbidden(
            "provider can only move between accounts of the same owner",
        ));
    }
    let moved = commit_provider_move(state.pool(), ctx, (id, provider_id), req, src_owner).await;
    match moved {
        Ok(false) => Err(AppError::not_found("no such provider")),
        Ok(true) => {
            let info = fetch_provider_info(state.pool(), provider_id)
                .await?
                .ok_or_else(|| AppError::not_found("no such provider"))?;
            Ok(Json(info))
        }
        Err(e) => Err(AppError::or_conflict(
            e,
            "the target account already has a provider of that family",
        )),
    }
}

/// Re-parent the provider and record the move in one transaction. `false` when
/// no unmanaged provider `provider_id` sits under account `id`.
async fn commit_provider_move(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    (id, provider_id): (Uuid, Uuid),
    req: MoveProvider,
    owner: Uuid,
) -> Result<bool, sqlx::Error> {
    use crate::store::account_audit;
    use cctui_server_kernel::events::Actor;

    let mut tx = pool.begin().await?;
    let family: Option<String> = sqlx::query_scalar(
        "UPDATE account_providers SET account_id = $1 \
         WHERE id = $2 AND account_id = $3 AND NOT managed RETURNING family",
    )
    .bind(req.target_account_id)
    .bind(provider_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(family) = family else {
        return Ok(false);
    };
    let detail = serde_json::json!({
        "provider_id": provider_id,
        "family": family,
        "from_account_id": id,
        "to_account_id": req.target_account_id,
    });
    account_audit::record(
        pool,
        &mut tx,
        account_audit::PROVIDER_MOVED,
        &Actor::User(ctx.user_id),
        owner,
        detail,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

// ----------------------------------------------------------------------------
// "Sign in with Claude" / "Sign in with ChatGPT" OAuth authorize flow
//
// OAuth 2.1 authorization-code + PKCE in manual paste mode: we generate a PKCE
// verifier/challenge and a nonce, the user authorizes upstream, and pastes the
// result back. Anthropic (claude.ai, `claude /login` / better-ccflare) displays
// a `code#state` pair the user copies. Codex's public client has a FIXED
// localhost:1455 redirect we can't change, so the browser redirect fails to
// load and the user copies the full callback URL from the address bar; we parse
// the `code` out of it. Token exchange differs per provider (anthropic JSON,
// openai form-encoded) and Codex's id_token carries the chatgpt_account_id we
// persist for the gateway's upstream header. Pending logins live in memory
// only, keyed by nonce + scoped to the authenticated user, single-use,
// TTL-bounded. `start` may carry an `account_id` attach target so the
// finished credential lands as a provider under an existing account.
// ----------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
pub struct OAuthStart {
    /// `anthropic` ("Sign in with Claude") or `openai` ("Sign in with `ChatGPT`").
    pub provider: String,
    /// Owning user — required (and only honoured) when authenticated with the
    /// admin token. Ignored when `account_id` names the attach target
    /// (the target's owner wins).
    #[serde(default)]
    pub user_id: Option<Uuid>,
    /// Optional attach target: finish the flow as a provider under
    /// this existing account instead of creating a new identity.
    #[serde(default)]
    pub account_id: Option<Uuid>,
}

#[derive(serde::Deserialize)]
pub struct OAuthTokenResponse {
    access_token: String,
    refresh_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
    /// OpenAI/Codex returns an OIDC `id_token` whose claims carry the
    /// `chatgpt_account_id` we need for the upstream header.
    #[serde(default)]
    id_token: Option<String>,
}

/// Extract `chatgpt_account_id` from an `OpenAI` `id_token` JWT without verifying the
/// signature (the token came straight from the trusted token endpoint over TLS).
///
/// The claim is nested under `https://api.openai.com/auth`.
pub fn chatgpt_account_id_from_id_token(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::to_string)
}

/// Parse the `code` out of an `OpenAI` callback URL (or a bare `code`/`code#state`
/// string). Accepts the full `http://localhost:1455/auth/callback?code=…&state=…`
/// the user pastes, or just the code itself.
#[must_use]
pub fn code_from_callback(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Some(qpos) = input.find('?') {
        for pair in input[qpos + 1..].split('&') {
            if let Some(code) = pair.strip_prefix("code=") {
                let code = code.split('#').next().unwrap_or(code);
                return Some(urldecode(code));
            }
        }
        return None;
    }
    // Bare value: strip any `#state` suffix and use it verbatim.
    Some(input.split('#').next().unwrap_or(input).to_string())
}

/// Percent-decoding for the `code` query param, where `+` is a space.
#[must_use]
pub fn urldecode(s: &str) -> String {
    gateway::config::percent_decode(&s.replace('+', " "))
}

/// PKCE S256 challenge for a verifier: base64url(sha256(verifier)), no padding.
#[must_use]
pub fn account_name_missing(name: Option<&str>) -> bool {
    name.is_none_or(|s| s.trim().is_empty())
}

#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

/// Split a pasted `code#state` into its parts. claude.ai displays the pair
/// joined by `#`; some clients omit the state, so it is optional.
#[must_use]
pub fn split_code_state(pasted: &str) -> (String, Option<String>) {
    let pasted = pasted.trim();
    match pasted.split_once('#') {
        Some((code, state)) => (code.to_string(), Some(state.to_string())),
        None => (pasted.to_string(), None),
    }
}

/// Drop pending logins older than the TTL (lazy sweep on start).
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep_expired_logins(pool: &sqlx::PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM oauth_pending_logins \
         WHERE created_at <= now() - $1::bigint * interval '1 second'",
    )
    .bind(PENDING_OAUTH_TTL.num_seconds())
    .execute(pool)
    .await?;
    Ok(())
}

/// Store a pending login under `nonce`; the database clock stamps it.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn stash_pending_login(
    pool: &sqlx::PgPool,
    nonce: &str,
    login: &PendingOAuthLogin,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO oauth_pending_logins (nonce, user_id, provider, account_id, code_verifier) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(nonce)
    .bind(login.user_id)
    .bind(&login.provider)
    .bind(login.account_id)
    .bind(&login.code_verifier)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically consume an unexpired pending login.
///
/// `claimant` is the caller's user id, or `None` for the admin token, which may finish any
/// login it started on behalf of an owner. `Ok(None)` covers unknown, expired, already
/// consumed, and another user's nonce alike.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn claim_pending_login(
    pool: &sqlx::PgPool,
    nonce: &str,
    claimant: Option<Uuid>,
) -> Result<Option<PendingOAuthLogin>, sqlx::Error> {
    sqlx::query_as(
        "DELETE FROM oauth_pending_logins \
         WHERE nonce = $1 \
           AND created_at > now() - $2::bigint * interval '1 second' \
           AND ($3::uuid IS NULL OR user_id = $3) \
         RETURNING user_id, provider, code_verifier, account_id",
    )
    .bind(nonce)
    .bind(PENDING_OAUTH_TTL.num_seconds())
    .bind(claimant)
    .fetch_optional(pool)
    .await
}

/// `POST /api/v1/accounts/oauth/start` — begin a "Sign in with Claude" login.
///
/// Generates PKCE + a nonce, stashes a pending record, and returns the authorize URL for
/// the webui to open in a new tab. With `account_id` the finish attaches to that existing
/// account.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn oauth_start<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<OAuthStart>,
) -> Result<Json<OAuthStartResponse>, AppError> {
    // The attach target names its owner; otherwise the caller does.
    let uid = if let Some(account_id) = req.account_id {
        let owner = shareable_owner(Shareable::Account, account_id, state.pool()).await?;
        owner
            .filter(|o| ctx.owner_filter().is_none_or(|f| f == *o))
            .ok_or_else(|| AppError::not_found("no such account"))?
    } else {
        resolve_owner(&ctx, req.user_id)
            .map_err(|(s, Json(v))| AppError::new(s, v["error"].as_str().unwrap_or_default()))?
    };
    if !matches!(req.provider.as_str(), "anthropic" | "openai") {
        return Err(AppError::bad_request("provider must be anthropic|openai"));
    }

    let pool = state.pool();
    sweep_expired_logins(pool).await?;

    // PKCE verifier (high-entropy, URL-safe) doubles as the OAuth `state`, same
    // as better-ccflare. nonce keys the pending record (distinct from state so
    // the client never has to handle the verifier).
    let code_verifier = cctui_server_kernel::auth::mint_secret();
    let nonce = cctui_server_kernel::auth::mint_secret();
    let challenge = pkce_challenge(&code_verifier);

    let authorize_url = if req.provider == "openai" {
        // "Sign in with ChatGPT": auth.openai.com authorize with the codex
        // public client. The redirect is fixed to localhost:1455 (can't be
        // changed), so the browser redirect fails to load and the user pastes
        // the full callback URL back to us.
        format!(
            "{}?response_type=code&client_id={}&redirect_uri={}\
             &scope=openid%20profile%20email%20offline_access\
             &code_challenge={}&code_challenge_method=S256&state={}\
             &id_token_add_organizations=true&codex_cli_simplified_flow=true&prompt=login",
            gateway::openai_authorize_url(),
            urlencoding(&gateway::openai_client_id()),
            urlencoding(&gateway::openai_oauth_redirect_uri()),
            urlencoding(&challenge),
            urlencoding(&code_verifier),
        )
    } else {
        format!(
            "{}?code=true&client_id={}&response_type=code&redirect_uri={}\
             &scope=org:create_api_key%20user:profile%20user:inference\
             &code_challenge={}&code_challenge_method=S256&state={}",
            gateway::anthropic_authorize_url(),
            urlencoding(&gateway::anthropic_client_id()),
            urlencoding(&gateway::anthropic_oauth_redirect_uri()),
            urlencoding(&challenge),
            urlencoding(&code_verifier),
        )
    };

    let login = PendingOAuthLogin {
        user_id: uid,
        provider: req.provider,
        code_verifier,
        account_id: req.account_id,
    };
    stash_pending_login(pool, &nonce, &login).await?;

    Ok(Json(OAuthStartResponse { nonce, authorize_url }))
}

/// `POST /api/v1/accounts/oauth/finish` — exchange the pasted `code#state` for tokens and
/// store the credential.
///
/// Single-use: the pending record is consumed regardless of exchange outcome. Lands as a
/// provider under the `start` attach target when one was given; otherwise finds-or-creates
/// an account identity by `name` (re-running the flow for an existing name refreshes the
/// same-family credential in place — the Reauthenticate button).
// Linear handler: consume pending record, exchange code, store per provider.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn oauth_finish<S: AccountsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<OAuthFinish>,
) -> Result<(StatusCode, Json<AccountInfo>), AppError> {
    // Never let one user finish another user's login. Admin started the flow on
    // behalf of the owner stored in the record, so it may finish any pending
    // login. The account lands on the stored owner.
    let claimant = (!ctx.is_admin()).then_some(ctx.user_id);
    let Some(pending) = claim_pending_login(state.pool(), &req.nonce, claimant).await? else {
        tracing::warn!(admin = ctx.is_admin(), "oauth finish: unknown, expired or foreign login");
        return Err(AppError::bad_request("unknown or expired login"));
    };
    let uid = pending.user_id;

    // Resolve the target identity BEFORE the token exchange so a bad target
    // fails fast: an attach target must still exist and belong to the pending
    // owner; otherwise `name` finds-or-creates an identity after the exchange.
    let attach_target = if let Some(account_id) = pending.account_id {
        let owner = shareable_owner(Shareable::Account, account_id, state.pool()).await?;
        if owner != Some(uid) {
            return Err(AppError::not_found("no such account"));
        }
        Some(account_id)
    } else {
        if account_name_missing(req.name.as_deref()) {
            return Err(AppError::bad_request("name required"));
        }
        None
    };
    let name = req.name.as_deref().map(str::trim).unwrap_or_default();
    if sign_in_blocked(state.pool(), uid, attach_target, name, &pending.provider).await? {
        return Err(AppError::conflict(SIGN_IN_BLOCKED));
    }

    // The token exchange differs per provider: anthropic posts JSON with the
    // pasted `code#state`; openai/Codex posts a form-encoded body with the code
    // extracted from the pasted callback URL.
    let resp = if pending.provider == "openai" {
        let raw = req
            .callback_url
            .as_deref()
            .or(req.code.as_deref())
            .ok_or_else(|| AppError::bad_request("callback_url required"))?;
        let code = code_from_callback(raw)
            .filter(|c| !c.is_empty())
            .ok_or_else(|| AppError::bad_request("could not find code in callback URL"))?;

        let form = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", &gateway::openai_client_id()),
            ("redirect_uri", &gateway::openai_oauth_redirect_uri()),
            ("code_verifier", pending.code_verifier.as_str()),
        ];
        state.http_client().post(gateway::openai_token_url()).form(&form).send().await
    } else {
        let raw = req.code.as_deref().ok_or_else(|| AppError::bad_request("code required"))?;
        let (code, state_part) = split_code_state(raw);
        if code.is_empty() {
            return Err(AppError::bad_request("code required"));
        }
        // claude.ai sends `code#state`; the state must equal the verifier we issued.
        let oauth_state = state_part.unwrap_or_else(|| pending.code_verifier.clone());
        let body = serde_json::json!({
            "grant_type": "authorization_code",
            "code": code,
            "state": oauth_state,
            "client_id": gateway::anthropic_client_id(),
            "redirect_uri": gateway::anthropic_oauth_redirect_uri(),
            "code_verifier": pending.code_verifier,
        });
        state.http_client().post(gateway::anthropic_token_url()).json(&body).send().await
    };

    let resp = resp.map_err(|e| {
        tracing::error!("oauth token exchange transport error: {e}");
        AppError::new(StatusCode::BAD_GATEWAY, "token exchange failed")
    })?;
    if !resp.status().is_success() {
        let status = resp.status();
        let detail = resp.text().await.unwrap_or_default();
        tracing::error!(%status, "oauth token exchange rejected: {detail}");
        return Err(AppError::bad_request("token exchange rejected — check the pasted code/URL"));
    }
    let tok: OAuthTokenResponse = resp.json().await.map_err(|e| {
        tracing::error!("oauth token exchange decode error: {e}");
        AppError::new(StatusCode::BAD_GATEWAY, "token exchange decode failed")
    })?;

    // For Codex, pull the chatgpt account id out of the id_token so the gateway
    // can send the `Chatgpt-Account-Id` header upstream.
    let provider_account_id = tok
        .id_token
        .as_deref()
        .and_then(chatgpt_account_id_from_id_token)
        .filter(|_| pending.provider == "openai");

    let key = state.vault_key();
    let enc_refresh = cctui_crypto::encrypt(&tok.refresh_token, &key);
    let enc_access = cctui_crypto::encrypt(&tok.access_token, &key);
    let expires_at = tok.expires_in.map(|s| Utc::now() + Duration::seconds(s));

    // Resolve the identity: the attach target, or find-or-create by name.
    let account_id: Uuid = if let Some(aid) = attach_target {
        aid
    } else {
        // `name` was checked non-empty above when attach_target is None.
        sqlx::query_scalar(
            "INSERT INTO accounts (user_id, name) VALUES ($1, $2) \
             ON CONFLICT (user_id, name) DO UPDATE SET updated_at = now() \
             RETURNING id",
        )
        .bind(uid)
        .bind(name)
        .fetch_one(state.pool())
        .await?
    };

    let signed_in = SignedIn {
        provider: &pending.provider,
        enc_refresh: &enc_refresh,
        enc_access: &enc_access,
        expires_at,
        provider_account_id: provider_account_id.as_deref(),
    };
    let pid = store_signed_in(state.pool(), uid, account_id, &signed_in)
        .await?
        .ok_or_else(|| AppError::conflict(SIGN_IN_BLOCKED))?;
    // Fresh credentials → drop the in-memory reauth gate too, so
    // the gateway's success path doesn't think it still needs clearing.
    state.account_reauth().remove(&pid);
    state.account_signed_in(pid);
    let info = fetch_account_info(&state, account_id, None).await?.ok_or_else(|| {
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR, "account vanished after login")
    })?;
    Ok((StatusCode::CREATED, Json(info)))
}

const SIGN_IN_BLOCKED: &str = "this account already holds an endpoint of the same kind — sign in \
                               under another account name, or remove that endpoint first";

/// The tokens of a finished sign-in, sealed.
struct SignedIn<'a> {
    provider: &'a str,
    enc_refresh: &'a str,
    enc_access: &'a str,
    expires_at: Option<DateTime<Utc>>,
    provider_account_id: Option<&'a str>,
}

/// Whether the account a sign-in is for (`target`, else `user`'s one called `name`) holds
/// another kind of credential in that family. Asked before the one-time code is spent;
/// [`store_signed_in`] decides.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user, provider = provider))]
async fn sign_in_blocked(
    pool: &sqlx::PgPool,
    user: Uuid,
    target: Option<Uuid>,
    name: &str,
    provider: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS ( \
             SELECT 1 FROM account_providers p JOIN accounts a ON a.id = p.account_id \
              WHERE CASE WHEN $1::uuid IS NULL THEN a.user_id = $2 AND a.name = $3 \
                         ELSE a.id = $1 END \
                AND p.family = $4 AND (p.provider <> $5 OR p.managed))",
    )
    .bind(target)
    .bind(user)
    .bind(name)
    .bind(gateway::Family::from_provider(provider).label())
    .bind(provider)
    .fetch_one(pool)
    .await
}

/// Upsert on `(account_id, family)`: a first login inserts; re-running the flow against the
/// same account (the Reauthenticate button) refreshes the credential in place and clears any
/// `needs_reauth` flag.
///
/// `None` when the family's row is another kind of credential, or managed.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user, account_id = %account)
)]
async fn store_signed_in(
    pool: &sqlx::PgPool,
    user: Uuid,
    account: Uuid,
    signed_in: &SignedIn<'_>,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO account_providers AS p \
            (user_id, account_id, provider, encrypted_refresh_token, encrypted_access_token, \
             expires_at, provider_account_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (account_id, family) DO UPDATE SET \
             encrypted_refresh_token  = EXCLUDED.encrypted_refresh_token, \
             encrypted_access_token   = EXCLUDED.encrypted_access_token, \
             expires_at               = EXCLUDED.expires_at, \
             provider_account_id      = EXCLUDED.provider_account_id, \
             base_url = NULL, auth_scheme = 'oauth', usage_probe = NULL, \
             needs_reauth = false, last_auth_error = NULL, last_auth_error_at = NULL \
           WHERE p.provider = EXCLUDED.provider AND NOT p.managed \
         RETURNING p.id",
    )
    .bind(user)
    .bind(account)
    .bind(signed_in.provider)
    .bind(signed_in.enc_refresh)
    .bind(signed_in.enc_access)
    .bind(signed_in.expires_at)
    .bind(signed_in.provider_account_id)
    .fetch_optional(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, account_id = %id))]
pub async fn require_account_owner(
    state: &impl AccountsContext,
    ctx: &AuthContext,
    id: Uuid,
) -> Result<Uuid, AppError> {
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM accounts \
         WHERE id = $1 AND ($2::uuid IS NULL OR user_id = $2)",
    )
    .bind(id)
    .bind(ctx.owner_filter())
    .fetch_optional(state.pool())
    .await?;
    owner.ok_or_else(|| AppError::not_found("no such account"))
}

#[cfg(test)]
mod usage_totals_tests {
    use super::{PROVIDER_SELECT, fetch_provider_info};
    use cctui_server_kernel::schema::core::{MIGRATIONS, bootstrap};
    use cctui_server_kernel::test_support::with_isolated_database;
    use sqlx::PgPool;
    use uuid::Uuid;

    /// Per-provider totals aggregated over every session's usage at read time.
    const AGGREGATE: &str = "SELECT p.id, \
            (COALESCE(t.input_tokens,0) + COALESCE(t.output_tokens,0) \
             + COALESCE(t.cache_read_tokens,0) + COALESCE(t.cache_creation_tokens,0))::bigint, \
            (CASE \
               WHEN p.family IN ('fireworks', 'google') THEN COALESCE(fw.usd, 0) * 1000000.0 \
               WHEN p.provider = 'openai' THEN \
                 COALESCE(t.input_tokens,0)*1.25 + COALESCE(t.output_tokens,0)*10 \
                 + COALESCE(t.cache_read_tokens,0)*0.125 + COALESCE(t.cache_creation_tokens,0)*1.25 \
               ELSE \
                 COALESCE(t.input_tokens,0)*3 + COALESCE(t.output_tokens,0)*15 \
                 + COALESCE(t.cache_read_tokens,0)*0.3 + COALESCE(t.cache_creation_tokens,0)*3.75 \
             END / 1000000.0)::double precision \
         FROM account_providers p \
         LEFT JOIN LATERAL ( \
             SELECT SUM(stu.input_tokens) AS input_tokens, \
                    SUM(stu.output_tokens) AS output_tokens, \
                    SUM(stu.cache_read_tokens) AS cache_read_tokens, \
                    SUM(stu.cache_creation_tokens) AS cache_creation_tokens \
             FROM session_tokens st \
             JOIN session_usage_totals stu ON stu.session_id = st.session_id \
             WHERE st.account_id = p.id \
         ) t ON true \
         LEFT JOIN LATERAL ( \
             SELECT SUM(( \
                      (stu.input_tokens + stu.cache_creation_tokens) \
                        * COALESCE((m.value->>'price_input_per_mtok')::double precision, 0) \
                      + stu.cache_read_tokens \
                        * COALESCE((m.value->>'price_cached_input_per_mtok')::double precision, 0) \
                      + stu.output_tokens \
                        * COALESCE((m.value->>'price_output_per_mtok')::double precision, 0) \
                    ) / 1000000.0) AS usd \
             FROM session_tokens st \
             JOIN session_usage_totals stu ON stu.session_id = st.session_id \
             JOIN jsonb_array_elements( \
                    CASE WHEN jsonb_typeof(p.models) = 'array' THEN p.models ELSE '[]'::jsonb END \
                  ) m ON m.value->>'model' = stu.model \
             WHERE st.account_id = p.id \
         ) fw ON p.family IN ('fireworks', 'google') \
         ORDER BY p.id";

    type Totals = Vec<(Uuid, i64, f64)>;

    /// Every write that moves a provider's totals, in an order where each step still
    /// has rows to act on.
    const STEPS: [(&str, &str); 11] = [
        (
            "usage added",
            "INSERT INTO session_token_usage (session_id, message_id, model, input_tokens, \
             output_tokens) VALUES ('s1', 'm9', 'claude-x', 7, 11)",
        ),
        (
            "usage re-recorded",
            "UPDATE session_token_usage SET output_tokens = output_tokens + 5 \
             WHERE session_id = 's3'",
        ),
        (
            "usage model changed",
            "UPDATE session_token_usage SET model = 'fw-b' \
             WHERE session_id = 's3' AND message_id = 'm1'",
        ),
        (
            "usage deleted",
            "DELETE FROM session_token_usage WHERE session_id = 's2' AND message_id = 'm1'",
        ),
        ("token touched", "UPDATE session_tokens SET last_used_at = now()"),
        (
            "token rebound",
            "UPDATE session_tokens SET account_id = \
               (SELECT p.id FROM account_providers p JOIN accounts a ON a.id = p.account_id \
                WHERE a.name = 'two') \
             WHERE token_hash = 't-1a'",
        ),
        (
            "session rekeyed",
            "UPDATE session_tokens SET session_id = 's5' WHERE session_id = 's1'; \
             UPDATE session_token_usage SET session_id = 's5' WHERE session_id = 's1'",
        ),
        (
            "token added after usage",
            "INSERT INTO session_tokens (token_hash, session_id, account_id) \
             SELECT 't-3a', 's3', account_id FROM session_tokens WHERE token_hash = 't-4a'",
        ),
        ("duplicate token deleted", "DELETE FROM session_tokens WHERE token_hash = 't-4b'"),
        ("session deleted", "DELETE FROM sessions WHERE id = 's3'"),
        ("provider deleted", "DELETE FROM account_providers WHERE provider = 'openai'"),
    ];

    struct Seed {
        anthropic: Uuid,
        fireworks: Uuid,
        spare: Uuid,
    }

    async fn aggregate(pool: &PgPool) -> Totals {
        sqlx::query_as(AGGREGATE).fetch_all(pool).await.unwrap()
    }

    async fn listed(pool: &PgPool) -> Totals {
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, total_tokens, est_cost_usd FROM ({PROVIDER_SELECT}) q ORDER BY id"
        )))
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn assert_listing_matches(pool: &PgPool, step: &str) -> Totals {
        let (want, got) = (aggregate(pool).await, listed(pool).await);
        assert_eq!(want.len(), got.len(), "{step}");
        for ((wid, wtok, wusd), (gid, gtok, gusd)) in want.iter().zip(&got) {
            assert_eq!((wid, wtok), (gid, gtok), "{step}");
            let tolerance = 1e-9 * wusd.abs().max(1.0);
            assert!((wusd - gusd).abs() <= tolerance, "{step}: {wusd} vs {gusd}");
        }
        got
    }

    async fn exec(pool: &PgPool, sql: &'static str) {
        sqlx::raw_sql(sql).execute(pool).await.unwrap();
    }

    /// Apply the totals migration the way the schema runner does, in one transaction.
    async fn migrate_totals(pool: &PgPool) {
        let migration = MIGRATIONS.iter().find(|m| m.version == 11).expect("totals migration");
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(migration.sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn provider(pool: &PgPool, user: Uuid, account: Uuid, kind: &str) -> Uuid {
        let models = (kind == "fireworks").then(|| {
            serde_json::json!([
                {
                    "model": "fw-a",
                    "price_input_per_mtok": 0.9,
                    "price_cached_input_per_mtok": 0.45,
                    "price_output_per_mtok": 0.9,
                },
                { "model": "fw-b", "price_input_per_mtok": 3.0, "price_output_per_mtok": 8.0 },
            ])
        });
        sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider, models) \
             VALUES ($1, $2, $3, $4) RETURNING id",
        )
        .bind(user)
        .bind(account)
        .bind(kind)
        .bind(models)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn token(pool: &PgPool, hash: &str, session: &str, provider: Uuid) {
        sqlx::query(
            "INSERT INTO session_tokens (token_hash, session_id, account_id) VALUES ($1, $2, $3)",
        )
        .bind(hash)
        .bind(session)
        .bind(provider)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn usage(pool: &PgPool, session: &str, message: &str, model: Option<&str>, n: [i64; 4]) {
        sqlx::query(
            "INSERT INTO session_token_usage (session_id, message_id, model, input_tokens, \
             output_tokens, cache_read_tokens, cache_creation_tokens) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(session)
        .bind(message)
        .bind(model)
        .bind(n[0])
        .bind(n[1])
        .bind(n[2])
        .bind(n[3])
        .execute(pool)
        .await
        .unwrap();
    }

    /// Two accounts, four providers and five sessions. One session bills two providers,
    /// one holds two tokens on the same provider, and tokens land before and after usage.
    async fn seed(pool: &PgPool) -> Seed {
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), 'usage', 'usage-hash') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let machine: Uuid = sqlx::query_scalar(
            "INSERT INTO machines (id, user_id, name, key_hash) \
             VALUES (gen_random_uuid(), $1, 'm', 'mk') RETURNING id",
        )
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap();
        let mut accounts = Vec::new();
        for name in ["one", "two"] {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id",
            )
            .bind(user)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
            accounts.push(id);
        }
        let (one, two) = (accounts[0], accounts[1]);
        let anthropic = provider(pool, user, one, "anthropic").await;
        let openai = provider(pool, user, one, "openai").await;
        let fireworks = provider(pool, user, one, "fireworks").await;
        let spare = provider(pool, user, two, "anthropic").await;
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir) \
             SELECT s, 'm', $1, $2, '/w' FROM unnest(ARRAY['s1', 's2', 's3', 's4', 's5']) s",
        )
        .bind(machine)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
        token(pool, "t-1a", "s1", anthropic).await;
        token(pool, "t-1o", "s1", openai).await;
        token(pool, "t-2", "s2", openai).await;
        token(pool, "t-3", "s3", fireworks).await;
        usage(pool, "s1", "m1", Some("claude-x"), [1_000, 200, 30_000, 4_000]).await;
        usage(pool, "s1", "m2", Some("claude-x"), [10, 20, 30, 40]).await;
        usage(pool, "s1", "m3", None, [5, 6, 7, 8]).await;
        usage(pool, "s2", "m1", Some("gpt-x"), [3_000, 900, 12_000, 0]).await;
        usage(pool, "s3", "m1", Some("fw-a"), [70_000, 9_000, 1_000, 0]).await;
        usage(pool, "s3", "m2", Some("fw-b"), [123_457, 1_111, 0, 0]).await;
        usage(pool, "s3", "m3", Some("fw-unpriced"), [9, 9, 9, 9]).await;
        usage(pool, "s4", "m1", Some("claude-y"), [400, 50, 6_000, 700]).await;
        token(pool, "t-4a", "s4", anthropic).await;
        token(pool, "t-4b", "s4", anthropic).await;
        Seed { anthropic, fireworks, spare }
    }

    #[tokio::test]
    async fn the_backfill_reproduces_the_aggregated_listing() {
        with_isolated_database("provider_usage_backfill", |pool| async move {
            bootstrap(&pool).await.unwrap();
            exec(
                &pool,
                "DROP TABLE account_provider_usage_totals; \
                 DROP FUNCTION account_provider_usage_from_session() CASCADE; \
                 DROP FUNCTION account_provider_usage_from_token() CASCADE;",
            )
            .await;
            let seed = seed(&pool).await;
            let before = aggregate(&pool).await;
            assert!(before.iter().filter(|(_, tokens, _)| *tokens > 0).count() >= 3, "{before:?}");
            migrate_totals(&pool).await;
            let after = assert_listing_matches(&pool, "backfilled").await;
            let anthropic = after.iter().find(|(id, ..)| *id == seed.anthropic).unwrap();
            assert_eq!(anthropic.1, 35_200 + 100 + 26 + 2 * 7_150);
            migrate_totals(&pool).await;
            assert_listing_matches(&pool, "backfill rerun").await;
        })
        .await;
    }

    #[tokio::test]
    async fn usage_writes_survive_a_schema_installed_in_pg_temp() {
        let Some(url) = cctui_server_kernel::test_support::db_url("provider_usage_pg_temp") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET search_path=pg_temp").execute(conn).await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        for migration in MIGRATIONS {
            let ddl = migration.sql.replace("public.", "pg_temp.");
            sqlx::raw_sql(sqlx::AssertSqlSafe(ddl)).execute(&pool).await.unwrap();
        }
        let seed = seed(&pool).await;
        let usage: i64 = sqlx::query_scalar("SELECT count(*) FROM session_token_usage")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(usage, 8, "every seeded usage row is written");
        let listed = assert_listing_matches(&pool, "pg_temp schema").await;
        let anthropic = listed.iter().find(|(id, ..)| *id == seed.anthropic).unwrap();
        assert_eq!(anthropic.1, 35_200 + 100 + 26 + 2 * 7_150);
        for (step, sql) in STEPS {
            exec(&pool, sql).await;
            assert_listing_matches(&pool, step).await;
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn running_totals_follow_every_usage_and_token_write() {
        with_isolated_database("provider_usage_live", |pool| async move {
            bootstrap(&pool).await.unwrap();
            let seed = seed(&pool).await;
            assert_listing_matches(&pool, "seeded").await;
            for (step, sql) in STEPS {
                exec(&pool, sql).await;
                assert_listing_matches(&pool, step).await;
            }
            let want = aggregate(&pool).await;
            for id in [seed.anthropic, seed.spare, seed.fireworks] {
                let info = fetch_provider_info(&pool, id).await.unwrap().expect("provider row");
                let row = want.iter().find(|(wid, ..)| *wid == id).unwrap();
                assert_eq!(info.total_tokens, row.1, "{id}");
                assert!(row.1 > 0 || id == seed.fireworks, "{id} lost its totals");
            }
        })
        .await;
    }
}

#[cfg(test)]
mod pending_login_tests {
    use super::{
        PENDING_OAUTH_TTL, PendingOAuthLogin, claim_pending_login, stash_pending_login,
        sweep_expired_logins,
    };
    use cctui_server_kernel::schema::core::bootstrap;
    use cctui_server_kernel::test_support::with_isolated_database;
    use sqlx::PgPool;
    use uuid::Uuid;

    /// A second pool on the same database: a replica that never saw the start.
    async fn other_replica(pool: &PgPool) -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap()
    }

    async fn user(pool: &PgPool) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(format!("oauth-{id}"))
            .bind(format!("kh-{id}"))
            .execute(pool)
            .await
            .unwrap();
        id
    }

    fn login(user_id: Uuid, account_id: Option<Uuid>) -> PendingOAuthLogin {
        PendingOAuthLogin {
            user_id,
            provider: "openai".into(),
            code_verifier: format!("verifier-{user_id}"),
            account_id,
        }
    }

    async fn pending(pool: &PgPool) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM oauth_pending_logins")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_login_started_on_one_replica_finishes_on_another() {
        with_isolated_database("oauth_pending_cross_replica", |a| async move {
            bootstrap(&a).await.unwrap();
            let b = other_replica(&a).await;
            let owner = user(&a).await;
            let account: Uuid = sqlx::query_scalar(
                "INSERT INTO accounts (user_id, name) VALUES ($1, 'work') RETURNING id",
            )
            .bind(owner)
            .fetch_one(&a)
            .await
            .unwrap();
            stash_pending_login(&a, "n-cross", &login(owner, Some(account))).await.unwrap();

            let got = claim_pending_login(&b, "n-cross", Some(owner)).await.unwrap();
            let got = got.expect("the other replica resolves the pending login");
            assert_eq!(got.user_id, owner);
            assert_eq!(got.provider, "openai");
            assert_eq!(got.code_verifier, format!("verifier-{owner}"));
            assert_eq!(got.account_id, Some(account));
            b.close().await;
        })
        .await;
    }

    #[tokio::test]
    async fn a_pending_login_is_single_use_across_replicas() {
        with_isolated_database("oauth_pending_single_use", |a| async move {
            bootstrap(&a).await.unwrap();
            let b = other_replica(&a).await;
            let owner = user(&a).await;
            stash_pending_login(&a, "n-once", &login(owner, None)).await.unwrap();

            assert!(claim_pending_login(&b, "n-once", Some(owner)).await.unwrap().is_some());
            assert!(claim_pending_login(&b, "n-once", Some(owner)).await.unwrap().is_none());
            assert!(claim_pending_login(&a, "n-once", Some(owner)).await.unwrap().is_none());
            assert!(claim_pending_login(&a, "n-unknown", None).await.unwrap().is_none());
            b.close().await;
        })
        .await;
    }

    #[tokio::test]
    async fn an_expired_pending_login_is_not_claimable_and_is_swept() {
        with_isolated_database("oauth_pending_expired", |a| async move {
            bootstrap(&a).await.unwrap();
            let b = other_replica(&a).await;
            let owner = user(&a).await;
            stash_pending_login(&a, "n-stale", &login(owner, None)).await.unwrap();
            stash_pending_login(&a, "n-fresh", &login(owner, None)).await.unwrap();
            sqlx::query(
                "UPDATE oauth_pending_logins \
                 SET created_at = now() - $1::bigint * interval '1 second' - interval '1 minute' \
                 WHERE nonce = 'n-stale'",
            )
            .bind(PENDING_OAUTH_TTL.num_seconds())
            .execute(&a)
            .await
            .unwrap();

            assert!(claim_pending_login(&b, "n-stale", Some(owner)).await.unwrap().is_none());
            sweep_expired_logins(&b).await.unwrap();
            assert_eq!(pending(&a).await, 1, "the sweep drops only the expired login");
            assert!(claim_pending_login(&b, "n-fresh", Some(owner)).await.unwrap().is_some());
            b.close().await;
        })
        .await;
    }

    #[tokio::test]
    async fn another_users_pending_login_is_not_claimable() {
        with_isolated_database("oauth_pending_foreign", |a| async move {
            bootstrap(&a).await.unwrap();
            let b = other_replica(&a).await;
            let (owner, intruder) = (user(&a).await, user(&a).await);
            stash_pending_login(&a, "n-owned", &login(owner, None)).await.unwrap();
            stash_pending_login(&a, "n-admin", &login(owner, None)).await.unwrap();

            assert!(claim_pending_login(&b, "n-owned", Some(intruder)).await.unwrap().is_none());
            assert_eq!(pending(&a).await, 2, "a refused claim leaves the login in place");
            assert!(claim_pending_login(&b, "n-owned", Some(owner)).await.unwrap().is_some());
            let admin = claim_pending_login(&b, "n-admin", None).await.unwrap();
            assert_eq!(admin.map(|l| l.user_id), Some(owner), "the admin token may finish it");
            b.close().await;
        })
        .await;
    }
}

#[cfg(test)]
mod signed_in_tests {
    use super::{SignedIn, sign_in_blocked, store_signed_in};
    use cctui_server_kernel::schema::core::bootstrap;
    use cctui_server_kernel::test_support::with_isolated_database;
    use sqlx::PgPool;
    use uuid::Uuid;

    type Row = (String, Option<String>, String, Option<String>);

    const fn login(provider: &str) -> SignedIn<'_> {
        SignedIn {
            provider,
            enc_refresh: "new-refresh",
            enc_access: "new-access",
            expires_at: None,
            provider_account_id: None,
        }
    }

    async fn user(pool: &PgPool) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), 'signed-in', 'signed-in-hash') RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn account(pool: &PgPool, user: Uuid, name: &str) -> Uuid {
        sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
            .bind(user)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn endpoint(pool: &PgPool, user: Uuid, account: Uuid, provider: &str, managed: bool) {
        sqlx::query(
            "INSERT INTO account_providers \
                 (user_id, account_id, provider, encrypted_access_token, base_url, auth_scheme, \
                  managed) \
             VALUES ($1, $2, $3, 'old-access', 'https://proxy.example', 'bearer', $4)",
        )
        .bind(user)
        .bind(account)
        .bind(provider)
        .bind(managed)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn stored(pool: &PgPool, account: Uuid) -> Row {
        sqlx::query_as(
            "SELECT provider, base_url, auth_scheme, encrypted_access_token \
               FROM account_providers WHERE account_id = $1",
        )
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn row(provider: &str, base_url: Option<&str>, scheme: &str, access: &str) -> Row {
        (
            provider.to_owned(),
            base_url.map(str::to_owned),
            scheme.to_owned(),
            Some(access.to_owned()),
        )
    }

    #[tokio::test]
    async fn a_sign_in_replaces_only_its_own_kind() {
        with_isolated_database("oauth_sign_in_over_endpoint", |pool| async move {
            bootstrap(&pool).await.unwrap();
            let owner = user(&pool).await;
            for (name, endpoint_kind, managed, native) in [
                ("claude", "anthropic-compatible", false, "anthropic"),
                ("chatgpt", "openai-compatible", false, "openai"),
                ("litellm", "anthropic-compatible", true, "anthropic"),
            ] {
                let id = account(&pool, owner, name).await;
                endpoint(&pool, owner, id, endpoint_kind, managed).await;
                assert!(sign_in_blocked(&pool, owner, None, name, native).await.unwrap());
                assert!(sign_in_blocked(&pool, owner, Some(id), "", native).await.unwrap());
                let landed = store_signed_in(&pool, owner, id, &login(native)).await.unwrap();
                assert_eq!(landed, None, "{name}");
                assert_eq!(
                    stored(&pool, id).await,
                    row(endpoint_kind, Some("https://proxy.example"), "bearer", "old-access"),
                    "the endpoint and its key stay as they were"
                );
            }
            assert!(!sign_in_blocked(&pool, owner, None, "claude", "openai").await.unwrap());
            assert!(!sign_in_blocked(&pool, owner, None, "unused", "anthropic").await.unwrap());
        })
        .await;
    }

    #[tokio::test]
    async fn signing_in_again_renews_the_credential() {
        with_isolated_database("oauth_sign_in_again", |pool| async move {
            bootstrap(&pool).await.unwrap();
            let owner = user(&pool).await;
            let id = account(&pool, owner, "work").await;
            endpoint(&pool, owner, id, "anthropic", false).await;
            assert!(!sign_in_blocked(&pool, owner, None, "work", "anthropic").await.unwrap());
            let first = store_signed_in(&pool, owner, id, &login("anthropic")).await.unwrap();
            assert!(first.is_some());
            assert_eq!(stored(&pool, id).await, row("anthropic", None, "oauth", "new-access"));
            let again = store_signed_in(&pool, owner, id, &login("anthropic")).await.unwrap();
            assert_eq!(again, first, "Reauthenticate keeps the row");
        })
        .await;
    }
}
