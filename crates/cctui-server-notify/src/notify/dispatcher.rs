use std::sync::LazyLock;
use std::time::Duration;

use cctui_proto::backoff::Backoff;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use sqlx::PgPool;
use uuid::Uuid;

use super::channel::{
    Button, Capabilities, Channels, Endpoint, Press, ProviderRef, Rendered, SendError,
};
use super::prompts::{PromptAnswer, PromptPush, headline};
use super::store::{Edge, UPDATE_THROTTLE_SECS, priority_for_severity, transition};
use super::tokens;
use cctui_server_kernel::config::Config;
use cctui_server_kernel::crypto::redact::{self, CompiledPatterns};

const CLAIM_LEASE_SECS: i64 = 300;
const SWEEP_LIMIT: usize = 50;
const CONCURRENCY: usize = 8;
pub const MAX_ATTEMPTS: i32 = 11;

const fn retry_schedule() -> Backoff {
    Backoff::new(Duration::from_secs(10), Duration::from_hours(1))
}

/// A prompt cannot be answered while its machine is away: its push waits until
/// the session is back, or is cancelled with its notice.
const CLAIM_SQL: &str = "\
    WITH claimed AS ( \
        UPDATE notification_deliveries d \
        SET next_attempt_at = now() + ($1 || ' seconds')::interval, \
            claim_token = gen_random_uuid() \
        WHERE d.id IN ( \
            SELECT id FROM notification_deliveries \
            WHERE op IS NOT NULL AND next_attempt_at <= now() \
              AND ($3::uuid IS NULL OR notification_id = $3) \
              AND NOT (id = ANY($4)) \
              AND NOT (op = 'send' AND EXISTS ( \
                  SELECT 1 FROM notifications a JOIN sessions s ON s.id = a.session_id \
                  WHERE a.id = notification_id AND a.kind = 'needs_input' \
                    AND s.status = 'ended' \
                    AND s.end_reason IN ('daemon_lost', 'machine_offline'))) \
            ORDER BY next_attempt_at \
            LIMIT $2 \
            FOR UPDATE SKIP LOCKED) \
        RETURNING d.id, d.notification_id, d.channel, d.endpoint_id, d.op, d.state, \
                  d.attempts, d.provider_ref, d.next_attempt_at, d.claim_token) \
    SELECT c.id, c.notification_id, c.channel, c.endpoint_id, c.op, c.state, c.attempts, \
           c.provider_ref, c.next_attempt_at AS lease, c.claim_token, n.title, n.body, \
           n.kind, n.severity, n.tags, n.actions, n.session_id, n.repeat_count, n.subject_kind, \
           n.subject_id, n.anchor_seq, \
           e.config AS endpoint_config, e.enabled AS endpoint_enabled, \
           COALESCE(NULLIF(s.session_name, ''), \
                    NULLIF(regexp_replace(rtrim(s.working_dir, '/'), '^.*/', ''), ''), \
                    left(s.id, 8)) AS session_label \
    FROM claimed c \
    JOIN notifications n ON n.id = c.notification_id \
    LEFT JOIN sessions s ON s.id = n.session_id \
    LEFT JOIN notification_endpoints e ON e.id = c.endpoint_id";

#[derive(Debug, sqlx::FromRow)]
struct Due {
    id: Uuid,
    notification_id: Uuid,
    channel: String,
    endpoint_id: Option<Uuid>,
    op: String,
    state: String,
    attempts: i32,
    provider_ref: Option<serde_json::Value>,
    lease: chrono::DateTime<chrono::Utc>,
    claim_token: Uuid,
    title: String,
    body: Option<String>,
    kind: String,
    severity: String,
    tags: Option<String>,
    actions: serde_json::Value,
    session_id: Option<String>,
    repeat_count: i32,
    subject_kind: Option<String>,
    subject_id: Option<String>,
    anchor_seq: Option<i64>,
    endpoint_config: Option<serde_json::Value>,
    endpoint_enabled: Option<bool>,
    session_label: Option<String>,
}

impl Due {
    /// A notice that asks for the user, on the server's own ntfy topic. Whoever else has a login
    /// for that topic reads along: no text of an agent there, and no button that acts.
    fn in_brief(&self) -> bool {
        use super::kind::{APPROVAL, NEEDS_INPUT, USER_ACTION};
        self.channel == super::ntfy_channel::ID
            && [APPROVAL, NEEDS_INPUT, USER_ACTION].contains(&self.kind.as_str())
            && self.endpoint_config.as_ref().is_some_and(|c| c["source"] == "env")
    }

    fn rendered(&self) -> Rendered {
        let brief = self.in_brief();
        Rendered {
            delivery_id: self.id,
            title: if brief { without_secrets(&self.title) } else { self.title.clone() },
            body: if brief {
                Some(where_to(self.session_label.as_deref()))
            } else {
                self.body.clone()
            },
            priority: priority_for_severity(&self.severity),
            tags: self.tags.clone(),
            link: None,
            buttons: Vec::new(),
            prompt: self.prompt(),
        }
    }

    fn prompt(&self) -> Option<PromptPush> {
        if self.kind != super::kind::NEEDS_INPUT {
            return None;
        }
        let kind = self.subject_kind.as_deref().unwrap_or_default();
        let answer = self
            .actions
            .as_array()
            .filter(|a| !a.is_empty())
            .and_then(|_| self.session_id.clone().zip(self.subject_id.clone()))
            .map(|(session_id, request_id)| PromptAnswer {
                notification_id: self.notification_id,
                session_id,
                request_id,
            });
        Some(PromptPush { title: headline(kind, false), answer })
    }

    fn target(&self) -> Target<'_> {
        Target {
            session_id: self.session_id.as_deref(),
            anchor_seq: self.anchor_seq,
            subject_kind: self.subject_kind.as_deref(),
            subject_id: self.subject_id.as_deref(),
        }
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint { config: self.endpoint_config.clone().unwrap_or_default() }
    }

    fn provider_ref(&self) -> Option<ProviderRef> {
        self.provider_ref.clone().map(ProviderRef)
    }
}

/// The second line of a brief notice: a phone cuts the title after a few words. Never empty,
/// ntfy would write "triggered".
fn where_to(session: Option<&str>) -> String {
    session.map_or_else(
        || "Tap to open cctui.".to_owned(),
        |name| format!("{}\nTap to open the session.", without_secrets(name)),
    )
}

/// A title may hold what an agent wrote.
fn without_secrets(title: &str) -> String {
    const MAX_CHARS: usize = 120;
    static PATTERNS: LazyLock<CompiledPatterns> =
        LazyLock::new(|| redact::compile(true, &[], &cctui_server_kernel::crypto::vault_key()));
    let mut text = serde_json::Value::String(redact::mask_user_spans(title).into_owned());
    redact::redact_json(&mut text, &PATTERNS);
    text.as_str().unwrap_or_default().chars().take(MAX_CHARS).collect()
}

#[derive(Debug)]
enum Outcome {
    Sent(ProviderRef),
    Updated,
    Retracted,
    Cancelled,
    Failed(SendError),
}

async fn claim(
    pool: &PgPool,
    scope: Option<Uuid>,
    limit: usize,
    seen: &[Uuid],
) -> sqlx::Result<Vec<Due>> {
    sqlx::query_as(CLAIM_SQL)
        .bind(CLAIM_LEASE_SECS.to_string())
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(scope)
        .bind(seen)
        .fetch_all(pool)
        .await
}

/// Takes the lease again only if no one changed the row since it was claimed.
const RENEW_SQL: &str = "\
    UPDATE notification_deliveries \
    SET next_attempt_at = now() + ($5 || ' seconds')::interval \
    WHERE id = $1 AND op = $2 AND state = $3 AND next_attempt_at = $4 AND claim_token = $6";

async fn still_ours(pool: &PgPool, row: &Due) -> sqlx::Result<bool> {
    let renewed = sqlx::query(RENEW_SQL)
        .bind(row.id)
        .bind(&row.op)
        .bind(&row.state)
        .bind(row.lease)
        .bind(CLAIM_LEASE_SECS.to_string())
        .bind(row.claim_token)
        .execute(pool)
        .await?;
    Ok(renewed.rows_affected() == 1)
}

pub async fn sweep(pool: &PgPool, config: &Config) {
    run(pool, &Channels::from_config(config), None).await;
}

#[tracing::instrument(target = "otel", skip_all, fields(notification_id = ?scope))]
pub async fn run(pool: &PgPool, channels: &Channels, scope: Option<Uuid>) {
    let mut in_flight = FuturesUnordered::new();
    let mut seen = Vec::new();
    let mut more = true;
    loop {
        let free = (CONCURRENCY - in_flight.len()).min(SWEEP_LIMIT - seen.len());
        if more && free > 0 {
            match claim(pool, scope, free, &seen).await {
                Ok(rows) => {
                    more = rows.len() == free;
                    for row in rows {
                        seen.push(row.id);
                        in_flight.push(process(pool, channels, row));
                    }
                }
                Err(e) => {
                    tracing::warn!("notification dispatch claim failed: {e}");
                    more = false;
                }
            }
        }
        if in_flight.next().await.is_none() {
            break;
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(delivery_id = %row.id))]
async fn process(pool: &PgPool, channels: &Channels, row: Due) {
    match still_ours(pool, &row).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(delivery_id = %row.id, "notification delivery changed since claim");
            return;
        }
        Err(e) => {
            tracing::warn!(delivery_id = %row.id, "notification delivery recheck failed: {e}");
            return;
        }
    }
    let outcome = attempt(pool, channels, &row).await;
    if let Err(e) = settle(pool, &row, outcome).await {
        tracing::warn!(delivery_id = %row.id, "notification delivery update failed: {e}");
    }
}

/// What a notice opens: its session at the message that raised it, else its subject's page.
#[derive(Debug, Clone, Copy, Default)]
pub struct Target<'a> {
    pub session_id: Option<&'a str>,
    pub anchor_seq: Option<i64>,
    pub subject_kind: Option<&'a str>,
    pub subject_id: Option<&'a str>,
}

impl Target<'_> {
    /// The app path, `None` when the notice has no target.
    #[must_use]
    pub fn path(self) -> Option<String> {
        if let Some(id) = self.session_id {
            return Some(self.anchor_seq.map_or_else(
                || format!("/sessions/{id}"),
                |seq| format!("/sessions/{id}?seq={seq}"),
            ));
        }
        match (self.subject_kind, self.subject_id) {
            (Some(super::producers::DISPATCH_SUBJECT), Some(id)) => {
                Some(format!("/dispatch-failures?record={id}"))
            }
            (Some(super::limit_reset::SUBJECT), Some(id)) => super::limit_reset::path(id),
            (Some(super::signed_out::SUBJECT), Some(id)) => super::signed_out::path(id),
            _ => None,
        }
    }
}

#[must_use]
pub fn deep_link(config: &Config, target: Target<'_>) -> Option<String> {
    let base = config.external_url.trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    Some(target.path().map_or_else(|| format!("{base}/"), |path| format!("{base}{path}")))
}

fn requires_login(action: &serde_json::Value) -> bool {
    action.get("requires_login").and_then(serde_json::Value::as_bool) == Some(true)
}

/// An `Open` button to the deep link, then one `Post` button per action that may be
/// answered without logging in, each bound to its own single-use token.
async fn render(pool: &PgPool, config: &Config, caps: Capabilities, row: &Due) -> Rendered {
    let mut n = row.rendered();
    let Some(link) = deep_link(config, row.target()) else { return n };
    n.link = Some(link.clone());
    let links_only = caps.buttons == 0 && caps.needs_token;
    let max = if links_only { usize::MAX } else { usize::from(caps.buttons) };
    if max == 0 {
        return n;
    }
    if !links_only {
        n.buttons.push(Button { label: "Open".into(), url: link, press: Press::Open });
    }
    if !caps.needs_token || row.in_brief() {
        return n;
    }
    let lifetime = chrono::Duration::hours(tokens::MAX_LIFETIME_HOURS.into());
    let expires_at = chrono::Utc::now() + lifetime;
    for action in row.actions.as_array().into_iter().flatten() {
        if n.buttons.len() >= max {
            break;
        }
        let Some(id) = action.get("id").and_then(serde_json::Value::as_str) else { continue };
        if requires_login(action) {
            continue;
        }
        let label = action.get("label").and_then(serde_json::Value::as_str).unwrap_or(id);
        match tokens::mint(pool, row.notification_id, Some(row.id), id, &row.channel, expires_at)
            .await
        {
            Ok(Some(token)) if links_only => n.buttons.push(Button {
                label: label.to_owned(),
                url: tokens::confirm_url(config, &token),
                press: Press::Open,
            }),
            Ok(Some(token)) => n.buttons.push(Button {
                label: label.to_owned(),
                url: tokens::action_url(config, &token),
                press: Press::Post,
            }),
            Ok(None) => {}
            Err(e) => tracing::warn!(delivery_id = %row.id, "action token mint failed: {e}"),
        }
    }
    n
}

async fn attempt(pool: &PgPool, channels: &Channels, row: &Due) -> Outcome {
    if row.op == "retract" && row.state != "sent" {
        return Outcome::Cancelled;
    }
    if row.endpoint_id.is_some() && row.endpoint_enabled != Some(true) {
        return match row.op.as_str() {
            "retract" => Outcome::Retracted,
            "send" => Outcome::Cancelled,
            _ => Outcome::Updated,
        };
    }
    let Some(channel) = channels.get(&row.channel) else {
        let reason = format!("channel {} is not configured", row.channel);
        return Outcome::Failed(SendError::Permanent(reason));
    };
    let caps = channel.capabilities();
    let n = match channels.config() {
        Some(config) if row.op != "retract" => render(pool, config, caps, row).await,
        _ => row.rendered(),
    };
    let (to, sent) = (row.endpoint(), row.provider_ref());
    let call = async {
        match (row.op.as_str(), sent) {
            ("send", _) => channel.send(&n, &to).await.map(Outcome::Sent),
            ("update", Some(r)) if caps.update => {
                channel.update(&n, &to, &r).await.map(|()| Outcome::Updated)
            }
            ("update", _) => Ok(Outcome::Updated),
            ("retract", Some(r)) if caps.retract => {
                channel.retract(&to, &r).await.map(|()| Outcome::Retracted)
            }
            ("retract", _) => Ok(Outcome::Retracted),
            (op, _) => Err(SendError::Permanent(format!("unknown op {op}"))),
        }
    };
    match tokio::time::timeout(channel.call_timeout(), call).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => Outcome::Failed(e),
        Err(_) => Outcome::Failed(SendError::Retry("timed out".into())),
    }
}

async fn settle(pool: &PgPool, row: &Due, outcome: Outcome) -> sqlx::Result<()> {
    let ours = match outcome {
        Outcome::Sent(r) => sent(pool, row, r).await?,
        Outcome::Updated => updated(pool, row).await?,
        Outcome::Retracted => finish(pool, row, "retracted").await?,
        Outcome::Cancelled => finish(pool, row, "cancelled").await?,
        Outcome::Failed(SendError::Retry(e)) => retry(pool, row, &e).await?,
        Outcome::Failed(SendError::Permanent(e)) => dead(pool, row, &e).await?,
        Outcome::Failed(SendError::Gone) => gone(pool, row).await?,
    };
    if !ours {
        tracing::debug!(delivery_id = %row.id, "notification delivery reclaimed before it settled");
    }
    Ok(())
}

/// A notice closed while the send was in flight gets its retraction queued; one that
/// collapsed meanwhile gets a throttled update carrying the newer text.
const SENT_SQL: &str = "\
    UPDATE notification_deliveries d SET \
        op = CASE WHEN d.state = 'cancelled' THEN 'retract' \
                  WHEN d.op = 'send' AND n.repeat_count > $3 THEN 'update' \
                  WHEN d.op = 'send' THEN NULL ELSE d.op END, \
        next_attempt_at = CASE \
            WHEN d.state <> 'cancelled' AND d.op = 'send' AND n.repeat_count > $3 \
            THEN now() + make_interval(secs => $4) ELSE now() END, \
        state = 'sent', provider_ref = $2, sent_at = now(), attempts = 0, last_error = NULL \
    FROM notifications n \
    WHERE d.id = $1 AND d.claim_token = $5 AND n.id = d.notification_id";

/// `sent_at` tracks the last push, which the collapse throttle counts from.
const UPDATED_SQL: &str = "\
    UPDATE notification_deliveries d SET \
        op = CASE WHEN n.repeat_count > $2 THEN 'update' END, \
        next_attempt_at = now() + make_interval(secs => $3), \
        sent_at = now(), attempts = 0, last_error = NULL \
    FROM notifications n \
    WHERE d.id = $1 AND d.op = 'update' AND d.claim_token = $4 AND n.id = d.notification_id";

async fn sent(pool: &PgPool, row: &Due, r: ProviderRef) -> sqlx::Result<bool> {
    let settled = sqlx::query(SENT_SQL)
        .bind(row.id)
        .bind(r.0)
        .bind(row.repeat_count)
        .bind(UPDATE_THROTTLE_SECS)
        .bind(row.claim_token)
        .execute(pool)
        .await?;
    if settled.rows_affected() == 0 {
        return Ok(false);
    }
    if let Some(endpoint) = row.endpoint_id {
        sqlx::query("UPDATE notification_endpoints SET last_ok_at = now() WHERE id = $1")
            .bind(endpoint)
            .execute(pool)
            .await?;
    }
    transition(pool, row.notification_id, Edge::Deliver).await?;
    Ok(true)
}

async fn updated(pool: &PgPool, row: &Due) -> sqlx::Result<bool> {
    let settled = sqlx::query(UPDATED_SQL)
        .bind(row.id)
        .bind(row.repeat_count)
        .bind(UPDATE_THROTTLE_SECS)
        .bind(row.claim_token)
        .execute(pool)
        .await?;
    Ok(settled.rows_affected() > 0)
}

async fn finish(pool: &PgPool, row: &Due, state: &str) -> sqlx::Result<bool> {
    let settled = sqlx::query(
        "UPDATE notification_deliveries SET op = NULL, state = $3, \
           attempts = 0, last_error = NULL \
         WHERE id = $1 AND op = $2 AND claim_token = $4",
    )
    .bind(row.id)
    .bind(&row.op)
    .bind(state)
    .bind(row.claim_token)
    .execute(pool)
    .await?;
    Ok(settled.rows_affected() > 0)
}

async fn retry(pool: &PgPool, row: &Due, err: &str) -> sqlx::Result<bool> {
    let next = row.attempts + 1;
    if next >= MAX_ATTEMPTS {
        return dead(pool, row, err).await;
    }
    let delay = retry_schedule().delay_secs_for(u32::try_from(row.attempts).unwrap_or(u32::MAX));
    let settled = sqlx::query(
        "UPDATE notification_deliveries SET attempts = $3, last_error = $4, \
           next_attempt_at = now() + ($5 || ' seconds')::interval \
         WHERE id = $1 AND op = $2 AND claim_token = $6",
    )
    .bind(row.id)
    .bind(&row.op)
    .bind(next)
    .bind(err)
    .bind(delay.to_string())
    .bind(row.claim_token)
    .execute(pool)
    .await?;
    if settled.rows_affected() == 0 {
        return Ok(false);
    }
    tracing::warn!(
        delivery_id = %row.id,
        attempt = next,
        retry_in_secs = delay,
        "notification delivery failed, will retry: {err}"
    );
    Ok(true)
}

/// A failed update leaves a sent message in place, so it stays retractable.
async fn dead(pool: &PgPool, row: &Due, err: &str) -> sqlx::Result<bool> {
    let settled = sqlx::query(
        "UPDATE notification_deliveries SET \
           state = CASE WHEN op = 'update' THEN state ELSE 'dead' END, \
           op = NULL, attempts = attempts + 1, last_error = $3 \
         WHERE id = $1 AND op = $2 AND claim_token = $4",
    )
    .bind(row.id)
    .bind(&row.op)
    .bind(err)
    .bind(row.claim_token)
    .execute(pool)
    .await?;
    if settled.rows_affected() == 0 {
        return Ok(false);
    }
    tracing::error!(
        delivery_id = %row.id,
        channel = %row.channel,
        "notification delivery dead-lettered: {err}"
    );
    Ok(true)
}

async fn gone(pool: &PgPool, row: &Due) -> sqlx::Result<bool> {
    let ours = if row.op == "retract" {
        finish(pool, row, "retracted").await?
    } else {
        dead(pool, row, "endpoint gone").await?
    };
    if ours {
        sqlx::query("UPDATE notification_endpoints SET enabled = FALSE WHERE id = $1")
            .bind(row.endpoint_id)
            .execute(pool)
            .await?;
    }
    Ok(ours)
}

#[cfg(test)]
#[path = "dispatcher_tests.rs"]
mod tests;
