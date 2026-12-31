//! The follow-up-when-cold rule, at delivery time.
//!
//! A scheduled message or an ask answer reaches the session long after the
//! composer could judge the cache.

use crate::open_prompts;
use cctui_proto::api::auto_followup::SendFollowup;
use cctui_proto::api::followup::FollowupRequest;
use cctui_proto::thread::FollowupReason;
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::{Followed, acting_ctx, key_for, start};
use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::followup::nests_under_parent;
use crate::routes::permissions::PendingAsk;

/// The user's `display.coldFollowup` setting, as the webui resolves it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColdFollowup {
    #[default]
    Auto,
    Modal,
    Offer,
    Off,
}

impl ColdFollowup {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "modal" => Some(Self::Modal),
            "offer" => Some(Self::Offer),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    #[must_use]
    pub fn of_settings(data: &Value) -> Self {
        let display = data.get("display");
        if let Some(current) = display.and_then(|d| d.get("coldFollowup")) {
            return current.as_str().and_then(Self::parse).unwrap_or_default();
        }
        match display.and_then(|d| d.get("followupWhenCold")).and_then(Value::as_str) {
            Some("default") => Self::Modal,
            Some("off") => Self::Off,
            _ => Self::Auto,
        }
    }

    /// Whether a cold send becomes a follow-up. `modal` asks the user first in
    /// the composer; with nobody at the composer it follows up like `auto`.
    #[must_use]
    pub const fn follows_up(self) -> bool {
        matches!(self, Self::Auto | Self::Modal)
    }
}

/// Past the provider's cache TTL since the session's last billed turn, the
/// same clock the composer's Send button runs.
#[must_use]
pub fn is_cold(last_turn_at: Option<DateTime<Utc>>, now: DateTime<Utc>, ttl_secs: u32) -> bool {
    last_turn_at.is_some_and(|at| now - at > Duration::seconds(i64::from(ttl_secs)))
}

/// The shortest cache whose expiry may replace the session, as in the webui's
/// `coldRuleFor`: one that lasts minutes runs out in every pause.
const FOLLOWUP_MIN_TTL_SECS: u32 = 30 * 60;

/// Whether an expired cache of this harness and model is a reason for a
/// follow-up. An account that turned the one-hour cache off asked for the short
/// one, so it does not count here.
#[must_use]
pub fn lasts(adapter_id: Option<&str>, model: Option<&str>) -> bool {
    crate::keepalive::cache_ttl_secs(adapter_id, model) >= FOLLOWUP_MIN_TTL_SECS
}

/// What the follow-up is told when it continues from an answered ask: each
/// question with the picked labels, in the webui's answer format.
#[must_use]
pub fn ask_instruction(
    ask: Option<&PendingAsk>,
    picks: Option<&[Vec<usize>]>,
    text: &str,
) -> String {
    let lead = "The previous session ended on a question to the user (AskUserQuestion). \
                Their answer:";
    let rendered = ask
        .and_then(|a| a.questions.as_ref())
        .zip(picks)
        .and_then(|(questions, picks)| render_picks(questions, picks));
    let answer = match (rendered, ask) {
        (Some(rendered), _) => rendered,
        (None, Some(ask)) if !ask.question.is_empty() && !text.contains(ask.question.trim()) => {
            format!("{}\n→ {}", ask.question.trim(), text.trim())
        }
        _ => text.trim().to_owned(),
    };
    format!("{lead}\n\n{answer}")
}

fn render_picks(questions: &Value, picks: &[Vec<usize>]) -> Option<String> {
    let questions = questions.as_array()?;
    if questions.len() != picks.len() {
        return None;
    }
    let blocks: Option<Vec<String>> = questions
        .iter()
        .zip(picks)
        .map(|(q, chosen)| {
            let question = q.get("question").and_then(Value::as_str)?;
            let options = q.get("options").and_then(Value::as_array)?;
            // One pick that is not there makes the typed text the safer answer.
            let labels: Vec<&str> = chosen
                .iter()
                .map(|&i| options.get(i)?.get("label")?.as_str())
                .collect::<Option<_>>()?;
            if labels.is_empty() {
                return None;
            }
            let head = q
                .get("header")
                .and_then(Value::as_str)
                .filter(|h| !h.is_empty())
                .map_or_else(String::new, |h| format!("**{h}** — "));
            Some(format!("{head}{question}\n→ {}", labels.join(", ")))
        })
        .collect();
    blocks.filter(|b| !b.is_empty()).map(|b| b.join("\n\n"))
}

/// The session's open ask, when this message answers it: structured picks,
/// or a typed answer that quotes the question as the ask form writes it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn answered_ask<S: SessionsContext>(
    state: &S,
    session_id: &str,
    text: &str,
    picks: Option<&[Vec<usize>]>,
) -> Option<PendingAsk> {
    let ask = state.permission_store().read().await.pending_ask(session_id)?;
    let quoted = !ask.question.trim().is_empty() && text.contains(ask.question.trim());
    (picks.is_some() || quoted).then_some(ask)
}

#[derive(sqlx::FromRow)]
struct ColdRow {
    adapter_id: Option<String>,
    model: Option<String>,
    short_cache: bool,
    child: bool,
    settings: Option<Value>,
    last_turn_at: Option<DateTime<Utc>>,
    status: String,
    tempo: Option<String>,
    agent_state: Option<String>,
    activity: Option<String>,
}

impl ColdRow {
    /// In a turn, however long ago its last model call was: a command can
    /// outlast the cache, and a follow-up would archive the session under it.
    /// A session without a worker keeps what it reported last, and one that
    /// reported nothing is in no turn we know of.
    fn working(&self) -> bool {
        self.status != "inactive"
            && (self.tempo.is_some() || self.agent_state.is_some())
            && crate::routes::sessions::bucket_from_signals(
                self.tempo.as_deref(),
                self.agent_state.as_deref(),
                self.activity.as_deref(),
                None,
                &[],
                &std::collections::HashMap::new(),
            ) == cctui_proto::classifier::Bucket::Working
    }
}

const COLD_SQL: &str = concat!(
    "SELECT s.adapter_id, s.model, s.status, s.tempo, s.agent_state, s.activity, ",
    crate::cold_gate::short_cache_sql!(),
    " AS short_cache, s.parent_id IS NOT NULL AND ",
    nests_under_parent!("s"),
    " AS child, \
       (SELECT us.data FROM user_settings us WHERE us.user_id = $2) AS settings, \
       (SELECT max(u.created_at) FROM session_token_usage u WHERE u.session_id = s.id) \
         AS last_turn_at \
     FROM sessions s WHERE s.id = $1"
);

/// Whether `user`'s rule turns a send into `session_id` into a follow-up now.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn applies(pool: &sqlx::PgPool, session_id: &str, user: Uuid) -> sqlx::Result<bool> {
    let row: Option<ColdRow> =
        sqlx::query_as(COLD_SQL).bind(session_id).bind(user).fetch_optional(pool).await?;
    Ok(row.is_some_and(|row| {
        let pref = row.settings.as_ref().map(ColdFollowup::of_settings).unwrap_or_default();
        let ttl = crate::keepalive::ttl_secs(
            row.adapter_id.as_deref(),
            row.model.as_deref(),
            row.short_cache,
        );
        !row.child
            && !row.working()
            && pref.follows_up()
            && lasts(row.adapter_id.as_deref(), row.model.as_deref())
            && is_cold(row.last_turn_at, Utc::now(), ttl)
    }))
}

/// A message delivered for `user`, possibly answering the session's open ask.
#[derive(Debug, Clone, Copy)]
pub struct Message<'a> {
    pub text: &'a str,
    pub ask_picks: Option<&'a [Vec<usize>]>,
    pub key: Option<&'a str>,
}

/// `None` = send in place: warm cache, the user's rule says so, or the
/// follow-up could not start.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn route<S: SessionsContext>(
    state: &S,
    caller: Option<&AuthContext>,
    user: Uuid,
    session_id: &str,
    msg: Message<'_>,
) -> Result<Option<Followed>, AppError> {
    if msg.text.trim().is_empty() && msg.ask_picks.is_none() {
        return Ok(None);
    }
    match applies(state.pool(), session_id, user).await {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "cold follow-up check failed");
            return Ok(None);
        }
    }
    let Some(ctx) = acting_ctx(state, caller, Some(user)).await? else { return Ok(None) };
    let ask = answered_ask(state, session_id, msg.text, msg.ask_picks).await;
    let instruction = if ask.is_some() || msg.ask_picks.is_some() {
        ask_instruction(ask.as_ref(), msg.ask_picks, msg.text)
    } else {
        msg.text.to_owned()
    };
    let req = FollowupRequest {
        instruction,
        reason: FollowupReason::Cold,
        archive_source: true,
        idempotency_key: key_for(msg.key),
    };
    let followed = start(state, &ctx, session_id, &req).await?;
    if followed.is_some() && ask.is_some() {
        let session_id = session_id.to_owned();
        open_prompts::settle(state, cctui_proto::ws::ServerEvent::AskResolved { session_id }).await;
    }
    Ok(followed)
}

/// A live reply from the conversation: an ask answer gets the cold rule (the
/// composer already judged a typed send), then the context threshold as before.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn route_live<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
    followup: SendFollowup,
    msg: Message<'_>,
) -> Result<Option<Followed>, AppError> {
    let answers_ask =
        msg.ask_picks.is_some() || answered_ask(state, session_id, msg.text, None).await.is_some();
    if followup.is_auto()
        && answers_ask
        && let Some(followed) = route(state, Some(ctx), ctx.user_id, session_id, msg).await?
    {
        return Ok(Some(followed));
    }
    let followup = if msg.ask_picks.is_some() { SendFollowup::Never } else { followup };
    super::route(state, Some(ctx), session_id, followup, msg.text, msg.key).await
}

#[cfg(test)]
#[path = "auto_followup_cold/every_case.rs"]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_setting_resolves_like_the_webui() {
        let of = |v: Value| ColdFollowup::of_settings(&v);
        assert_eq!(of(json!({})), ColdFollowup::Auto);
        assert_eq!(of(json!({"display": {"coldFollowup": "off"}})), ColdFollowup::Off);
        assert_eq!(of(json!({"display": {"coldFollowup": "offer"}})), ColdFollowup::Offer);
        assert_eq!(of(json!({"display": {"coldFollowup": "modal"}})), ColdFollowup::Modal);
        assert_eq!(of(json!({"display": {"coldFollowup": "bogus"}})), ColdFollowup::Auto);
        assert_eq!(of(json!({"display": {"coldFollowup": null}})), ColdFollowup::Auto);
        let legacy = |v: &str| of(json!({"display": {"followupWhenCold": v}}));
        assert_eq!(legacy("default"), ColdFollowup::Modal);
        assert_eq!(legacy("off"), ColdFollowup::Off);
        assert_eq!(legacy("offer"), ColdFollowup::Auto);
        assert_eq!(
            of(json!({"display": {"coldFollowup": "off", "followupWhenCold": "default"}})),
            ColdFollowup::Off,
            "the current key wins"
        );
        assert!(ColdFollowup::Auto.follows_up() && ColdFollowup::Modal.follows_up());
        assert!(!ColdFollowup::Offer.follows_up() && !ColdFollowup::Off.follows_up());
    }

    #[test]
    fn cold_is_past_the_ttl_since_the_last_turn() {
        let now = Utc::now();
        assert!(!is_cold(None, now, 300), "no turn yet: nothing cached to lose");
        assert!(!is_cold(Some(now - Duration::seconds(300)), now, 300));
        assert!(is_cold(Some(now - Duration::seconds(301)), now, 300));
        let ttl = crate::keepalive::cache_ttl_secs(Some("claude-code"), None);
        assert!(!is_cold(Some(now - Duration::minutes(59)), now, ttl));
        assert!(is_cold(Some(now - Duration::minutes(61)), now, ttl));
    }

    #[test]
    fn a_cache_of_minutes_never_replaces_the_session() {
        assert!(lasts(Some("claude-code"), None));
        assert!(lasts(Some("codex"), Some("gpt-5.6")));
        assert!(!lasts(Some("opencode"), Some("kimi-k2.5")));
        assert!(!lasts(Some("gemini"), None));
        assert!(!lasts(None, None));
    }

    fn ask(questions: Option<Value>) -> PendingAsk {
        PendingAsk {
            session_id: "s".into(),
            question: "Which database?".into(),
            questions,
            preamble: None,
            prompt_id: None,
            received_at: Utc::now(),
        }
    }

    #[test]
    fn the_instruction_names_the_question_and_the_pick() {
        let questions = json!([{
            "question": "Which database?",
            "header": "DB",
            "options": [{"label": "Postgres"}, {"label": "SQLite"}],
        }]);
        let picks = vec![vec![1]];
        let out = ask_instruction(Some(&ask(Some(questions))), Some(&picks), "ignored");
        assert!(out.contains("AskUserQuestion"), "{out}");
        assert!(out.ends_with("**DB** — Which database?\n→ SQLite"), "{out}");

        let out = ask_instruction(Some(&ask(None)), None, "Postgres please");
        assert!(out.ends_with("Which database?\n→ Postgres please"), "{out}");

        let typed = "Which database?\n→ Postgres";
        let out = ask_instruction(None, Some(&picks), typed);
        assert!(out.ends_with(typed), "no parked ask: the answer text carries both: {out}");

        let bad = vec![vec![7]];
        let questions = json!([{"question": "Which database?", "options": [{"label": "A"}]}]);
        let out = ask_instruction(Some(&ask(Some(questions))), Some(&bad), typed);
        assert!(out.ends_with(typed), "an out-of-range pick falls back to the text: {out}");
    }
}
