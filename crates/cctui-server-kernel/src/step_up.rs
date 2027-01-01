//! A browser session proves its person again before it may hand out a
//! credential that outlives it, or take away the passkey it would be asked for.
//!
//! Attached by [`crate::authz::Routes::add_step_up`]. It looks at the key a
//! request resolved to, not at how the key travelled: a cookie's value sent as
//! a bearer token is the same session. Every other kind of key is a lasting
//! credential already and passes.

use axum::Json;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthConfig, AuthContext};
use crate::key_authority::{CF_ACCESS_SESSION_KIND, PASSKEY_SESSION_KIND};

/// How old a sign-in may be, in seconds.
pub const WINDOW_SECS: i64 = 10 * 60;

/// The `code` of the refusal: the client runs the passkey test and repeats.
pub const CODE: &str = "step_up_required";

const REFUSED: &str = "confirm with your passkey: this needs a sign-in from the last 10 minutes";

/// Whether `key_id` is a browser session whose person has a passkey to confirm
/// with and last signed in too long ago.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn is_stale(pool: &PgPool, key_id: Uuid) -> Result<bool, sqlx::Error> {
    let stale: Option<bool> = sqlx::query_scalar(
        "SELECT k.signed_in_at IS NULL \
                OR k.signed_in_at < now() - $2::bigint * interval '1 second' \
           FROM auth_keys k \
          WHERE k.id = $1 AND k.kind IN ($3, $4) \
            AND EXISTS (SELECT 1 FROM webauthn_credentials c WHERE c.user_id = k.user_id)",
    )
    .bind(key_id)
    .bind(WINDOW_SECS)
    .bind(PASSKEY_SESSION_KIND)
    .bind(CF_ACCESS_SESSION_KIND)
    .fetch_optional(pool)
    .await?;
    Ok(stale.unwrap_or(false))
}

/// How many days a passkey must be there before its sign-in counts as the person,
/// unless one that counts has added it.
///
/// Whoever has a key from a file can add a passkey made by a program. The person
/// sees it in their list, and has until then to take it away.
pub const PASSKEY_DAYS: i64 = 7;

/// Whether a key is a person at their browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InBrowser {
    Yes,
    No,
    /// By a passkey added this many days ago.
    Young(i64),
}

impl InBrowser {
    /// Why it doesn't count, `otherwise` where the passkey isn't the reason.
    #[must_use]
    pub fn refusal(self, otherwise: &str) -> Option<String> {
        let ago = match self {
            Self::Yes => return None,
            Self::No => return Some(otherwise.to_owned()),
            Self::Young(0) => "today".to_owned(),
            Self::Young(1) => "yesterday".to_owned(),
            Self::Young(days) => format!("{days} days ago"),
        };
        Some(format!(
            "this passkey was added {ago}: it can hand over a computer once it is \
             {PASSKEY_DAYS} days old. Sign in with an older one, if you have one"
        ))
    }
}

/// Whether `key_id` came from a person's sign-in in a browser, with Cloudflare
/// Access or a passkey that counts: one that counts has added it, or it has been
/// there for [`PASSKEY_DAYS`].
///
/// A person's other keys, the one of a device sign-in among them, lie in files,
/// and every program of that computer can read them: such a key says whose it is,
/// not that the person is there.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn in_browser(pool: &PgPool, key_id: Uuid) -> Result<InBrowser, sqlx::Error> {
    // An older sign-in doesn't say with which passkey: then all of them have to count.
    let row: Option<(String, bool, Option<bool>, Option<i64>)> = sqlx::query_as(
        "SELECT k.kind, k.passkey_id IS NOT NULL, c.counts, c.days FROM auth_keys k \
           LEFT JOIN LATERAL (SELECT bool_and(counts_from <= now()) AS counts, \
                floor(extract(epoch FROM now() - max(created_at)) / 86400)::bigint AS days \
                FROM webauthn_credentials \
               WHERE user_id = k.user_id AND (k.passkey_id IS NULL OR id = k.passkey_id)) c ON true \
          WHERE k.id = $1 AND k.revoked_at IS NULL",
    )
    .bind(key_id)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((kind, ..)) if kind == CF_ACCESS_SESSION_KIND => InBrowser::Yes,
        Some((kind, named, counts, days)) if kind == PASSKEY_SESSION_KIND => match counts {
            Some(true) => InBrowser::Yes,
            Some(false) => InBrowser::Young(days.unwrap_or_default()),
            None if !named => InBrowser::Yes,
            None => InBrowser::No,
        },
        _ => InBrowser::No,
    })
}

/// Whether what `key_id` adds stands for the person too: it does itself, and they
/// have shown so in the last minutes.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn vouches(pool: &PgPool, key_id: Uuid) -> Result<bool, sqlx::Error> {
    if !is_browser_sign_in(pool, key_id).await? {
        return Ok(false);
    }
    let recent: Option<bool> = sqlx::query_scalar(
        "SELECT signed_in_at > now() - $2::bigint * interval '1 second' FROM auth_keys WHERE id = $1",
    )
    .bind(key_id)
    .bind(WINDOW_SECS)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok(recent.unwrap_or(false))
}

/// [`in_browser`], where only yes or no matters.
pub async fn is_browser_sign_in(pool: &PgPool, key_id: Uuid) -> Result<bool, sqlx::Error> {
    Ok(in_browser(pool, key_id).await? == InBrowser::Yes)
}

/// The person behind session `key_id` just answered with their passkey. Leaves
/// every other kind of key alone.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn confirm(pool: &PgPool, key_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE auth_keys SET signed_in_at = now() WHERE id = $1 AND kind IN ($2, $3)")
        .bind(key_id)
        .bind(PASSKEY_SESSION_KIND)
        .bind(CF_ACCESS_SESSION_KIND)
        .execute(pool)
        .await
        .map(drop)
}

/// Key `key_id` was entered at the sign-in page. A browser session's own value
/// entered there proves nobody, so its age stays: else a stolen one could make
/// itself recent.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn entered(pool: &PgPool, key_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE auth_keys SET signed_in_at = now() WHERE id = $1 AND kind NOT IN ($2, $3)")
        .bind(key_id)
        .bind(PASSKEY_SESSION_KIND)
        .bind(CF_ACCESS_SESSION_KIND)
        .execute(pool)
        .await
        .map(drop)
}

/// The methods asked about on a marked route; reading passes.
pub(crate) const fn guards(method: &Method) -> bool {
    matches!(*method, Method::POST | Method::PATCH | Method::DELETE)
}

pub(crate) async fn require_recent_sign_in(request: Request, next: Next) -> Response {
    if !guards(request.method()) {
        return next.run(request).await;
    }
    let extensions = request.extensions();
    let (Some(key_id), Some(config)) = (
        extensions.get::<AuthContext>().map(|ctx| ctx.key_id),
        extensions.get::<AuthConfig>().cloned(),
    ) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !config.asks_for_passkeys() {
        return next.run(request).await;
    }
    match is_stale(&config.pool, key_id).await {
        Ok(false) => next.run(request).await,
        Ok(true) => {
            tracing::info!(%key_id, path = request.uri().path(), "asking for the passkey again");
            let body = serde_json::json!({ "error": REFUSED, "code": CODE });
            (StatusCode::FORBIDDEN, Json(body)).into_response()
        }
        Err(error) => {
            tracing::error!(%error, "cannot read the age of a sign-in");
            crate::error::AppError::Db(error).into_response()
        }
    }
}
