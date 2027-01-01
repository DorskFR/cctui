//! A person's answer to an item of a session's "needs you" list.
//!
//! The item is settled and its message is stored in one transaction, so nothing
//! hangs on the page staying open. The message waits in the inbox for
//! [`USER_ACTION_UNDO_SECS`]; until it goes out the answer can be taken back.

use axum::extract::{Path, State};
use axum::{Extension, Json};
use cctui_proto::api::{
    AnswerUserActionRequest, USER_ACTION_ANSWER_MAX, USER_ACTION_UNDO_SECS, UserActionAnswered,
    UserActionOption,
};
use cctui_server_kernel::auth::{AuthContext, KeyKind};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;
use cctui_server_notify::notify::{self, producers};
use cctui_server_notify::routes::user_actions::{broadcast, list_of, person_only};
use cctui_server_sessions::inbox::deliver::wake_lane;
use cctui_server_sessions::inbox::store::{session_lane, session_lane_owner};
use cctui_server_sessions::routes::scheduled_messages::{Later, enqueue};
use cctui_server_sessions::schedule_tool::proposals;
use cctui_server_sessions::scheduled_messages::{ANSWER, KIND, seal, undeliverable_reason};
use chrono::{Duration, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use crate::state::AppState;

/// The answer in words: the chosen labels, and what the person wrote.
fn words(
    options: &[UserActionOption],
    multi: bool,
    req: &AnswerUserActionRequest,
) -> Result<(String, String), String> {
    let mut picks = req.picks.clone();
    picks.sort_unstable();
    picks.dedup();
    if picks.len() > 1 && !multi {
        return Err("this item takes one option".to_owned());
    }
    let chosen = picks
        .iter()
        .map(|at| options.get(*at).map(|o| o.label.as_str()))
        .collect::<Option<Vec<_>>>()
        .ok_or("this item has no such option")?
        .join(", ");
    let text = req.text.as_deref().map(str::trim).unwrap_or_default();
    if text.chars().count() > USER_ACTION_ANSWER_MAX {
        return Err(format!("an answer has at most {USER_ACTION_ANSWER_MAX} characters"));
    }
    if chosen.is_empty() && text.is_empty() {
        return Err("choose an option or write an answer".to_owned());
    }
    Ok((chosen, text.to_owned()))
}

/// The message the agent gets, as the person's own words.
fn message(title: &str, chosen: &str, text: &str, id: Uuid) -> String {
    let answer = match (chosen.is_empty(), text.is_empty()) {
        (false, false) => format!("{chosen}\n\n{text}"),
        (false, true) => chosen.to_owned(),
        (true, _) => text.to_owned(),
    };
    format!("Answer to \u{201c}{title}\u{201d}: {answer}\n\n(needs-you item {id})")
}

/// Whether the answer approves a change to the schedules of `owned_by`. With
/// words of its own it may ask for something else, so it approves nothing.
fn approves(
    ctx: &AuthContext,
    owned_by: Option<Uuid>,
    req: &AnswerUserActionRequest,
    text: &str,
) -> Result<bool, AppError> {
    let plain_yes = text.is_empty() && req.picks.first() == Some(&proposals::APPROVE);
    let Some(owner) = owned_by.filter(|_| plain_yes) else { return Ok(false) };
    proposals::may_approve(ctx, owner)?;
    Ok(true)
}

type Asked = (String, Option<Jsonb<Vec<UserActionOption>>>, bool, String, bool);

/// `POST /api/v1/sessions/{id}/user-actions/{aid}/answer`.
///
/// The first answer counts: a second one, from another device, changes nothing
/// and gets the list with the first.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, action_id = %action_id, user_id = %ctx.user_id)
)]
pub async fn answer(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Path((session_id, action_id)): Path<(String, Uuid)>,
    Json(req): Json<AnswerUserActionRequest>,
) -> Result<Json<UserActionAnswered>, AppError> {
    person_only(&ctx, kind.as_deref())?;
    let pool = state.pool();
    let owner = session_lane_owner(pool, &session_id)
        .await?
        .ok_or_else(|| AppError::not_found("no session with that id"))?
        .unwrap_or(ctx.user_id);
    let lane_id = session_lane(pool, owner, &session_id).await?;

    let mut tx = pool.begin().await?;
    let asked: Option<Asked> = sqlx::query_as(
        "SELECT a.title, a.options, a.multi, s.status, \
                COALESCE(s.status = 'ended' \
                         AND s.end_reason IN ('daemon_lost', 'machine_offline'), false) \
           FROM session_user_actions a JOIN sessions s ON s.id = a.session_id \
          WHERE a.id = $1 AND a.session_id = $2 AND a.status = 'open' FOR UPDATE OF a",
    )
    .bind(action_id)
    .bind(&session_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((title, options, multi, status, machine_away)) = asked else {
        drop(tx);
        let list = list_of(&state, &session_id).await?;
        if !list.items.iter().any(|i| i.id == action_id) {
            return Err(AppError::not_found("no such user action on this session"));
        }
        return Ok(Json(UserActionAnswered { list, applied: false, sent: false }));
    };
    let options = options.map(|o| o.0).unwrap_or_default();
    let (chosen, text) = words(&options, multi, &req).map_err(AppError::bad_request)?;
    let (note, _) =
        seal(&text, cctui_server_kernel::crypto::vault_key).map_err(AppError::bad_request)?;
    let note = [chosen.as_str(), note.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ");

    let owned_by = proposals::owner_of(&mut *tx, action_id).await?;
    let approved = approves(&ctx, owned_by, &req, &text)?;
    let note = if approved { proposals::NOT_YET.to_owned() } else { note };
    // An approval counts for an ended session too, once it cannot be taken back.
    // A session whose machine is away only counts as ended: the inbox keeps the
    // answer until it is back.
    let sent = approved || machine_away || undeliverable_reason(Some(&status)).is_none();
    let event = if sent {
        let (body, sealed_body) = seal(
            &message(&title, &chosen, &text, action_id),
            cctui_server_kernel::crypto::vault_key,
        )
        .map_err(AppError::bad_request)?;
        let later = Later {
            lane_id,
            author: ctx.user_id,
            body,
            sealed_body,
            origin: ANSWER,
            deliver_at: Utc::now() + Duration::seconds(USER_ACTION_UNDO_SECS),
        };
        Some(enqueue(&mut *tx, &later).await?)
    } else {
        None
    };
    sqlx::query(
        "UPDATE session_user_actions SET status = 'done', note = $2, resolved_at = now(), \
                resolved_by = 'user', answer_event = $3 WHERE id = $1",
    )
    .bind(action_id)
    .bind(&note)
    .bind(event)
    .execute(&mut *tx)
    .await?;
    if owned_by.is_some() {
        proposals::answered(&mut *tx, action_id, event, approved).await?;
    }
    let closed = producers::user_action_answered(&mut tx, action_id, &note).await?;
    tx.commit().await?;
    if let Some(notice) = closed {
        notify::in_app::changed(pool, &notice).await;
    }
    if sent {
        // The inbox sweep delivers it as well, should this server go away first.
        let state = state.clone();
        tokio::spawn(async move {
            let wait = u64::try_from(USER_ACTION_UNDO_SECS).unwrap_or_default();
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            wake_lane(&state, lane_id);
        });
    }
    let list = list_of(&state, &session_id).await?;
    broadcast(&state, &list);
    Ok(Json(UserActionAnswered { list, applied: true, sent }))
}

/// `DELETE /api/v1/sessions/{id}/user-actions/{aid}/answer`.
///
/// Opens the item again unless its message has gone out: `applied` is false then.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, action_id = %action_id)
)]
pub async fn take_back(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<KeyKind>>,
    Path((session_id, action_id)): Path<(String, Uuid)>,
) -> Result<Json<UserActionAnswered>, AppError> {
    person_only(&ctx, kind.as_deref())?;
    let mut tx = state.pool().begin().await?;
    let cancelled = sqlx::query(
        "UPDATE inbox_events e SET status = 'cancelled' FROM session_user_actions a \
          WHERE a.id = $1 AND a.session_id = $2 AND a.status = 'done' AND e.id = a.answer_event \
            AND e.status = 'pending' AND e.payload->>'kind' = $3 AND e.payload->>'origin' = $4 \
            AND NOT EXISTS (SELECT 1 FROM schedule_proposals p \
                             WHERE p.answer_event = e.id AND p.settled_at IS NOT NULL)",
    )
    .bind(action_id)
    .bind(&session_id)
    .bind(KIND)
    .bind(ANSWER)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if cancelled > 0 {
        sqlx::query(
            "UPDATE session_user_actions SET status = 'open', note = NULL, resolved_at = NULL, \
                    resolved_by = NULL, answer_event = NULL WHERE id = $1",
        )
        .bind(action_id)
        .execute(&mut *tx)
        .await?;
        proposals::answered(&mut *tx, action_id, None, false).await?;
    }
    tx.commit().await?;
    let list = list_of(&state, &session_id).await?;
    if !list.items.iter().any(|i| i.id == action_id) {
        return Err(AppError::not_found("no such user action on this session"));
    }
    if cancelled > 0 {
        broadcast(&state, &list);
    }
    Ok(Json(UserActionAnswered { list, applied: cancelled > 0, sent: cancelled == 0 }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<UserActionOption> {
        ["Yes", "Only harmless ones", "No"]
            .map(|label| UserActionOption { label: label.to_owned(), ..Default::default() })
            .into()
    }

    fn ask(picks: &[usize], text: Option<&str>) -> AnswerUserActionRequest {
        AnswerUserActionRequest { picks: picks.to_vec(), text: text.map(str::to_owned) }
    }

    #[test]
    fn an_answer_is_the_chosen_labels_and_own_words() {
        let said = |picks: &[usize], text, multi| words(&options(), multi, &ask(picks, text));
        assert_eq!(said(&[1], None, false), Ok(("Only harmless ones".into(), String::new())));
        assert_eq!(said(&[2, 0, 2], None, true), Ok(("Yes, No".into(), String::new())));
        assert_eq!(said(&[], Some(" later "), false), Ok((String::new(), "later".into())));
        assert!(said(&[0, 1], None, false).is_err(), "one of them");
        assert!(said(&[3], None, false).is_err(), "no such option");
        assert!(said(&[], Some("  "), false).is_err(), "nothing said");
        let long = "x".repeat(USER_ACTION_ANSWER_MAX + 1);
        assert!(said(&[], Some(&long), false).is_err());
    }

    #[test]
    fn the_agent_reads_what_was_asked_and_answered() {
        let id = Uuid::nil();
        let item = format!("\n\n(needs-you item {id})");
        let both = message("Ship it?", "Yes", "after lunch", id);
        assert_eq!(both, format!("Answer to \u{201c}Ship it?\u{201d}: Yes\n\nafter lunch{item}"));
        let own = message("Ship it?", "", "ask me later", id);
        assert_eq!(own, format!("Answer to \u{201c}Ship it?\u{201d}: ask me later{item}"));
    }
}
