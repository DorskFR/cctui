//! One notice per reset and stage, looked up in every state so a dismissed one never comes back.

use cctui_proto::api::accounts::AccountUsage;
use cctui_proto::api::limit_reset::LimitResetEntry;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::store::{self, NewNotification, NotificationRecord, Routing};
use super::{Channels, dispatcher};
use cctui_server_kernel::config::Config;

pub const KIND: &str = cctui_server_kernel::notify_types::kind::LIMIT_RESET;
pub const SUBJECT: &str = "limit_reset";

pub const DEFAULT_WARN_DAYS: i64 = 7;
const MAX_WARN_DAYS: i64 = 60;
const DAY_SECS: i64 = 86_400;
/// Retention keeps a notice row at least this long; past it a window notice could repeat a purged one.
const REMEMBERED_SECS: i64 = 7 * DAY_SECS;
/// Recurs rather than expires.
const AT_WALL: &str = "juniper_tide";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Soon,
    Imminent,
}

impl Stage {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Soon => "soon",
            Self::Imminent => "imminent",
        }
    }
}

#[must_use]
pub const fn stage(secs_left: i64, warn_days: i64) -> Option<Stage> {
    let window = warn_days * DAY_SECS;
    if secs_left <= 0 {
        None
    } else if secs_left <= DAY_SECS {
        Some(Stage::Imminent)
    } else if secs_left <= window && secs_left > window - REMEMBERED_SECS {
        Some(Stage::Soon)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Due<'a> {
    pub entry: &'a LimitResetEntry,
    pub stage: Stage,
    pub expires_at: DateTime<Utc>,
}

#[must_use]
pub fn due(entries: &[LimitResetEntry], now: DateTime<Utc>, warn_days: i64) -> Vec<Due<'_>> {
    entries
        .iter()
        .filter(|e| e.id != AT_WALL)
        .filter_map(|entry| {
            let expires_at = DateTime::parse_from_rfc3339(entry.expires_at.as_deref()?)
                .ok()?
                .with_timezone(&Utc);
            let stage = stage((expires_at - now).num_seconds(), warn_days)?;
            Some(Due { entry, stage, expires_at })
        })
        .collect()
}

#[must_use]
pub fn collapse_key(provider_id: Uuid, d: &Due<'_>) -> String {
    format!("{KIND}:{provider_id}:{}:{}:{}", d.entry.id, d.expires_at.timestamp(), d.stage.as_str())
}

#[must_use]
pub fn path(subject_id: &str) -> Option<String> {
    let (account, provider) = subject_id.split_once(':')?;
    Some(format!("/accounts/{account}?provider={provider}&page=resets"))
}

#[must_use]
pub fn clamp_warn_days(raw: Option<&serde_json::Value>) -> i64 {
    raw.and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite())
        .map_or(DEFAULT_WARN_DAYS, |d| (d.trunc() as i64).clamp(1, MAX_WARN_DAYS))
}

fn countdown(secs: i64) -> String {
    let hours = secs.max(0) / 3600;
    if hours < 24 {
        return format!("{hours}h{:02}", secs.max(0) / 60 % 60);
    }
    format!("{}d{}h", hours / 24, hours % 24)
}

fn window_name(key: &str) -> &str {
    if key == "five_hour" {
        "5h"
    } else if key.starts_with("seven_day") {
        "weekly"
    } else {
        key
    }
}

fn body(entry: &LimitResetEntry) -> String {
    let mut parts = vec![entry.title.clone().unwrap_or_else(|| "Limit reset".to_owned())];
    let mut windows: Vec<&str> = entry.restores.iter().map(|k| window_name(k)).collect();
    windows.dedup();
    if !windows.is_empty() {
        parts.push(format!("refills {}", windows.join(" + ")));
    }
    if entry.requires_limit == Some(true) {
        parts.push("use at a limit".to_owned());
    }
    if let Some(n) = entry.resets_left.filter(|n| *n > 1) {
        parts.push(format!("{n} claims left"));
    }
    parts.join(" · ")
}

pub struct Owner {
    pub user_id: Uuid,
    pub account_id: Uuid,
    pub name: String,
}

#[must_use]
pub fn notice(
    owner: &Owner,
    provider_id: Uuid,
    d: &Due<'_>,
    now: DateTime<Utc>,
) -> NewNotification {
    let left = countdown((d.expires_at - now).num_seconds());
    let mut n = NewNotification::new(
        owner.user_id,
        KIND,
        format!("{}: limit reset expires in {left}", owner.name),
    );
    n.severity = if d.stage == Stage::Imminent { "high" } else { "info" };
    n.subject_kind = Some(SUBJECT.to_owned());
    n.subject_id = Some(format!("{}:{provider_id}", owner.account_id));
    n.collapse_key = Some(collapse_key(provider_id, d));
    n.body = Some(body(d.entry));
    n
}

async fn owner(pool: &PgPool, provider_id: Uuid) -> sqlx::Result<Option<Owner>> {
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT a.user_id, a.id, a.name FROM account_providers p \
         JOIN accounts a ON a.id = p.account_id WHERE p.id = $1",
    )
    .bind(provider_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(user_id, account_id, name)| Owner { user_id, account_id, name }))
}

async fn warn_days(pool: &PgPool, user_id: Uuid) -> sqlx::Result<i64> {
    let raw: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT data -> 'limitResetWarnDays' FROM user_settings WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(clamp_warn_days(raw.flatten().as_ref()))
}

async fn ever_sent(pool: &PgPool, user_id: Uuid, key: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM notifications WHERE user_id = $1 AND collapse_key = $2)",
    )
    .bind(user_id)
    .bind(key)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "notify_due", provider_id = %provider_id),
)]
pub async fn notify_due(
    pool: &PgPool,
    routing: Routing,
    provider_id: Uuid,
    entries: &[LimitResetEntry],
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<NotificationRecord>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let Some(owner) = owner(pool, provider_id).await? else { return Ok(Vec::new()) };
    let days = warn_days(pool, owner.user_id).await?;
    let mut sent = Vec::new();
    for d in due(entries, now, days) {
        let n = notice(&owner, provider_id, &d, now);
        if ever_sent(pool, owner.user_id, n.collapse_key.as_deref().unwrap_or_default()).await? {
            continue;
        }
        sent.push(store::emit(pool, routing, n).await?);
    }
    Ok(sent)
}

pub async fn on_usage(pool: &PgPool, config: &Config, usage: &AccountUsage) {
    let routing = Routing::from_config(config);
    match notify_due(pool, routing, usage.account_id, &usage.limit_resets, Utc::now()).await {
        Ok(sent) if !sent.is_empty() => {
            dispatcher::run(pool, &Channels::from_config(config), None).await;
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(account = %usage.account_id, "limit reset notice failed: {e}"),
    }
}

#[cfg(test)]
#[path = "limit_reset_tests.rs"]
mod tests;
