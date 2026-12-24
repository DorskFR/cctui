//! `/cctuiverse/v1/*`: the routes a peer server calls, authenticated by the
//! link's signature alone. Unknown, closed, expired and badly signed links all
//! answer the same 404.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::handshake::{self, JoinResponse, not_found};
use super::{CloseReason, Link, LinkKind, LinkRole, LinkState, MAX_TEXT_BYTES, client, sig};
use crate::context::ExtrasContext;
use crate::routes::peer::Delivery;
use cctui_server_kernel::client_addr::PeerAddr;
use cctui_server_kernel::error::AppError;

const DEFAULT_HISTORY_EVENTS: i64 = 200;
const MAX_HISTORY_EVENTS: i64 = 1_000;
const HISTORY_BUDGET_BYTES: usize = 64 * 1024;
const ROOM_SNAPSHOT: i64 = 50;

type RoomRow = (i64, String, String, chrono::DateTime<chrono::Utc>);

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "fresh_nonce", link_id = %link_id))]
pub async fn fresh_nonce(
    pool: &sqlx::PgPool,
    link_id: Uuid,
    nonce: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "INSERT INTO cctuiverse_nonces (link_id, nonce) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(link_id)
    .bind(nonce)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What a request to one link spends, once its signature verified.
#[derive(Debug, Clone, Copy)]
enum Budget {
    Inbound,
    Read,
    /// Closing is idempotent and must get through a busy minute.
    Free,
}

struct Request<'a> {
    peer: Option<std::net::SocketAddr>,
    raw_id: &'a str,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    body: &'a [u8],
}

/// IP gate, then the signature, then the link's own budget: an unsigned
/// caller can neither spend a link's budget nor mint per-link limiter keys.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "verified"))]
async fn verified(
    state: &impl ExtrasContext,
    req: &Request<'_>,
    allow_expired: bool,
    budget: Budget,
) -> Result<Link, AppError> {
    if !super::enabled(state) {
        return Err(not_found());
    }
    let caller = cctui_server_kernel::client_addr::caller_key(
        req.headers,
        req.peer,
        state.config().trusted_proxy_hops,
    );
    super::limits::ip(&caller)?;
    let (raw_id, uri, headers, body) = (req.raw_id, req.uri, req.headers, req.body);
    let id = Uuid::parse_str(raw_id).map_err(|_| not_found())?;
    let link = super::load(state.pool(), id).await?.ok_or_else(not_found)?;
    if link.state != LinkState::Active || (!allow_expired && link.expired(chrono::Utc::now())) {
        return Err(not_found());
    }
    let (Some(peer_key), Some(peer_id)) = (link.peer_public_key.as_deref(), link.peer_link_id)
    else {
        return Err(not_found());
    };
    let signed = sig::from_headers(headers).ok_or_else(not_found)?;
    let path = handshake::signed_path(&state.config().external_url, uri.path());
    let nonce = sig::verify(
        &signed,
        "POST",
        &path,
        body,
        chrono::Utc::now().timestamp(),
        peer_id,
        peer_key,
    )
    .map_err(|_| not_found())?;
    if !fresh_nonce(state.pool(), id, &nonce).await? {
        return Err(not_found());
    }
    let (key, max) = match (budget, link.kind) {
        (Budget::Free, _) => return Ok(link),
        (Budget::Inbound, LinkKind::Session) => ("in", super::limits::INBOUND_PER_LINK_PER_MIN),
        (Budget::Inbound, LinkKind::Room) => ("in", super::limits::INBOUND_PER_ROOM_LINK_PER_MIN),
        (Budget::Read, _) => ("read", super::limits::READS_PER_LINK_PER_MIN),
    };
    super::limits::link(&format!("{key}:{id}"), max)?;
    Ok(link)
}

/// `POST /cctuiverse/v1/join`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "join"))]
pub async fn join<S: ExtrasContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<JoinResponse>, AppError> {
    let caller = cctui_server_kernel::client_addr::caller_key(
        &headers,
        peer,
        state.config().trusted_proxy_hops,
    );
    handshake::accept(&state, &caller, uri.path(), &headers, &body).await.map(Json)
}

#[derive(Debug, Deserialize)]
struct MessageIn {
    message_id: Uuid,
    kind: String,
    text: String,
    #[serde(default)]
    room_name: Option<String>,
    #[serde(default)]
    sender_label: Option<String>,
}

fn bad_request(msg: impl Into<String>) -> AppError {
    AppError::new(StatusCode::BAD_REQUEST, msg)
}

fn accepted() -> (StatusCode, Json<Value>) {
    (StatusCode::ACCEPTED, Json(json!({ "status": "accepted" })))
}

#[must_use]
pub fn inbound_turn(link: &Link, kind: &str, body: &Value) -> Option<String> {
    let text = body["text"].as_str()?;
    match (link.kind, kind) {
        (LinkKind::Session, "direct") => {
            Some(cctui_server_kernel::envelope_guard::remote_envelope(
                link.id,
                link.peer_name(),
                &link.envelope_nonce,
                text,
            ))
        }
        (LinkKind::Room, "room_post") => Some(crate::rooms::remote_envelope(
            body["room_name"].as_str()?,
            body["sender_label"].as_str()?,
            link.peer_name(),
            &link.envelope_nonce,
            text,
        )),
        _ => None,
    }
}

/// Maps a local delivery to the status the sender acts on: 409 is permanent,
/// 503 is retried.
fn delivery_status(d: Delivery) -> Result<(), AppError> {
    match d {
        Delivery::Delivered | Delivery::HeldCold => Ok(()),
        Delivery::Archived | Delivery::Ended => {
            Err(AppError::new(StatusCode::CONFLICT, "peer session unavailable"))
        }
        Delivery::Offline => {
            Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "peer session offline"))
        }
    }
}

/// Settle a claimed inbound row: `queued` lets the sender's retry redeliver.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "settle", row = row))]
async fn settle(pool: &sqlx::PgPool, row: i64, status: &str) {
    let _ = sqlx::query(
        "UPDATE cctuiverse_messages SET status = $2, next_attempt_at = NULL, \
             delivered_at = CASE WHEN $2 = 'delivered' THEN now() END \
         WHERE id = $1 AND status = 'delivering'",
    )
    .bind(row)
    .bind(status)
    .execute(pool)
    .await;
}

enum Claim {
    Mine(i64),
    Settled(String),
}

/// Record an inbound message and claim its delivery. A duplicate whose earlier
/// delivery failed transiently (`queued`) or whose claim went stale is claimed
/// again; any other duplicate reports how it ended.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "claim", link_id = %link_id))]
async fn claim(
    pool: &sqlx::PgPool,
    link_id: Uuid,
    msg: &MessageIn,
    body: &Value,
    hold: bool,
) -> Result<Claim, sqlx::Error> {
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO cctuiverse_messages \
             (link_id, message_id, direction, kind, body, status, next_attempt_at) \
         VALUES ($1, $2, 'in', $3, $4, $5, now()) \
         ON CONFLICT (link_id, direction, message_id) DO NOTHING RETURNING id",
    )
    .bind(link_id)
    .bind(msg.message_id)
    .bind(&msg.kind)
    .bind(body)
    .bind(if hold { "held" } else { "delivering" })
    .fetch_optional(pool)
    .await?;
    if let Some(id) = inserted {
        return Ok(if hold { Claim::Settled("held".into()) } else { Claim::Mine(id) });
    }
    let retaken: Option<i64> = sqlx::query_scalar(
        "UPDATE cctuiverse_messages SET status = 'delivering', next_attempt_at = now() \
         WHERE link_id = $1 AND direction = 'in' AND message_id = $2 \
           AND (status = 'queued' \
                OR (status = 'delivering' AND next_attempt_at < now() - interval '2 minutes')) \
         RETURNING id",
    )
    .bind(link_id)
    .bind(msg.message_id)
    .fetch_optional(pool)
    .await?;
    if let Some(id) = retaken {
        return Ok(Claim::Mine(id));
    }
    let status: String = sqlx::query_scalar(
        "SELECT status FROM cctuiverse_messages \
         WHERE link_id = $1 AND direction = 'in' AND message_id = $2",
    )
    .bind(link_id)
    .bind(msg.message_id)
    .fetch_one(pool)
    .await?;
    Ok(Claim::Settled(status))
}

enum Inbound {
    Session,
    JoinerRoom,
    Host(Uuid),
}

/// `POST /cctuiverse/v1/links/{id}/messages`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "messages", link_id = %id))]
pub async fn messages<S: ExtrasContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let req = Request { peer, raw_id: &id, uri: &uri, headers: &headers, body: &body };
    let link = verified(&state, &req, false, Budget::Inbound).await?;
    let msg: MessageIn =
        serde_json::from_slice(&body).map_err(|_| bad_request("malformed message"))?;
    if msg.text.trim().is_empty() || msg.text.len() > MAX_TEXT_BYTES {
        return Err(bad_request(format!("text must be 1..={MAX_TEXT_BYTES} bytes")));
    }
    cctui_server_kernel::envelope_guard::check_remote(&msg.text).map_err(bad_request)?;
    let route = match (link.kind, link.role, msg.kind.as_str(), link.room_id, &link.session_id) {
        (LinkKind::Session, _, "direct", _, Some(_)) => Inbound::Session,
        (LinkKind::Room, LinkRole::Joiner, "room_post", _, Some(_)) => Inbound::JoinerRoom,
        (LinkKind::Room, LinkRole::Inviter, "room_post", Some(room), _) => Inbound::Host(room),
        _ => return Err(not_found()),
    };
    let stored = match route {
        Inbound::JoinerRoom => {
            let room = msg.room_name.as_deref().and_then(super::sanitize_label);
            let sender = msg.sender_label.as_deref().and_then(super::sanitize_label);
            let (Some(room), Some(sender)) = (room, sender) else {
                return Err(bad_request("room_name and sender_label are required"));
            };
            json!({ "room_name": room, "sender_label": sender, "text": msg.text })
        }
        Inbound::Session | Inbound::Host(_) => json!({ "text": msg.text }),
    };
    let hold =
        !matches!(route, Inbound::Host(_)) && link.settings.inbound == super::InboundMode::Hold;
    let row = match claim(state.pool(), link.id, &msg, &stored, hold).await? {
        Claim::Mine(row) => row,
        Claim::Settled(status) => {
            if hold && status == "held" {
                super::publish_changed(&state, &link);
            }
            return match status.as_str() {
                "delivering" => {
                    Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "delivery in progress"))
                }
                "failed" => Err(AppError::new(StatusCode::CONFLICT, "peer session unavailable")),
                _ => Ok(accepted()),
            };
        }
    };
    let delivery = match route {
        Inbound::Host(room) => {
            let sender = format!("{} (remote)", link.peer_name());
            if let Err(e) =
                crate::rooms::fanout_remote_post(&state, room, link.id, &sender, &msg.text).await
            {
                settle(state.pool(), row, "queued").await;
                return Err(e);
            }
            Delivery::Delivered
        }
        Inbound::Session | Inbound::JoinerRoom => {
            let (Some(sid), Some(turn)) =
                (link.session_id.as_deref(), inbound_turn(&link, &msg.kind, &stored))
            else {
                settle(state.pool(), row, "failed").await;
                return Err(not_found());
            };
            if link.preamble_pending {
                super::flush_preamble(&state, link.id).await;
            }
            super::deliver_local(&state, sid, turn, true).await
        }
    };
    let status = match delivery {
        Delivery::Delivered | Delivery::HeldCold => "delivered",
        Delivery::Offline => "queued",
        Delivery::Archived | Delivery::Ended => "failed",
    };
    settle(state.pool(), row, status).await;
    delivery_status(delivery)?;
    Ok(accepted())
}

/// `POST /cctuiverse/v1/links/{id}/close`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "close", link_id = %id))]
pub async fn close<S: ExtrasContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let req = Request { peer, raw_id: &id, uri: &uri, headers: &headers, body: &body };
    let link = verified(&state, &req, true, Budget::Free).await?;
    super::close(&state, &link, CloseReason::Peer).await?;
    Ok(Json(json!({ "closed": true })))
}

#[derive(Debug, Default, Deserialize)]
struct HistoryIn {
    #[serde(default)]
    before: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// `POST /cctuiverse/v1/links/{id}/history`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "history", link_id = %id))]
pub async fn history<S: ExtrasContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let req = Request { peer, raw_id: &id, uri: &uri, headers: &headers, body: &body };
    let link = verified(&state, &req, false, Budget::Read).await?;
    let (LinkKind::Session, Some(sid)) = (link.kind, link.session_id.as_deref()) else {
        return Err(not_found());
    };
    if !link.settings.share_transcript {
        return Err(AppError::new(StatusCode::FORBIDDEN, "transcript not shared"));
    }
    let req: HistoryIn = serde_json::from_slice(&body).unwrap_or_default();
    let adapter: Option<String> =
        sqlx::query_scalar("SELECT adapter_id FROM sessions WHERE id = $1")
            .bind(sid)
            .fetch_optional(state.pool())
            .await?
            .flatten();
    let query = cctui_server_kernel::sessions_types::ConversationQuery {
        limit: Some(req.limit.unwrap_or(DEFAULT_HISTORY_EVENTS).clamp(1, MAX_HISTORY_EVENTS)),
        before: req.before,
        after: None,
        order: cctui_server_kernel::sessions_types::ConversationOrder::Desc,
    };
    let adapter = adapter.unwrap_or_else(|| "claude-code".to_owned());
    let mut rows = state.renderable_rows(state.pool(), sid, &adapter, &query).await?;
    rows.reverse();
    let events: Vec<(i64, Value)> = rows.into_iter().map(|(id, v, _, _)| (id, v)).collect();
    let st = super::session_state(state.pool(), sid).await.unwrap_or("archived");
    let header = cctui_server_kernel::sessions_types::Header {
        session_id: link.label.clone(),
        name: Some(link.label.clone()),
        adapter: None,
        machine: None,
        state: st,
    };
    let rendered = state.render(&header, &events, &[], HISTORY_BUDGET_BYTES);
    if super::limits::link(&format!("history-audit:{}", link.id), 1).is_ok() {
        super::audit(
            state.pool(),
            sid,
            &format!(
                "{} read this session's history — {} events",
                link.peer_name(),
                rendered.events
            ),
        )
        .await;
    }
    Ok(Json(json!({
        "name": link.label,
        "state": st,
        "events": rendered.events,
        "first_seq": rendered.first_seq,
        "last_seq": rendered.last_seq,
        "truncated": rendered.truncated,
        "markdown": rendered.text,
    })))
}

/// `POST /cctuiverse/v1/links/{id}/room`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "room", link_id = %id))]
pub async fn room<S: ExtrasContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let req = Request { peer, raw_id: &id, uri: &uri, headers: &headers, body: &body };
    let link = verified(&state, &req, false, Budget::Read).await?;
    let (LinkKind::Room, LinkRole::Inviter, Some(room_id)) = (link.kind, link.role, link.room_id)
    else {
        return Err(not_found());
    };
    let name = super::room_name(state.pool(), room_id).await.ok_or_else(not_found)?;
    let mut members: Vec<String> = crate::rooms::members(state.pool(), room_id)
        .await?
        .into_iter()
        .filter(|m| m.state != "archived")
        .map(|m| m.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "session".to_owned()))
        .collect();
    for other in super::room_links(state.pool(), room_id).await? {
        if other.id != link.id {
            members.push(format!("{} (remote)", other.peer_name()));
        }
    }
    let mut rows: Vec<RoomRow> = sqlx::query_as(
        "SELECT rm.seq, \
                CASE WHEN rm.sender_session_id IS NOT NULL \
                     THEN COALESCE(NULLIF(btrim(s.session_name), ''), 'session') \
                     ELSE rm.sender_label END, \
                rm.body, rm.created_at \
           FROM room_messages rm LEFT JOIN sessions s ON s.id = rm.sender_session_id \
          WHERE rm.room_id = $1 AND rm.created_at >= $3 \
          ORDER BY rm.seq DESC LIMIT $2",
    )
    .bind(room_id)
    .bind(ROOM_SNAPSHOT)
    .bind(link.activated_at)
    .fetch_all(state.pool())
    .await?;
    rows.reverse();
    let host_human = format!("{}'s human", link.label);
    let messages: Vec<Value> = rows
        .into_iter()
        .map(|(seq, sender_label, body, created_at)| {
            let sender = if sender_label == crate::rooms::HUMAN_LABEL {
                host_human.clone()
            } else {
                sender_label
            };
            json!({ "seq": seq, "sender_label": sender, "body": body, "created_at": created_at })
        })
        .collect();
    Ok(Json(json!({ "room_name": name, "members": members, "messages": messages })))
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "ask_peer", link_id = %link.id, route = %route))]
async fn ask_peer(
    state: &impl ExtrasContext,
    link: &Link,
    route: &str,
    body: &Value,
) -> Result<Value, AppError> {
    if !super::enabled(state) {
        return Err(AppError::new(StatusCode::NOT_FOUND, "cctuiverse is disabled on this server"));
    }
    if !link.usable() {
        return Err(AppError::new(StatusCode::CONFLICT, "the cctuiverse link is closed"));
    }
    let (Some(seed), Some(url), Some(peer_id)) =
        (link.seed(), link.peer_url.as_deref(), link.peer_link_id)
    else {
        return Err(AppError::new(StatusCode::CONFLICT, "the cctuiverse link is closed"));
    };
    let path = format!("/cctuiverse/v1/links/{peer_id}/{route}");
    match client::post_signed(state, &seed, link.id, url, &path, body).await {
        Ok((status, bytes)) if status.is_success() => serde_json::from_slice(&bytes)
            .map_err(|_| AppError::new(StatusCode::BAD_GATEWAY, "the peer answered garbage")),
        Ok((StatusCode::FORBIDDEN, _)) => {
            Err(AppError::new(StatusCode::FORBIDDEN, "the peer does not share its transcript"))
        }
        Ok((StatusCode::NOT_FOUND, _)) => {
            Err(AppError::new(StatusCode::CONFLICT, "the peer no longer recognises this link"))
        }
        Ok((status, _)) => {
            Err(AppError::new(StatusCode::BAD_GATEWAY, format!("the peer answered {status}")))
        }
        Err(e) => {
            tracing::info!(link = %link.id, "cctuiverse peer unreachable: {e}");
            Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, "the peer server is unreachable"))
        }
    }
}

/// Signed history read from the peer (session links). Err carries the peer's refusal.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "peer_history", link_id = %link.id))]
pub async fn peer_history(
    state: &impl ExtrasContext,
    link: &Link,
    before: Option<i64>,
    limit: Option<i64>,
) -> Result<Value, AppError> {
    if link.kind != LinkKind::Session {
        return Err(AppError::new(
            StatusCode::BAD_REQUEST,
            "this is a room link: use CctuiRoom peek",
        ));
    }
    let mut out =
        ask_peer(state, link, "history", &json!({ "before": before, "limit": limit })).await?;
    out["session_id"] = json!(super::remote_ref(link.id));
    out["name"] = json!(link.peer_name());
    out["relation"] = json!("remote");
    Ok(out)
}

/// Signed room snapshot from the host (joiner side of a room link).
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "peer_room", link_id = %link.id))]
pub async fn peer_room(state: &impl ExtrasContext, link: &Link) -> Result<Value, AppError> {
    if link.kind != LinkKind::Room || link.role != LinkRole::Joiner {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "this link is not a remote room"));
    }
    ask_peer(state, link, "room", &json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_delivery_maps_to_the_status_the_sender_acts_on() {
        assert!(delivery_status(Delivery::Delivered).is_ok());
        assert!(delivery_status(Delivery::HeldCold).is_ok(), "it is kept here, not to be resent");
        for (d, code) in [
            (Delivery::Archived, StatusCode::CONFLICT),
            (Delivery::Ended, StatusCode::CONFLICT),
            (Delivery::Offline, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            assert_eq!(delivery_status(d).unwrap_err().status(), code);
        }
    }
}
