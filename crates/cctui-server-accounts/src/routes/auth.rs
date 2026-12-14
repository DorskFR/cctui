//! Browser auth-cookie endpoints.
//!
//! The bearer token rides an `HttpOnly`+`SameSite`+`Secure` cookie, never a
//! `?token=` query (which leaks into proxy/access logs; no WS upgrade accepts
//! one). These two endpoints move the credential into that cookie:
//! `login` validates a presented token and sets the cookie; `logout` clears it.
//! Passkey and Cloudflare Access sign-ins mint browser keys using the same cookie.
//! Both live OUTSIDE the `auth_middleware` group (login cannot require prior
//! auth). After login, `auth_middleware` and the WS upgrade resolve the cookie
//! via [`cctui_server_kernel::auth::bearer_or_cookie`], and the webui reuses `GET /me` to probe
//! whether the cookie session is still valid.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use cctui_server_kernel::auth;
use cctui_server_kernel::key_authority::{CF_ACCESS_SESSION_KIND, Grant, PASSKEY_SESSION_KIND};

#[derive(Clone, Copy)]
pub(super) enum BrowserSession {
    Passkey(Uuid),
    CloudflareAccess,
}

impl BrowserSession {
    const fn kind(self) -> &'static str {
        match self {
            Self::Passkey(_) => PASSKEY_SESSION_KIND,
            Self::CloudflareAccess => CF_ACCESS_SESSION_KIND,
        }
    }
}

/// Mint a browser key inside the transaction that locked its active user.
pub(super) async fn mint_browser_session(
    conn: &mut PgConnection,
    user: Uuid,
    source: BrowserSession,
    label: &str,
    at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<(String, Uuid), sqlx::Error> {
    let token = auth::user_token(&auth::mint_secret());
    let preview = auth::token_preview(&token);
    let scopes = cctui_server_kernel::store::acls::user_ceiling(&mut *conn, user).await?;
    let key_id = auth::register_key(
        &mut *conn,
        auth::NewKey {
            user_id: user,
            key_hash: &auth::sha256_hex(&token),
            key_preview: Some(&preview),
            label: Some(label),
            kind: source.kind(),
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: match source {
                BrowserSession::Passkey(id) => Some(id),
                BrowserSession::CloudflareAccess => None,
            },
        },
        Grant::browser_login(scopes, expires_at),
    )
    .await?;
    super::passkeys::record_sign_in(conn, key_id, at).await?;
    Ok((token, key_id))
}

pub(super) async fn prune_browser_sessions(pool: &PgPool, source: BrowserSession) {
    let _ = sqlx::query(
        "DELETE FROM auth_keys WHERE kind = $1 AND expires_at < now() - interval '7 days'",
    )
    .bind(source.kind())
    .execute(pool)
    .await;
}

use cctui_server_kernel::context::KernelContext;

#[derive(Deserialize)]
pub struct LoginRequest {
    pub token: String,
}

/// `POST /api/v1/auth/login` — exchange a valid bearer token for the `HttpOnly`
/// auth cookie.
///
/// Unauthenticated by design: it validates the supplied token itself and only
/// sets the cookie for a person's key. Machine, dispatcher, worker and plugin
/// keys get 403.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "login"))]
pub async fn login<S: KernelContext>(
    State(state): State<S>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Response {
    let Some(principal) = state.auth_config().validate_principal(&req.token).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if !principal.kind.is_human() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ctx = principal.ctx;
    if let Err(e) =
        crate::routes::passkeys::record_sign_in(state.pool(), ctx.key_id, chrono::Utc::now()).await
    {
        tracing::warn!(key_id = %ctx.key_id, "could not record the sign-in: {e}");
    }
    let cookie = auth::set_auth_cookie(&req.token, auth::request_is_https(&headers));
    ([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response()
}

/// `POST /api/v1/auth/logout` — expire the auth cookie.
///
/// A passkey or Cloudflare Access session holds a server-side key minted for that
/// session alone, so logout revokes it too — otherwise signing out would leave a
/// live credential behind. A token session is untouched: its key is the user's,
/// and they did not ask us to throw it away. The cookie is cleared either way;
/// a failed revocation answers 500 so the browser does not report a clean
/// sign-out.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "logout"))]
pub async fn logout<S: KernelContext>(State(state): State<S>, headers: HeaderMap) -> Response {
    let mut status = StatusCode::NO_CONTENT;
    let mut cf_access = false;
    if let Some(token) = auth::bearer_or_cookie(&headers) {
        match revoke_session_key(state.pool(), &token).await {
            Ok((issued_workers, kind)) => {
                cf_access = kind.as_deref() == Some(CF_ACCESS_SESSION_KIND);
                if issued_workers {
                    state.auth_config().purge_all();
                } else {
                    state.auth_config().purge(&auth::sha256_hex(&token));
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "logout could not revoke the browser session key");
                status = StatusCode::INTERNAL_SERVER_ERROR;
                state.auth_config().purge(&auth::sha256_hex(&token));
            }
        }
    }
    let cookie = auth::clear_auth_cookie(cf_access || auth::request_is_https(&headers));
    let mut response = ([(header::SET_COOKIE, cookie)], status).into_response();
    if cf_access {
        response
            .headers_mut()
            .insert("x-cctui-cf-access-logout", axum::http::HeaderValue::from_static("1"));
    }
    response
}

/// Revoke a browser session at logout and report its kind and any live workers
/// it issued. The revoked row still identifies its login method on retry.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "revoke_session_key"))]
async fn revoke_session_key(
    pool: &PgPool,
    token: &str,
) -> Result<(bool, Option<String>), sqlx::Error> {
    let hash = auth::sha256_hex(token);
    let kind = sqlx::query_scalar(
        "UPDATE auth_keys SET revoked_at = COALESCE(revoked_at, now()) \
         WHERE key_hash = $1 AND kind IN ($2, $3) RETURNING kind",
    )
    .bind(&hash)
    .bind(PASSKEY_SESSION_KIND)
    .bind(CF_ACCESS_SESSION_KIND)
    .fetch_optional(pool)
    .await?;
    let issued_workers =
        kind.is_some() && super::passkeys::issued_live_workers(pool, &[hash]).await?;
    Ok((issued_workers, kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_server_kernel::test_support::{TestHost, unreachable_pool};

    #[tokio::test]
    async fn logout_answers_500_and_still_clears_the_cookie_when_revocation_fails() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "cctui_auth=some-token".parse().unwrap());
        let resp = logout(State(TestHost::new(unreachable_pool())), headers).await;
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let cookie = resp.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with("cctui_auth=;"), "{cookie}");
        assert!(cookie.contains("Max-Age=0"), "{cookie}");
    }

    #[tokio::test]
    async fn logout_without_a_credential_clears_the_cookie_with_204() {
        let resp = logout(State(TestHost::new(unreachable_pool())), HeaderMap::new()).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        assert!(resp.headers()[header::SET_COOKIE].to_str().unwrap().contains("Max-Age=0"));
    }
}
