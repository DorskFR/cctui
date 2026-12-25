//! Exchange a Cloudflare Access application assertion for a browser session.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use cctui_server_kernel::auth;
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;
use chrono::{DateTime, Utc};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::auth::{BrowserSession, mint_browser_session};

const CLOCK_SKEW_SECS: i64 = 15;
const ASSERTION: &str = "cf-access-jwt-assertion";
const CACHE_TTL: Duration = Duration::from_mins(15);
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
const MAX_JWKS_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct KeyCache {
    keys: JwkSet,
    fetched_at: Option<Instant>,
    attempted_at: Option<Instant>,
}

pub struct CloudflareAccess {
    issuer: String,
    validation: Validation,
    users: HashMap<String, Uuid>,
    only: bool,
    client: reqwest::Client,
    cache: Mutex<KeyCache>,
}

impl CloudflareAccess {
    /// Read the operator's configuration once at startup.
    ///
    /// # Errors
    ///
    /// Returns an error for incomplete or invalid configuration or if the HTTP
    /// client could not be built.
    pub fn from_env() -> Result<Option<Arc<Self>>, String> {
        fn setting(name: &str) -> String {
            std::env::var(name).unwrap_or_default().trim().to_owned()
        }

        let domain = setting("CCTUI_CF_ACCESS_TEAM_DOMAIN");
        let aud = setting("CCTUI_CF_ACCESS_AUD");
        let only = match setting("CCTUI_CF_ACCESS_ONLY").as_str() {
            "" | "false" | "0" => false,
            "true" | "1" => true,
            _ => return Err("CCTUI_CF_ACCESS_ONLY must be true or false".to_owned()),
        };
        if domain.is_empty() && aud.is_empty() && !only {
            return Ok(None);
        }
        Self::new(&domain, &aud, &setting("CCTUI_CF_ACCESS_USERS"), only).map(Arc::new).map(Some)
    }

    fn new(domain: &str, aud: &str, users: &str, only: bool) -> Result<Self, String> {
        let domain = domain.to_ascii_lowercase();
        let team = domain.strip_suffix(".cloudflareaccess.com").unwrap_or_default();
        if team.is_empty()
            || team.len() > 63
            || team.starts_with('-')
            || team.ends_with('-')
            || !team.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return Err("CCTUI_CF_ACCESS_TEAM_DOMAIN must be a team.cloudflareaccess.com hostname"
                .to_owned());
        }
        let audiences: Vec<&str> =
            aud.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if audiences.is_empty() {
            return Err("CCTUI_CF_ACCESS_AUD must contain at least one audience".to_owned());
        }
        let mut mapped = HashMap::new();
        for entry in users.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (email, user) =
                entry.split_once('=').ok_or("CCTUI_CF_ACCESS_USERS expects email=UUID entries")?;
            let email =
                normalized_email(email).ok_or("CCTUI_CF_ACCESS_USERS has an invalid email")?;
            let user = Uuid::parse_str(user.trim())
                .map_err(|_| "CCTUI_CF_ACCESS_USERS expects a user UUID")?;
            if mapped.insert(email, user).is_some() {
                return Err("CCTUI_CF_ACCESS_USERS has a duplicate email".to_owned());
            }
        }

        let issuer = format!("https://{domain}");
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&issuer]);
        validation.set_audience(&audiences);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = CLOCK_SKEW_SECS.unsigned_abs();

        cctui_server_kernel::client::install_crypto_provider();
        let client = reqwest::Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| format!("could not initialize Cloudflare Access HTTP client: {e}"))?;
        Ok(Self { issuer, validation, users: mapped, only, client, cache: Mutex::default() })
    }

    async fn fetch_keys(&self) -> Result<JwkSet, AppError> {
        let mut response = self
            .client
            .get(format!("{}/cdn-cgi/access/certs", self.issuer))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| keys_unavailable())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| keys_unavailable())? {
            if bytes.len() + chunk.len() > MAX_JWKS_BYTES {
                return Err(keys_unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| keys_unavailable())
    }

    async fn key(&self, kid: &str) -> Result<DecodingKey, AppError> {
        // Serialize refreshes. An unknown kid can trigger rotation before TTL,
        // but even a stream of distinct kids gets at most one fetch per interval.
        let mut cache = self.cache.lock().await;
        let fresh = cache.fetched_at.is_some_and(|at| at.elapsed() < CACHE_TTL);
        if (!fresh || cache.keys.find(kid).is_none())
            && cache.attempted_at.is_none_or(|at| at.elapsed() >= REFRESH_INTERVAL)
        {
            cache.attempted_at = Some(Instant::now());
            cache.keys = self.fetch_keys().await?;
            cache.fetched_at = Some(Instant::now());
        }
        if cache.fetched_at.is_none_or(|at| at.elapsed() >= CACHE_TTL) {
            return Err(keys_unavailable());
        }
        let jwk = cache.keys.find(kid).ok_or_else(invalid_assertion)?;
        let jsonwebtoken::jwk::AlgorithmParameters::RSA(rsa) = &jwk.algorithm else {
            return Err(invalid_assertion());
        };
        let key = DecodingKey::from_rsa_components(&rsa.n, &rsa.e);
        drop(cache);
        key.map_err(|_| invalid_assertion())
    }

    async fn verify(&self, token: &str) -> Result<Identity, AppError> {
        let header = decode_header(token).map_err(|_| invalid_assertion())?;
        if header.alg != Algorithm::RS256 {
            return Err(invalid_assertion());
        }
        let kid = header.kid.filter(|kid| !kid.is_empty()).ok_or_else(invalid_assertion)?;
        let key = self.key(&kid).await?;
        let claims = decode::<Claims>(token, &key, &self.validation)
            .map_err(|_| invalid_assertion())?
            .claims;
        let email =
            claims.email.as_deref().and_then(normalized_email).ok_or_else(invalid_assertion)?;
        let expires_at = DateTime::from_timestamp(claims.exp.saturating_add(CLOCK_SKEW_SECS), 0)
            .ok_or_else(invalid_assertion)?;
        let signed_in_at = claims
            .iat
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .map_or(DateTime::UNIX_EPOCH, |at| at.min(Utc::now()));
        Ok(Identity { email, signed_in_at, expires_at })
    }
}

#[derive(Deserialize)]
struct Claims {
    email: Option<String>,
    exp: i64,
    iat: Option<i64>,
}

struct Identity {
    email: String,
    /// When Access issued the assertion: its cookie can be exchanged again and
    /// again, and only the first time is a sign-in. Long ago if it does not say.
    signed_in_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

fn normalized_email(email: &str) -> Option<String> {
    let email = email.trim();
    let (local, domain) = email.split_once('@')?;
    (!local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !email.chars().any(char::is_whitespace))
    .then(|| email.to_ascii_lowercase())
}

fn invalid_assertion() -> AppError {
    AppError::new(StatusCode::UNAUTHORIZED, "invalid Cloudflare Access application assertion")
}

fn keys_unavailable() -> AppError {
    AppError::new(StatusCode::SERVICE_UNAVAILABLE, "Cloudflare Access signing keys are unavailable")
}

fn unmapped_user() -> AppError {
    AppError::new(
        StatusCode::FORBIDDEN,
        "Cloudflare Access email is not linked to an active cctui user",
    )
}

fn assertion(headers: &HeaderMap) -> Option<&str> {
    if let Some(value) = headers.get(ASSERTION) {
        return value.to_str().ok();
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == "CF_Authorization").then_some(value)
        })
}

/// Read public sign-in settings. With no configuration this endpoint is inert.
#[expect(clippy::unused_async, reason = "Axum handlers are async")]
pub async fn config(access: Option<Extension<Arc<CloudflareAccess>>>) -> Response {
    let Some(Extension(access)) = access else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(serde_json::json!({ "only": access.only })))
        .into_response()
}

/// Verify an Access assertion and open a session for its mapped user.
///
/// # Errors
///
/// Returns 401 for invalid assertions, 403 for unlinked users or cross-origin
/// browser requests, 404 when disabled and 503 when keys cannot be fetched.
pub async fn login<S: KernelContext>(
    State(state): State<S>,
    access: Option<Extension<Arc<CloudflareAccess>>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let Extension(access) = access
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "Cloudflare Access is disabled"))?;
    // This route uses a browser credential set by the proxy. Reject cross-origin
    // browser POSTs even when the calling origin is allowed to use the API.
    match headers.get("sec-fetch-site").and_then(|value| value.to_str().ok()) {
        Some("same-origin") => {}
        None if !headers.contains_key(header::ORIGIN) => {}
        _ => {
            return Err(AppError::new(
                StatusCode::FORBIDDEN,
                "Cloudflare Access requires a same-origin request",
            ));
        }
    }
    let identity = access.verify(assertion(&headers).ok_or_else(invalid_assertion)?).await?;
    let user = *access.users.get(&identity.email).ok_or_else(unmapped_user)?;

    let pool = state.pool();
    let mut tx = pool.begin().await?;
    let live: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM users WHERE id = $1 AND revoked_at IS NULL AND disabled_at IS NULL FOR SHARE",
    )
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Err(unmapped_user());
    }
    let (token, key_id) = mint_browser_session(
        &mut tx,
        user,
        BrowserSession::CloudflareAccess,
        "Cloudflare Access",
        identity.signed_in_at,
        identity.expires_at,
    )
    .await?;
    tx.commit().await?;
    super::auth::prune_browser_sessions(pool, BrowserSession::CloudflareAccess).await;
    tracing::info!(user_id = %user, %key_id, "Cloudflare Access login");
    Ok(([(header::SET_COOKIE, auth::set_auth_cookie(&token, true))], StatusCode::NO_CONTENT)
        .into_response())
}

#[cfg(test)]
mod tests;
