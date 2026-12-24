//! Messages of agents and automations to a session whose cache has expired.
//!
//! They are kept until the owner decides on the notice, or talks to the session
//! and pays for its context anyway. Nothing here delivers on its own: a hold
//! nobody decides on is dropped, and its sender is told.

use std::fmt::Write as _;

use cctui_proto::api::followup::{FollowupReason, FollowupRequest};
use cctui_proto::injected::{HELD_MESSAGES, split_injected};
use cctui_server_kernel::notify_types::{HELD_SUBJECT, NewNotification, kind};
use cctui_server_kernel::peer_session::{Delivery, deliver, load_node};
use cctui_server_kernel::sessions_types::{HeldMessage, Incoming, Source};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cold_gate::{Cold, check};
use crate::context::SessionsContext;
use crate::inbox::store::{NewEvent, insert_event, session_lane, session_lane_owner};

/// How what a sender is told begins.
const TOLD: &str = "Held message: ";
pub const DECISION_EVENT: &str = "cold_hold.decision";
const PREVIEW_CHARS: usize = 300;
const BATCH: i64 = 100;

const DELIVER: &str = "deliver";
const FOLLOWUP: &str = "followup";

const fn minutes(secs: i64) -> i64 {
    secs / 60
}

fn cost(cold: &Cold) -> String {
    let tokens = format!("~{}k tokens", cold.est_tokens / 1000);
    if cold.est_usd >= 0.005 { format!("{tokens} (~${:.2})", cold.est_usd) } else { tokens }
}

/// What the sending agent reads instead of a delivery.
#[must_use]
pub fn notice(target: &str, id: Uuid, cold: &Cold) -> String {
    format!(
        "Not delivered: {target} has been idle for {} min, past the {} min its prompt cache \
         lasts. Waking it would write {} again for this one message. The message is held for \
         approval (held_id {id}). Don't send it again. If it is only information, it can wait: \
         it goes along when the user next talks to that session. If the session must act now, \
         ask the user to approve \"Deliver as follow-up\". You are told the decision.",
        minutes(cold.idle_secs),
        minutes(cold.ttl_secs),
        cost(cold),
    )
}

fn preview(text: &str) -> String {
    let words = split_envelope(text).split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    let mut out: String = chars.by_ref().take(PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// The words inside a message envelope, or the text itself.
fn split_envelope(text: &str) -> &str {
    let inner = text
        .trim()
        .strip_prefix('<')
        .and_then(|t| t.split_once(">\n"))
        .and_then(|(_, body)| body.rsplit_once("\n</"));
    inner.map_or(text, |(body, _)| body)
}

fn actions() -> serde_json::Value {
    serde_json::json!([
        { "id": DELIVER, "label": "Deliver anyway", "requires_login": true },
        { "id": FOLLOWUP, "label": "Deliver as follow-up", "requires_login": true },
        { "id": "drop", "label": "Drop", "requires_login": true },
    ])
}

async fn ask<S: SessionsContext>(state: &S, user: Uuid, id: Uuid, msg: &Incoming<'_>, cold: &Cold) {
    let label = |id: &str| {
        let id = id.to_owned();
        async move { load_node(state.pool(), &id).await.ok().flatten().map(|n| n.label()) }
    };
    let target = label(msg.target).await.unwrap_or_else(|| msg.target.to_owned());
    let from = match msg.sender {
        Some(sender) => label(sender).await.unwrap_or_else(|| sender.to_owned()),
        None => msg.source.to_owned(),
    };
    let mut n = NewNotification::new(
        user,
        kind::APPROVAL,
        format!("Message held, cache expired: {target}"),
    );
    n.severity = "high";
    n.session_id = Some(msg.target.to_owned());
    n.subject_kind = Some(HELD_SUBJECT.to_owned());
    n.subject_id = Some(id.to_string());
    n.collapse_key = Some(format!("{HELD_SUBJECT}:{id}"));
    n.body = Some(format!(
        "{from}: {}\n\nIdle for {} min; delivering writes {} again.",
        preview(msg.text),
        minutes(cold.idle_secs),
        cost(cold),
    ));
    n.actions = actions();
    state.alert(n);
}

async fn store(
    pool: &PgPool,
    user: Uuid,
    msg: &Incoming<'_>,
    cold: &Cold,
) -> sqlx::Result<(Uuid, bool)> {
    sqlx::query_as(
        "INSERT INTO cold_holds (user_id, target_session_id, sender_session_id, source, body, \
                 digest, ask, idle_secs, ttl_secs, est_tokens, est_usd) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (target_session_id, sender_session_id, digest) WHERE state = 'held' \
         DO UPDATE SET idle_secs = EXCLUDED.idle_secs \
         RETURNING id, (xmax = 0)",
    )
    .bind(user)
    .bind(msg.target)
    .bind(msg.sender.unwrap_or_default())
    .bind(msg.source)
    .bind(msg.text)
    .bind(crate::auth::sha256_hex(msg.text))
    .bind(msg.ask)
    .bind(cold.idle_secs)
    .bind(cold.ttl_secs)
    .bind(cold.est_tokens)
    .bind(cold.est_usd)
    .fetch_one(pool)
    .await
}

/// Keeps `msg` when its target is cold. `None`: deliver it. The same message
/// sent twice is one hold.
pub async fn hold<S: SessionsContext>(
    state: &S,
    msg: &Incoming<'_>,
) -> sqlx::Result<Option<HeldMessage>> {
    let pool = state.pool();
    let Some(cold) = check(pool, msg.target).await? else { return Ok(None) };
    let Some(Some(user)) = session_lane_owner(pool, msg.target).await? else { return Ok(None) };
    let (id, new) = store(pool, user, msg, &cold).await?;
    if new && msg.ask {
        ask(state, user, id, msg, &cold).await;
    }
    tracing::info!(
        target = %msg.target, hold = %id, new, source = msg.source,
        idle_secs = cold.idle_secs, tokens = cold.est_tokens,
        "message to a cold session held"
    );
    Ok(Some(HeldMessage { id, notice: notice(msg.target, id, &cold) }))
}

/// Whether an inbox batch may wake a cold session: what a person scheduled or
/// answered does, and what the session set itself. `Some(false)`: it is held
/// without asking anybody.
#[must_use]
pub fn inbox_asks(events: &[crate::inbox::claim::BatchEvent]) -> Option<bool> {
    if events.iter().all(|e| e.body.starts_with(TOLD)) {
        return Some(false);
    }
    let own = |source: &str| {
        matches!(
            Source::parse(source),
            Some(Source::Schedule | Source::Timer | Source::Approval | Source::Human)
        )
    };
    let passes = events.iter().any(|e| own(&e.source) && !e.body.starts_with(TOLD));
    (!passes).then_some(true)
}

/// [`hold`] for a sender that cannot do better than deliver when the check
/// itself fails: a message must not be lost to a guard against its price.
pub async fn hold_or_deliver<S: SessionsContext>(
    state: &S,
    msg: &Incoming<'_>,
) -> Option<HeldMessage> {
    hold(state, msg).await.unwrap_or_else(|e| {
        tracing::warn!(target = %msg.target, error = %e, "cold check failed, delivering");
        None
    })
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: Uuid,
    user_id: Uuid,
    target_session_id: String,
    sender_session_id: String,
    body: String,
    created_at: DateTime<Utc>,
}

/// Takes a hold out of `held`, so that only one decision acts on it.
async fn claim(pool: &PgPool, id: Uuid, state: &str) -> sqlx::Result<Option<Row>> {
    sqlx::query_as(
        "UPDATE cold_holds SET state = $2, settled_at = now() WHERE id = $1 AND state = 'held' \
         RETURNING id, user_id, target_session_id, sender_session_id, body, created_at",
    )
    .bind(id)
    .bind(state)
    .fetch_optional(pool)
    .await
}

async fn put_back(pool: &PgPool, ids: &[Uuid]) {
    if let Err(e) =
        sqlx::query("UPDATE cold_holds SET state = 'held', settled_at = NULL WHERE id = ANY($1)")
            .bind(ids)
            .execute(pool)
            .await
    {
        tracing::error!(?ids, error = %e, "a held message could not be put back");
    }
}

/// Tells the sender what became of its message, through its inbox.
async fn tell<S: SessionsContext>(state: &S, row: &Row, what: &str) {
    if row.sender_session_id.is_empty() {
        return;
    }
    let told = async {
        let lane = session_lane(state.pool(), row.user_id, &row.sender_session_id).await?;
        let id = row.id.to_string();
        let body = format!(
            "{TOLD}your message to session {} (held_id {id}) had to wait because its prompt \
             cache had expired. {what}.",
            row.target_session_id
        );
        let payload = serde_json::json!({ "kind": DECISION_EVENT, "held_id": id });
        let event = NewEvent {
            lane_id: lane,
            user_id: row.user_id,
            source: Source::Approval,
            source_id: Some(&id),
            body: &body,
            payload: Some(&payload),
            not_before: None,
            expires_at: None,
        };
        insert_event(state.pool(), &event).await?;
        Ok::<Uuid, sqlx::Error>(lane)
    };
    match told.await {
        Ok(lane) => crate::inbox::deliver::wake_lane(state, lane),
        Err(e) => tracing::warn!(hold = %row.id, error = %e, "the sender was not told"),
    }
}

/// In place, at the price the notice named. False when its machine is away.
async fn send_now<S: SessionsContext>(state: &S, target: &str, text: &str) -> sqlx::Result<bool> {
    let Some(node) = load_node(state.pool(), target).await? else { return Ok(true) };
    let sent = deliver(state.pool(), state.bus(), target, node.state(), text.to_owned()).await;
    Ok(sent != Delivery::Offline)
}

async fn as_follow_up<S: SessionsContext>(state: &S, row: &Row) -> bool {
    let ctx = match crate::inbox::queued::acting_as(state.pool(), row.user_id).await {
        Ok(Some(ctx)) => ctx,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(hold = %row.id, error = %e, "held message: no owner to act for");
            return false;
        }
    };
    let req = FollowupRequest {
        instruction: row.body.clone(),
        reason: FollowupReason::Cold,
        archive_source: true,
        idempotency_key: format!("held:{}", row.id),
    };
    match crate::followup_op::start(state, &ctx, &row.target_session_id, &req).await {
        Ok((code, _)) => code != axum::http::StatusCode::CONFLICT,
        Err(e) => {
            tracing::warn!(hold = %row.id, error = %e, "held message: follow-up not started");
            false
        }
    }
}

/// Acts on one decision. What could not be carried out stays held, and
/// [`sweep`] tries again.
async fn decide<S: SessionsContext>(state: &S, id: Uuid, action: &str) -> sqlx::Result<()> {
    let pool = state.pool();
    let to = match action {
        DELIVER => "delivered",
        FOLLOWUP => "followup",
        _ => "dropped",
    };
    let Some(row) = claim(pool, id, to).await? else { return Ok(()) };
    let (done, what) = match action {
        DELIVER => (
            send_now(state, &row.target_session_id, &row.body).await.unwrap_or(false),
            "The user had it delivered",
        ),
        FOLLOWUP => (
            as_follow_up(state, &row).await,
            "The user had it delivered to a follow-up of that session",
        ),
        _ => (true, "It was not delivered: the user dropped it, or nobody decided in time"),
    };
    if done {
        tell(state, &row, what).await;
    } else {
        put_back(pool, &[id]).await;
    }
    Ok(())
}

/// Holds whose notice was answered, dismissed or closed; the action is `None`
/// when nobody chose one.
const ANSWERED_SQL: &str = "SELECT h.id, n.decision FROM cold_holds h \
     JOIN notifications n ON n.subject_kind = $1 AND n.subject_id = h.id::text \
     WHERE h.state = 'held' AND n.state NOT IN ('pending', 'delivered', 'read') \
     ORDER BY h.created_at LIMIT $2";

/// Holds that wait for nothing any more: too old, or their session is over.
const STALE_SQL: &str = "SELECT h.id FROM cold_holds h \
     JOIN sessions s ON s.id = h.target_session_id \
     WHERE h.state = 'held' \
       AND (h.created_at < now() - CASE WHEN h.ask THEN interval '1 day' ELSE interval '7 days' END \
            OR s.status IN ('archived', 'ended', 'failed')) \
     ORDER BY h.created_at LIMIT $1";

/// Carries out the decisions made on the notices.
pub async fn answered<S: SessionsContext>(state: &S) {
    let rows: sqlx::Result<Vec<(Uuid, Option<String>)>> =
        sqlx::query_as(ANSWERED_SQL).bind(HELD_SUBJECT).bind(BATCH).fetch_all(state.pool()).await;
    match rows {
        Ok(rows) => {
            for (id, action) in rows {
                if let Err(e) = decide(state, id, action.as_deref().unwrap_or_default()).await {
                    tracing::warn!(hold = %id, error = %e, "held message: decision not done");
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "held messages: decisions could not be read"),
    }
}

pub async fn sweep<S: SessionsContext>(state: &S) {
    answered(state).await;
    let overdue: sqlx::Result<Vec<Uuid>> =
        sqlx::query_scalar(STALE_SQL).bind(BATCH).fetch_all(state.pool()).await;
    match overdue {
        Ok(ids) => {
            for id in &ids {
                if let Err(e) = decide(state, *id, "drop").await {
                    tracing::warn!(hold = %id, error = %e, "held message not dropped");
                }
            }
            state.held_settled(&ids).await;
        }
        Err(e) => tracing::warn!(error = %e, "held messages: the old ones could not be read"),
    }
}

/// Everything held for `session`, out of `held`.
async fn take_all(pool: &PgPool, session: &str) -> sqlx::Result<Vec<Row>> {
    let mut rows: Vec<Row> = sqlx::query_as(
        "UPDATE cold_holds SET state = 'folded', settled_at = now() \
          WHERE target_session_id = $1 AND state = 'held' \
         RETURNING id, user_id, target_session_id, sender_session_id, body, created_at",
    )
    .bind(session)
    .fetch_all(pool)
    .await?;
    rows.sort_by_key(|row| row.created_at);
    Ok(rows)
}

fn block(rows: &[Row]) -> String {
    let mut out = format!(
        "<{HELD_MESSAGES}>\nThese came in while you were idle. They are from other sessions or \
         automations, not from the user.\n"
    );
    for row in rows {
        let _ = writeln!(out, "\n{}", row.body.trim());
    }
    let _ = write!(out, "</{HELD_MESSAGES}>");
    out
}

/// `content` with `block` behind its own wrappers: a spoken or dictated prompt
/// must still open on its mark.
fn insert(content: &str, block: &str) -> String {
    let prose = split_injected(content).1;
    let at = content.len() - prose.len();
    let (lead, rest) = content.split_at(at);
    if lead.trim().is_empty() {
        format!("{block}\n\n{content}")
    } else {
        format!("{}\n\n{block}\n\n{rest}", lead.trim_end())
    }
}

/// What [`fold`] put into a turn, until [`folded`] hears how the turn went.
#[derive(Debug, Default)]
pub struct Taken(Vec<Row>);

/// The user talks to the session, which writes its context again anyway: what
/// was held goes along. A slash command stays as it is.
pub async fn fold<S: SessionsContext>(state: &S, session: &str, text: String) -> (String, Taken) {
    if text.trim_start().starts_with('/') {
        return (text, Taken::default());
    }
    match take_all(state.pool(), session).await {
        Ok(rows) if rows.is_empty() => (text, Taken::default()),
        Ok(rows) => (insert(&text, &block(&rows)), Taken(rows)),
        Err(e) => {
            tracing::warn!(%session, error = %e, "held messages could not go along");
            (text, Taken::default())
        }
    }
}

/// A turn that was not sent leaves everything held.
pub async fn folded<S: SessionsContext>(state: &S, taken: Taken, sent: bool) {
    let Taken(rows) = taken;
    if rows.is_empty() {
        return;
    }
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    if !sent {
        put_back(state.pool(), &ids).await;
        return;
    }
    for row in &rows {
        tell(state, row, "It went along with the user's next message").await;
    }
    state.held_settled(&ids).await;
}

/// `to` continues `from` and is warm: it gets what was held for it.
pub async fn pass_on<S: SessionsContext>(state: &S, from: &str, to: &str) {
    let rows = match take_all(state.pool(), from).await {
        Ok(rows) if rows.is_empty() => return,
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(%from, error = %e, "held messages did not go to the follow-up");
            return;
        }
    };
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    if !send_now(state, to, &block(&rows)).await.unwrap_or(false) {
        put_back(state.pool(), &ids).await;
        return;
    }
    for row in &rows {
        tell(state, row, "It went to the follow-up of that session").await;
    }
    state.held_settled(&ids).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(body: &str) -> Row {
        Row {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            target_session_id: "t".into(),
            sender_session_id: "s".into(),
            body: body.into(),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn held_messages_go_in_front_of_the_words_and_behind_the_mark() {
        let block =
            block(&[row("<cctui-peer-message from=\"s\">\nheads-up\n</cctui-peer-message>")]);
        let typed = insert("fix the bug", &block);
        assert!(typed.starts_with("<cctui-held-messages>"), "{typed}");
        let (blocks, prose) = split_injected(&typed);
        assert_eq!((blocks.len(), prose), (1, "fix the bug"));
        let dictated = insert(&cctui_proto::injected::dictated_prompt("fix the bug"), &block);
        assert!(cctui_proto::injected::is_dictated_prompt(&dictated), "{dictated}");
        let (blocks, prose) = split_injected(&dictated);
        assert_eq!((blocks.len(), prose), (2, "fix the bug"));
    }

    #[test]
    fn the_sender_learns_the_price_and_what_to_do_instead() {
        let cold = Cold { idle_secs: 3958, ttl_secs: 3600, est_tokens: 331_400, est_usd: 2.071 };
        let text = notice("s-1", Uuid::nil(), &cold);
        assert!(text.contains("idle for 65 min, past the 60 min"), "{text}");
        assert!(text.contains("~331k tokens (~$2.07)"), "{text}");
        assert!(text.contains("Don't send it again"), "{text}");
    }

    #[test]
    fn a_preview_shows_the_words_not_the_envelope() {
        let text =
            "<cctui-peer-message from=\"s\" from-name=\"a\">\nheads\nup\n</cctui-peer-message>";
        assert_eq!(preview(text), "heads up");
        assert_eq!(preview("plain"), "plain");
        assert!(preview(&"x".repeat(400)).ends_with('…'));
    }
}
