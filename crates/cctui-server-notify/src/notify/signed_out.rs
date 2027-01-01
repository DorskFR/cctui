//! One notice each time a provider signs an account out, settled once it is signed in again.

use sqlx::PgPool;
use uuid::Uuid;

use super::store::{self, Edge, NewNotification, NotificationRecord, Routing};
use super::{Channels, dispatcher, kind};
use cctui_server_kernel::config::Config;

pub const SUBJECT: &str = "signed_out";
const SETTLED: &str = "signed in again";

#[derive(sqlx::FromRow)]
struct Refused {
    user_id: Uuid,
    account_id: Uuid,
    name: String,
    family: String,
    /// Another sign-in stores another token, so this names one break.
    credential: String,
}

fn notice(provider_id: Uuid, r: &Refused) -> NewNotification {
    let product = match r.family.as_str() {
        "anthropic" => "Claude account",
        "openai" => "Codex account",
        _ => "Account",
    };
    NewNotification {
        severity: "high",
        subject_kind: Some(SUBJECT.to_owned()),
        subject_id: Some(format!("{}:{provider_id}", r.account_id)),
        collapse_key: Some(format!("{SUBJECT}:{provider_id}:{}", r.credential)),
        body: Some("Sessions using it stand still until you sign in again.".to_owned()),
        ..NewNotification::new(
            r.user_id,
            kind::SYSTEM_ALERT,
            format!("{product} {} was signed out", r.name),
        )
    }
}

#[must_use]
pub fn path(subject_id: &str) -> Option<String> {
    Some(format!("/accounts/{}", subject_id.split_once(':')?.0))
}

/// `None` when this break was told before, or the account holds no sign-in.
#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn notify_once(
    pool: &PgPool,
    routing: Routing,
    provider_id: Uuid,
) -> sqlx::Result<Option<NotificationRecord>> {
    // Two servers are refused within the same second.
    let mut one = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('signed_out'), hashtext($1::uuid::text))")
        .bind(provider_id)
        .execute(&mut *one)
        .await?;
    let refused: Option<Refused> = sqlx::query_as(
        "SELECT a.user_id, a.id AS account_id, a.name, p.family, \
                md5(p.encrypted_refresh_token) AS credential \
         FROM account_providers p JOIN accounts a ON a.id = p.account_id \
         WHERE p.id = $1 AND p.auth_scheme = 'oauth' AND p.encrypted_refresh_token IS NOT NULL",
    )
    .bind(provider_id)
    .fetch_optional(&mut *one)
    .await?;
    let Some(refused) = refused else { return Ok(None) };
    let n = notice(provider_id, &refused);
    let told: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM notifications WHERE user_id = $1 AND collapse_key = $2 \
                        AND NOT (state = 'resolved' AND resolved_reason = $3))",
    )
    .bind(n.user_id)
    .bind(n.collapse_key.as_deref())
    .bind(SETTLED)
    .fetch_one(&mut *one)
    .await?;
    if told {
        return Ok(None);
    }
    let sent = store::emit(pool, routing, n).await?;
    one.commit().await?;
    Ok(Some(sent))
}

#[tracing::instrument(target = "otel", skip_all, fields(provider_id = %provider_id))]
pub async fn settle(pool: &PgPool, provider_id: Uuid) -> sqlx::Result<()> {
    let open: Vec<Uuid> = sqlx::query_scalar(
        "SELECT n.id FROM notifications n \
         JOIN accounts a ON a.user_id = n.user_id \
         JOIN account_providers p ON p.account_id = a.id AND p.id = $1 \
         WHERE n.subject_kind = $2 AND n.subject_id = a.id::text || ':' || p.id::text \
           AND n.state IN ('pending', 'delivered', 'read')",
    )
    .bind(provider_id)
    .bind(SUBJECT)
    .fetch_all(pool)
    .await?;
    for id in open {
        store::transition(pool, id, Edge::Resolve { reason: SETTLED }).await?;
    }
    Ok(())
}

/// Never blocks the caller, a request on its way to being refused.
pub fn tell(pool: &PgPool, config: &Config, provider_id: Uuid) {
    let (pool, routing, channels) =
        (pool.clone(), Routing::from_config(config), Channels::from_config(config));
    tokio::spawn(async move {
        match notify_once(&pool, routing, provider_id).await {
            Ok(Some(sent)) => dispatcher::run(&pool, &channels, Some(sent.id)).await,
            Ok(None) => {}
            Err(e) => tracing::warn!(account = %provider_id, "signed-out notice failed: {e}"),
        }
    });
}

pub fn signed_in(pool: &PgPool, config: &Config, provider_id: Uuid) {
    let (pool, channels) = (pool.clone(), Channels::from_config(config));
    tokio::spawn(async move {
        match settle(&pool, provider_id).await {
            Ok(()) => dispatcher::run(&pool, &channels, None).await,
            Err(e) => tracing::warn!(account = %provider_id, "signed-out notice not settled: {e}"),
        }
    });
}

#[cfg(test)]
#[path = "signed_out_tests.rs"]
mod tests;
