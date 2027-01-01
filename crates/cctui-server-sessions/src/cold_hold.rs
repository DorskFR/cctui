//! Messages of agents and automations to a session whose cache has expired.
//!
//! They are kept until the owner decides on the notice, or talks to the session
//! and pays for its context anyway. Nothing here delivers on its own: a hold
//! nobody decides on in a day is dropped, and its sender is told.
//!
//! A hold is `held`, then `acting` while a decision is carried out, then in the
//! state that names how it ended. [`sweep`] takes back what stays `acting`.

use std::fmt::Write as _;

use cctui_proto::api::followup::{FollowupReason, FollowupRequest, FollowupState};
use cctui_proto::injected::{HELD_MESSAGES, split_injected};
use cctui_server_kernel::notify_types::{HELD_SUBJECT, NewNotification, kind};
use cctui_server_kernel::peer_session::{Delivery, deliver, load_node};
use cctui_server_kernel::sessions_types::{HeldMessage, Incoming, Source};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cold_gate::{Cold, check};
use crate::context::SessionsContext;
use crate::followup::nests_under_parent;
use crate::inbox::store::{NewEvent, insert_event, session_lane, session_lane_owner};

/// How what a sender is told begins.
const TOLD: &str = "Held message: ";
/// How the word that a message was lost begins, see [`crate::scheduled_messages`].
pub const UNDELIVERED: &str = "Undelivered message: ";
pub const DECISION_EVENT: &str = "cold_hold.decision";
const PREVIEW_CHARS: usize = 300;
const REASON_CHARS: usize = 100;
const BATCH: i64 = 100;

const DELIVER: &str = "deliver";
const FOLLOWUP: &str = "followup";
const DROP: &str = "drop";

macro_rules! hold_columns {
    () => {
        "id, user_id, target_session_id, sender_session_id, source, body, ask, round, idle_secs, \
         ttl_secs, est_tokens, est_usd, created_at"
    };
}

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
         ask the user to decide on it. You are told the decision.",
        minutes(cold.idle_secs),
        minutes(cold.ttl_secs),
        cost(cold),
    )
}

fn preview(text: &str, most: usize) -> String {
    let words = split_envelope(text).split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    let mut out: String = chars.by_ref().take(most).collect();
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

/// A follow-up would take a child away from its parent, so it has no such choice.
fn actions(child: bool) -> serde_json::Value {
    let choices = [(DELIVER, "Deliver anyway"), (FOLLOWUP, "Deliver as follow-up"), (DROP, "Drop")];
    choices
        .into_iter()
        .filter(|(id, _)| !child || *id != FOLLOWUP)
        .map(|(id, label)| serde_json::json!({ "id": id, "label": label, "requires_login": true }))
        .collect()
}

#[tracing::instrument(target = "otel", skip_all)]
async fn is_child(pool: &PgPool, session: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions s \
          WHERE s.id = $1 AND s.parent_id IS NOT NULL AND ",
        nests_under_parent!("s"),
        ")"
    ))
    .bind(session)
    .fetch_one(pool)
    .await
}

/// One of the two started the other and works with it.
#[tracing::instrument(target = "otel", skip_all)]
async fn parent_and_child(pool: &PgPool, a: &str, b: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions s \
          WHERE ((s.id = $1 AND s.parent_id = $2) OR (s.id = $2 AND s.parent_id = $1)) AND ",
        nests_under_parent!("s"),
        ")"
    ))
    .bind(a)
    .bind(b)
    .fetch_one(pool)
    .await
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    id: Uuid,
    user_id: Uuid,
    target_session_id: String,
    sender_session_id: String,
    source: String,
    body: String,
    ask: bool,
    /// Counts how often the user was asked anew.
    round: i32,
    idle_secs: i64,
    ttl_secs: i64,
    est_tokens: i64,
    est_usd: f64,
    created_at: DateTime<Utc>,
}

impl Row {
    const fn cold(&self) -> Cold {
        Cold {
            idle_secs: self.idle_secs,
            ttl_secs: self.ttl_secs,
            est_tokens: self.est_tokens,
            est_usd: self.est_usd,
        }
    }

    /// Mirrored by [`ACTING_SQL`]. A new round is a new follow-up.
    fn followup_key(&self) -> String {
        format!("held:{}:{}", self.id, self.round)
    }
}

/// Raises the notice of `row`. `why`: what became of the last decision.
#[tracing::instrument(target = "otel", skip_all)]
async fn ask<S: SessionsContext>(state: &S, row: &Row, why: Option<&str>) {
    if !row.ask {
        return;
    }
    let label = |id: &str| {
        let id = id.to_owned();
        async move { load_node(state.pool(), &id).await.ok().flatten().map(|n| n.label()) }
    };
    let target = label(&row.target_session_id).await;
    let target = target.unwrap_or_else(|| row.target_session_id.clone());
    let from = match row.sender_session_id.as_str() {
        "" => row.source.clone(),
        sender => label(sender).await.unwrap_or_else(|| sender.to_owned()),
    };
    let child = is_child(state.pool(), &row.target_session_id).await.unwrap_or(false);
    let mut n = NewNotification::new(
        row.user_id,
        kind::APPROVAL,
        format!("Message held, cache expired: {target}"),
    );
    n.severity = "high";
    n.session_id = Some(row.target_session_id.clone());
    n.subject_kind = Some(HELD_SUBJECT.to_owned());
    n.subject_id = Some(row.id.to_string());
    n.collapse_key = Some(format!("{HELD_SUBJECT}:{}:{}", row.id, row.round));
    let why = why.map_or_else(String::new, |why| format!("{}\n\n", preview(why, REASON_CHARS)));
    n.body = Some(format!(
        "{why}{from}: {}\n\nIdle for {} min; delivering writes {} again.",
        preview(&row.body, PREVIEW_CHARS),
        minutes(row.idle_secs),
        cost(&row.cold()),
    ));
    n.actions = actions(child);
    state.alert(n);
}

#[derive(sqlx::FromRow)]
struct Stored {
    #[sqlx(flatten)]
    row: Row,
    new: bool,
}

#[tracing::instrument(target = "otel", skip_all)]
async fn store(pool: &PgPool, user: Uuid, msg: &Incoming<'_>, cold: &Cold) -> sqlx::Result<Stored> {
    sqlx::query_as(concat!(
        "INSERT INTO cold_holds (user_id, target_session_id, sender_session_id, source, body, \
                 digest, ask, idle_secs, ttl_secs, est_tokens, est_usd) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (target_session_id, sender_session_id, digest) \
             WHERE state IN ('held', 'acting') \
         DO UPDATE SET idle_secs = EXCLUDED.idle_secs \
         RETURNING ",
        hold_columns!(),
        ", (xmax = 0) AS new"
    ))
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

/// Keeps `msg` when its target is cold. `None`: deliver it, which between a
/// parent and its own child is always so. The same message sent twice is one
/// hold.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn hold<S: SessionsContext>(
    state: &S,
    msg: &Incoming<'_>,
) -> sqlx::Result<Option<HeldMessage>> {
    let pool = state.pool();
    let Some(cold) = check(pool, msg.target).await? else { return Ok(None) };
    if let Some(sender) = msg.sender
        && parent_and_child(pool, sender, msg.target).await?
    {
        return Ok(None);
    }
    let Some(Some(user)) = session_lane_owner(pool, msg.target).await? else { return Ok(None) };
    let Stored { row, new } = store(pool, user, msg, &cold).await?;
    if new {
        ask(state, &row, None).await;
    }
    let id = row.id;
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
    let told = |body: &str| body.starts_with(TOLD) || body.starts_with(UNDELIVERED);
    if events.iter().all(|e| told(&e.body)) {
        return Some(false);
    }
    let own = |source: &str| {
        matches!(
            Source::parse(source),
            Some(Source::Schedule | Source::Timer | Source::Approval | Source::Human)
        )
    };
    let passes = events.iter().any(|e| own(&e.source) && !told(&e.body));
    (!passes).then_some(true)
}

/// [`hold`] for a sender that cannot do better than deliver when the check
/// itself fails: a message must not be lost to a guard against its price.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn hold_or_deliver<S: SessionsContext>(
    state: &S,
    msg: &Incoming<'_>,
) -> Option<HeldMessage> {
    hold(state, msg).await.unwrap_or_else(|e| {
        tracing::warn!(target = %msg.target, error = %e, "cold check failed, delivering");
        None
    })
}

/// Takes a hold out of `held`, so that only one decision acts on it.
async fn claim(pool: &PgPool, id: Uuid) -> sqlx::Result<Option<Row>> {
    sqlx::query_as(concat!(
        "UPDATE cold_holds SET state = 'acting', settled_at = now() \
          WHERE id = $1 AND state = 'held' RETURNING ",
        hold_columns!()
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// How a claimed hold ended. False when another pod was first.
async fn finish(pool: &PgPool, id: Uuid, to: &str) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE cold_holds SET state = $2, settled_at = now() WHERE id = $1 AND state = 'acting'",
    )
    .bind(id)
    .bind(to)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// [`finish`], and the sender hears `what`.
async fn close<S: SessionsContext>(state: &S, row: &Row, to: &str, what: &str) -> sqlx::Result<()> {
    if finish(state.pool(), row.id, to).await? {
        tell(state, row, what).await;
    }
    Ok(())
}

/// Held as before; a decision already made still stands.
#[tracing::instrument(target = "otel", skip_all)]
async fn put_back(pool: &PgPool, ids: &[Uuid]) {
    if let Err(e) = sqlx::query(
        "UPDATE cold_holds SET state = 'held', settled_at = NULL \
          WHERE id = ANY($1) AND state = 'acting'",
    )
    .bind(ids)
    .execute(pool)
    .await
    {
        tracing::error!(?ids, error = %e, "a held message could not be put back");
    }
}

/// Held again, for `target`, and the user is asked anew: `why` says what became
/// of the last decision.
async fn ask_again<S: SessionsContext>(
    state: &S,
    row: &Row,
    target: &str,
    why: &str,
) -> sqlx::Result<()> {
    let again: Option<Row> = sqlx::query_as(concat!(
        "UPDATE cold_holds SET state = 'held', settled_at = NULL, round = round + 1, \
                target_session_id = $3 \
          WHERE id = $1 AND state = 'acting' AND round = $2 RETURNING ",
        hold_columns!()
    ))
    .bind(row.id)
    .bind(row.round)
    .bind(target)
    .fetch_optional(state.pool())
    .await?;
    if let Some(row) = again {
        tracing::info!(hold = %row.id, round = row.round, %why, "held message: asking again");
        ask(state, &row, Some(why)).await;
    }
    Ok(())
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

/// In place, at the price the notice named. False when it did not go out.
async fn send_now<S: SessionsContext>(state: &S, target: &str, text: &str) -> sqlx::Result<bool> {
    let Some(node) = load_node(state.pool(), target).await? else { return Ok(false) };
    let sent = deliver(state.pool(), state.bus(), target, node.state(), text.to_owned()).await;
    Ok(sent == Delivery::Delivered)
}

enum Started {
    /// Its own row tells how it ends: see [`settle_acting`].
    Underway,
    /// Another follow-up of the session is in progress.
    Later,
    Refused(String),
}

async fn as_follow_up<S: SessionsContext>(state: &S, row: &Row) -> sqlx::Result<Started> {
    let Some(ctx) = crate::inbox::queued::acting_as(state.pool(), row.user_id).await? else {
        return Ok(Started::Refused("its owner is gone".to_owned()));
    };
    let req = FollowupRequest {
        instruction: row.body.clone(),
        reason: FollowupReason::Cold,
        archive_source: true,
        idempotency_key: row.followup_key(),
    };
    Ok(match crate::followup_op::start(state, &ctx, &row.target_session_id, &req).await {
        Ok((axum::http::StatusCode::CONFLICT, _)) => Started::Later,
        Ok((_, op)) if op.state == FollowupState::Failed => {
            Started::Refused(op.error.unwrap_or_default())
        }
        Ok(_) => Started::Underway,
        Err(e) => Started::Refused(e.into_parts().1.0.error),
    })
}

fn not_started(error: &str) -> String {
    format!("The follow-up did not start: {error}")
}

/// Acts on one decision. What could not be carried out stays held, and
/// [`sweep`] tries again; a follow-up that failed needs a new decision.
async fn decide<S: SessionsContext>(state: &S, id: Uuid, action: &str) -> sqlx::Result<()> {
    let pool = state.pool();
    let Some(row) = claim(pool, id).await? else { return Ok(()) };
    match action {
        DELIVER => {
            if send_now(state, &row.target_session_id, &row.body).await.unwrap_or(false) {
                return close(state, &row, "delivered", "The user had it delivered").await;
            }
            put_back(pool, &[id]).await;
        }
        FOLLOWUP => match as_follow_up(state, &row).await? {
            Started::Underway => {}
            Started::Later => put_back(pool, &[id]).await,
            Started::Refused(error) => {
                ask_again(state, &row, &row.target_session_id, &not_started(&error)).await?;
            }
        },
        _ => close(state, &row, "dropped", "It was not delivered: the user dropped it").await?,
    }
    Ok(())
}

/// Nobody decided, or the decision could not be carried out, for too long.
async fn lapse<S: SessionsContext>(state: &S, id: Uuid) -> sqlx::Result<()> {
    let Some(row) = claim(state.pool(), id).await? else { return Ok(()) };
    let what = "It was not delivered and is dropped: it waited too long for a decision or for a \
                way to deliver it";
    close(state, &row, "dropped", what).await
}

/// Holds with a choice made on the notice of their last round. One that was
/// closed without a choice decides nothing.
const ANSWERED_SQL: &str = "SELECT h.id, n.decision FROM cold_holds h \
     JOIN notifications n ON n.subject_kind = $1 AND n.subject_id = h.id::text \
      AND n.collapse_key = $1 || ':' || h.id || ':' || h.round \
     WHERE h.state = 'held' AND n.state = 'acted' \
       AND n.decision IN ('deliver', 'followup', 'drop') \
     ORDER BY h.created_at LIMIT $2";

const OVERDUE_SQL: &str = "SELECT h.id FROM cold_holds h \
     WHERE h.state = 'held' \
       AND h.created_at < now() - CASE WHEN h.ask THEN interval '1 day' ELSE interval '7 days' END \
     ORDER BY h.created_at LIMIT $1";

/// Holds whose follow-up came to an end, and those whose server died meanwhile.
const ACTING_SQL: &str = "SELECT h.id, o.state, o.error FROM cold_holds h \
     LEFT JOIN session_followup_ops o ON o.source_session_id = h.target_session_id \
      AND o.idempotency_key = 'held:' || h.id || ':' || h.round \
     WHERE h.state = 'acting' \
       AND (o.state IN ('registered', 'failed') \
            OR (o.id IS NULL AND h.settled_at < now() - interval '5 minutes')) \
     ORDER BY h.created_at LIMIT $1";

type Acting = (Uuid, Option<String>, Option<String>);

async fn settle_one<S: SessionsContext>(state: &S, acting: Acting) -> sqlx::Result<()> {
    let (id, followup, error) = acting;
    let row: Option<Row> =
        sqlx::query_as(concat!("SELECT ", hold_columns!(), " FROM cold_holds WHERE id = $1"))
            .bind(id)
            .fetch_optional(state.pool())
            .await?;
    let Some(row) = row else { return Ok(()) };
    match followup.as_deref().and_then(FollowupState::parse) {
        Some(FollowupState::Registered) => {
            let what = "The user had it delivered to a follow-up of that session";
            close(state, &row, "followup", what).await?;
        }
        Some(_) => {
            let why = not_started(&error.unwrap_or_default());
            ask_again(state, &row, &row.target_session_id, &why).await?;
        }
        None => put_back(state.pool(), &[id]).await,
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all)]
async fn settle_acting<S: SessionsContext>(state: &S) {
    let rows: sqlx::Result<Vec<Acting>> =
        sqlx::query_as(ACTING_SQL).bind(BATCH).fetch_all(state.pool()).await;
    match rows {
        Ok(rows) => {
            for acting in rows {
                let id = acting.0;
                if let Err(e) = settle_one(state, acting).await {
                    tracing::warn!(hold = %id, error = %e, "held message not settled");
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "held messages: those underway could not be read"),
    }
}

/// Carries out the decisions made on the notices.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn answered<S: SessionsContext>(state: &S) {
    let rows: sqlx::Result<Vec<(Uuid, String)>> =
        sqlx::query_as(ANSWERED_SQL).bind(HELD_SUBJECT).bind(BATCH).fetch_all(state.pool()).await;
    match rows {
        Ok(rows) => {
            for (id, action) in rows {
                if let Err(e) = decide(state, id, &action).await {
                    tracing::warn!(hold = %id, error = %e, "held message: decision not done");
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "held messages: decisions could not be read"),
    }
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    settle_acting(state).await;
    answered(state).await;
    let overdue: sqlx::Result<Vec<Uuid>> =
        sqlx::query_scalar(OVERDUE_SQL).bind(BATCH).fetch_all(state.pool()).await;
    match overdue {
        Ok(ids) => {
            for id in &ids {
                if let Err(e) = lapse(state, *id).await {
                    tracing::warn!(hold = %id, error = %e, "held message not dropped");
                }
            }
            state.held_settled(&ids).await;
        }
        Err(e) => tracing::warn!(error = %e, "held messages: the old ones could not be read"),
    }
}

/// Everything held for `session`, claimed.
#[tracing::instrument(target = "otel", skip_all)]
async fn take_all(pool: &PgPool, session: &str) -> sqlx::Result<Vec<Row>> {
    let mut rows: Vec<Row> = sqlx::query_as(concat!(
        "UPDATE cold_holds SET state = 'acting', settled_at = now() \
          WHERE target_session_id = $1 AND state = 'held' RETURNING ",
        hold_columns!()
    ))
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
pub struct Taken {
    /// The session the user wrote to, unless with a slash command.
    answered: Option<String>,
    rows: Vec<Row>,
}

impl Taken {
    /// Messages of others go along with the user's.
    #[must_use]
    pub const fn brings_others(&self) -> bool {
        !self.rows.is_empty()
    }
}

/// The user talks to the session, which writes its context again anyway: what
/// was held goes along. A slash command stays as it is.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn fold<S: SessionsContext>(state: &S, session: &str, text: String) -> (String, Taken) {
    if text.trim_start().starts_with('/') {
        return (text, Taken::default());
    }
    let answered = Some(session.to_owned());
    match take_all(state.pool(), session).await {
        Ok(rows) if rows.is_empty() => (text, Taken { answered, rows }),
        Ok(rows) => (insert(&text, &block(&rows)), Taken { answered, rows }),
        Err(e) => {
            tracing::warn!(%session, error = %e, "held messages could not go along");
            (text, Taken { answered, rows: Vec::new() })
        }
    }
}

/// A turn that was not sent leaves everything held.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn folded<S: SessionsContext>(state: &S, taken: Taken, sent: bool) {
    let Taken { answered, rows } = taken;
    if let Some(session) = answered.filter(|_| sent) {
        state.approval_answered(&session).await;
    }
    if rows.is_empty() {
        return;
    }
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    if !sent {
        put_back(state.pool(), &ids).await;
        return;
    }
    close_all(state, &rows, "It went along with the user's next message").await;
    state.held_settled(&ids).await;
}

#[tracing::instrument(target = "otel", skip_all)]
async fn close_all<S: SessionsContext>(state: &S, rows: &[Row], what: &str) {
    for row in rows {
        if let Err(e) = close(state, row, "folded", what).await {
            tracing::warn!(hold = %row.id, error = %e, "held message not closed");
        }
    }
}

/// `to` continues `from` and is warm: it gets what was held for it. When it
/// cannot be reached, the messages wait for it instead of for `from`.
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
    let sent = send_now(state, to, &block(&rows)).await.unwrap_or(false);
    state.held_settled(&ids).await;
    if sent {
        close_all(state, &rows, "It went to the follow-up of that session").await;
        return;
    }
    for row in &rows {
        let why = "The follow-up of that session could not be reached";
        if let Err(e) = ask_again(state, row, to, why).await {
            tracing::warn!(hold = %row.id, error = %e, "held message not passed on");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_of_a_lost_message_wakes_no_cold_session() {
        let event = |source: &str, body: &str| crate::inbox::claim::BatchEvent {
            seq: 1,
            user_id: Uuid::nil(),
            source: source.into(),
            body: body.into(),
            sealed_body: None,
            parent_session_id: None,
            attempts: 0,
            batch_id: Uuid::nil(),
            created_at: Utc::now(),
            not_before: Utc::now(),
            claim_token: Uuid::nil(),
        };
        let lost = event("approval", &format!("{UNDELIVERED}your message to session x"));
        let held = event("approval", &format!("{TOLD}your message to session x"));
        assert_eq!(inbox_asks(&[lost, held]), Some(false), "held, and nobody is asked");
        assert_eq!(inbox_asks(&[event("approval", "allowed")]), None, "an answer does wake it");
        let lost = event("approval", &format!("{UNDELIVERED}your message to session x"));
        assert_eq!(inbox_asks(&[lost, event("human", "go on")]), None);
    }

    fn row(body: &str) -> Row {
        Row {
            id: Uuid::nil(),
            user_id: Uuid::nil(),
            target_session_id: "t".into(),
            sender_session_id: "s".into(),
            source: "peer".into(),
            body: body.into(),
            ask: true,
            round: 0,
            idle_secs: 0,
            ttl_secs: 0,
            est_tokens: 0,
            est_usd: 0.0,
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
        assert_eq!(preview(text, PREVIEW_CHARS), "heads up");
        assert_eq!(preview("plain", PREVIEW_CHARS), "plain");
        assert!(preview(&"x".repeat(400), PREVIEW_CHARS).ends_with('…'));
    }
}
