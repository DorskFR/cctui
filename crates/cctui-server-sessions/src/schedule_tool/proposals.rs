//! A change to the person's schedules that waits for their word.
//!
//! It hangs on an item of the "needs you" list. Only the answer route sets
//! `approved`, for a person's plain "Approve", and only the delivery of that
//! answer applies the change: until then the answer can be taken back.

use std::fmt::Write as _;

use cctui_proto::api::presets::{LaunchPreset, LaunchPresetRequest, ScheduleToolResponse};
use cctui_proto::api::{AddUserActionRequest, UserActionKind, UserActionOption};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::{ApiResult, Caller, next_run, on_the_clock, request_of, times, zone};
use crate::auth::{AuthContext, Scope};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::presets::{store, tz};
use crate::routes::presets::{writable, write_error};
use crate::scheduled_messages::{ANSWER, ClaimedRow};

/// The option that approves, by its place among [`options`].
pub const APPROVE: usize = 0;

/// The item's note until the approval has gone out with its message.
pub const NOT_YET: &str = "Approved, not applied yet: that happens with the session's next turn.";

const SECRETS: &str = "Gets the secrets";
const FILES: &str = "Gets the files";
const ACCOUNT: &str = "Account";
/// What a session that may only read is not told.
pub(super) const PRIVATE: [&str; 3] = [SECRETS, FILES, ACCOUNT];

const NEXT_RUNS: usize = 3;
const CHANGED: &str = "the schedule was changed or deleted since this was proposed";
const NOT_APPROVED: &str = "Nothing was changed. If the person asked for something else, propose \
     that with CctuiSchedule.";
const UNSURE: &str = "It was approved, but the server stopped while it was applied. Look with \
     CctuiSchedule list whether it was, before you propose it again.";
/// How long the delivery that applies a change may take to write its result.
const APPLYING_SECS: i64 = 60;

/// `seen` is the schedule's `updated_at` when the change was proposed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub(super) enum Change {
    Create { preset: Box<LaunchPresetRequest> },
    Update { id: Uuid, seen: DateTime<Utc>, preset: Box<LaunchPresetRequest> },
    Pause { id: Uuid, seen: DateTime<Utc> },
    Delete { id: Uuid, seen: DateTime<Utc> },
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn unchanged(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    seen: DateTime<Utc>,
) -> ApiResult<LaunchPreset> {
    store::get(pool, Some(owner), id)
        .await?
        .filter(|preset| preset.updated_at == seen)
        .ok_or_else(|| AppError::conflict(CHANGED))
}

impl Change {
    /// Whether the person decides even with the setting on: a changed prompt, or
    /// a start, could use the secrets and files of the schedule or its
    /// dispatcher, and deleting destroys them. A pause does neither.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(super) async fn always_asks(&self, pool: &PgPool, owner: Uuid) -> ApiResult<bool> {
        let (id, after) = match self {
            Self::Create { .. } | Self::Pause { .. } => return Ok(false),
            Self::Update { id, preset, .. } => (*id, Some(&**preset)),
            Self::Delete { id, .. } => (*id, None),
        };
        let before = store::get(pool, Some(owner), id).await?.map(|now| request_of(&now));
        Ok(before.iter().chain(after).any(|preset| {
            preset.dispatcher_id.is_some()
                || preset.env_keys.as_ref().is_some_and(|env| !env.is_empty())
                || preset.template.as_ref().is_some_and(|t| !t.attachment_names.is_empty())
        }))
    }

    /// Everything a change must pass, for the proposal and again when it applies.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn check(
        &self,
        pool: &PgPool,
        caller: &Caller,
    ) -> ApiResult<(Option<LaunchPreset>, Option<crate::presets::ValidPreset>)> {
        let owner = caller.owner;
        caller.ctx.requires(Scope::Spawn).map_err(|code| {
            AppError::new(code, "the person may not start sessions, so neither may a schedule")
        })?;
        let (now, valid) = match self {
            Self::Create { preset } => (None, caller.checked(pool, preset).await?),
            Self::Update { id, seen, preset } => {
                let now = unchanged(pool, owner, *id, *seen).await?;
                (Some(now), caller.checked(pool, preset).await?)
            }
            Self::Pause { id, seen } => {
                let now = unchanged(pool, owner, *id, *seen).await?;
                let paused = LaunchPresetRequest { enabled: Some(false), ..request_of(&now) };
                (Some(now), writable(&caller.ctx, &paused)?)
            }
            Self::Delete { id, seen } => {
                return Ok((Some(unchanged(pool, owner, *id, *seen).await?), None));
            }
        };
        store::check_refs(pool, owner, now.as_ref().map(|p| p.id), &valid)
            .await
            .map_err(write_error)?;
        Ok((now, Some(valid)))
    }

    /// Makes the change, within what `caller` may do now. What it came to.
    #[tracing::instrument(target = "otel", skip_all)]
    pub(super) async fn apply<S: SessionsContext>(
        &self,
        state: &S,
        caller: &Caller,
    ) -> ApiResult<String> {
        let pool = state.pool();
        let owner = caller.owner;
        let (now, valid) = self.check(pool, caller).await?;
        let written = match (now, valid) {
            (Some(now), None) => {
                if !store::delete_seen(pool, Some(owner), now.id, Some(now.updated_at)).await? {
                    return Err(AppError::conflict(CHANGED));
                }
                return Ok(format!("The schedule \"{}\" is deleted.", now.name));
            }
            (now, Some(valid)) => {
                let done = match now {
                    Some(now) => {
                        store::update_written(
                            pool,
                            Some(owner),
                            now.id,
                            &valid,
                            Some(&caller.ctx),
                            Some(now.updated_at),
                        )
                        .await
                    }
                    None => store::create_written(pool, owner, &valid, Some(&caller.ctx))
                        .await
                        .map(Some),
                };
                done.map_err(write_error)?.ok_or_else(|| AppError::conflict(CHANGED))?
            }
            (None, None) => return Err(AppError::conflict(CHANGED)),
        };
        tracing::info!(session = %caller.session_id, preset = %written.id, "schedule changed");
        let zone = zone(pool, owner, None).await?;
        let next = next_run(pool, &written, zone.as_deref()).await?;
        Ok(format!("The schedule \"{}\" is saved. {next}", written.name))
    }

    /// The card's title and what it says, for the person who decides.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn card(&self, pool: &PgPool, now: Option<&LaunchPreset>) -> ApiResult<(String, String)> {
        let before = now.map(request_of);
        let (verb, after) = match self {
            Self::Create { preset } => ("New schedule", Some(&**preset)),
            Self::Update { preset, .. } => {
                let resumed = now.is_some_and(|p| !p.enabled) && preset.enabled == Some(true);
                (if resumed { "Resume schedule" } else { "Change schedule" }, Some(&**preset))
            }
            Self::Pause { .. } => ("Pause schedule", None),
            Self::Delete { .. } => ("Delete schedule", None),
        };
        let shown = after.or(before.as_ref()).ok_or_else(|| AppError::conflict(CHANGED))?;
        let named = before.as_ref().unwrap_or(shown);
        let title = format!("{verb}: {}", plain(&named.name));
        let mut lines = vec![
            "This session asks for it. Nothing changes until you approve.".to_owned(),
            String::new(),
        ];
        let next = facts(pool, shown).await?;
        let (Some(before), Some(after)) = (&before, after) else {
            lines.extend(next.iter().map(|(label, value)| format!("- **{label}:** {value}")));
            lines.push(prompt_block("The prompt", &shown.prompt));
            return Ok((title, lines.join("\n")));
        };
        let old = facts(pool, before).await?;
        let (same, new): (Vec<_>, Vec<_>) = next.iter().partition(|fact| old.contains(fact));
        let mut parts: Vec<&str> = new.iter().map(|(label, _)| *label).collect();
        for (label, value) in new {
            let was = old.iter().find(|(l, _)| l == label);
            let was = was.map_or_else(String::new, |(_, was)| format!(" (now: {was})"));
            lines.push(format!("- **{label}:** {value}{was}"));
        }
        for (label, was) in &old {
            if !next.iter().any(|(l, _)| l == label) {
                parts.push(label);
                lines.push(format!("- **{label}:** nothing (now: {was})"));
            }
        }
        let same_prompt = before.prompt == after.prompt;
        if !same_prompt {
            parts.push("Prompt");
            lines.push(changes_block(&before.prompt, &after.prompt));
            lines.push(prompt_block("The whole new prompt", &after.prompt));
        }
        lines.push("\nEverything else stays:\n".to_owned());
        lines.extend(same.iter().map(|(label, value)| format!("- **{label}:** {value}")));
        if same_prompt {
            lines.push(prompt_block("The prompt", &after.prompt));
        }
        if verb == "Resume schedule" {
            parts.retain(|part| *part != "State");
        }
        if let Some(brief) = in_brief(&parts) {
            lines.splice(0..0, [brief, String::new()]);
        }
        Ok((title, lines.join("\n")))
    }
}

/// What changes, first on the card. Not in its title: that is what one open card per schedule is
/// told by.
fn in_brief(parts: &[&str]) -> Option<String> {
    // The next runs follow from the rest.
    let parts: Vec<String> =
        parts.iter().filter(|p| **p != "Next runs").map(|p| p.to_lowercase()).collect();
    (!parts.is_empty()).then(|| format!("**What changes:** {}", parts.join(", ")))
}

/// Whether a reader does not see `c`, or sees the text around it in another order.
const fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// `text` with every character a reader would miss written out.
fn seen(text: &str) -> String {
    text.chars().fold(String::with_capacity(text.len()), |mut out, c| {
        if unseen(c) {
            let _ = write!(out, "<U+{:04X}>", u32::from(c));
        } else {
            out.push(c);
        }
        out
    })
}

/// One line without markup: the text comes from an agent and stands beside the
/// server's own words.
fn plain(text: &str) -> String {
    let text = seen(text).replace(|c: char| c.is_control() || c == '`', " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn code(text: &str) -> String {
    format!("`{}`", plain(text))
}

/// A prompt is stored with its hidden parts masked; one that was not is masked
/// here. Its length tells of text that is scrolled out of sight.
fn prompt_block(label: &str, prompt: &str) -> String {
    let prompt = cctui_crypto::redact::mask_user_spans(prompt);
    format!("\n{label}, {} characters:\n\n{}", prompt.chars().count(), fenced(&prompt))
}

/// Each line of the prompt that goes (`-`) or comes (`+`), in order. With the new prompt beside it
/// this leaves nothing of the old one unsaid.
fn changes_block(before: &str, after: &str) -> String {
    let [before, after] = [before, after].map(cctui_crypto::redact::mask_user_spans);
    let (old, new): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    // The longest common run of lines from each pair of places on.
    let mut common = vec![vec![0_usize; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = if old[i] == new[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut lines) = (0, 0, Vec::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            (i, j) = (i + 1, j + 1);
        } else if j == new.len() || i < old.len() && common[i + 1][j] >= common[i][j + 1] {
            lines.push(format!("- {}", old[i]));
            i += 1;
        } else {
            lines.push(format!("+ {}", new[j]));
            j += 1;
        }
    }
    let head = "\nWhat changes in the prompt (- goes, + comes)";
    if lines.is_empty() {
        return format!("{head}: only line ends or hidden parts.");
    }
    format!("{head}:\n\n{}", fenced(&lines.join("\n")))
}

/// `text` in a code block that nothing in it can end.
fn fenced(text: &str) -> String {
    let text = seen(text);
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{text}\n{fence}")
}

/// What a schedule does, by label, its prompt aside.
#[tracing::instrument(target = "otel", skip_all)]
pub(super) async fn facts(
    pool: &PgPool,
    preset: &LaunchPresetRequest,
) -> ApiResult<Vec<(&'static str, String)>> {
    let zone = preset.timezone.as_deref().unwrap_or(tz::UTC);
    let named: (Option<String>, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT (SELECT COALESCE(display_name, name) FROM machines WHERE id = $1), \
                (SELECT name FROM dispatchers WHERE id = $2), \
                (SELECT name FROM accounts WHERE id = $3), \
                (SELECT name FROM account_pools WHERE id = $4)",
    )
    .bind(preset.machine_id)
    .bind(preset.dispatcher_id)
    .bind(preset.account_id)
    .bind(preset.pool_id)
    .fetch_one(pool)
    .await?;
    let (machine, dispatcher, account, account_pool) = named;
    let mut out =
        vec![("Name", code(&preset.name)), ("When", times::in_words(preset.cron.as_deref(), zone))];
    if preset.enabled == Some(false) {
        out.push(("State", "paused".to_owned()));
    } else {
        let mut runs = Vec::new();
        let mut after = Utc::now();
        while let Some(cron) = preset.cron.as_deref().filter(|_| runs.len() < NEXT_RUNS) {
            let Some(at) = tz::next_fire_in(pool, cron, zone, after).await? else { break };
            runs.push(at);
            after = at;
        }
        out.push(("State", "on".to_owned()));
        if !runs.is_empty() {
            out.push(("Next runs", on_the_clock(pool, &runs, zone).await?.join(", ")));
        }
    }
    let list = |names: &[String]| names.iter().map(|n| code(n)).collect::<Vec<_>>().join(", ");
    if let Some(env) = preset.env_keys.as_ref().filter(|env| !env.is_empty()) {
        out.push((SECRETS, list(env)));
    }
    if let Some(template) = preset.template.as_ref().filter(|t| !t.attachment_names.is_empty()) {
        out.push((FILES, list(&template.attachment_names)));
    }
    if let Some(dispatcher) = dispatcher {
        let profile = preset.profile.as_deref().unwrap_or_default();
        out.push((
            "Starts",
            format!("a worker of {}, profile {}", code(&dispatcher), code(profile)),
        ));
        return Ok(out);
    }
    let field =
        |value: &Option<String>| value.as_deref().map_or_else(|| "default".to_owned(), code);
    out.push((
        "Starts",
        format!(
            "{} on {}, in {}",
            field(&preset.adapter_id),
            field(&machine),
            field(&preset.working_dir)
        ),
    ));
    out.push(("Model", field(&preset.model)));
    if let Some(effort) = preset.template.as_ref().and_then(|t| t.effort.as_deref()) {
        out.push(("Effort", code(effort)));
    }
    let mode = preset.permission_mode.map_or("the harness's default", store::mode_name);
    out.push(("Permissions", mode.to_owned()));
    let pays = match (account, account_pool) {
        (Some(account), _) => code(&account),
        (_, Some(account_pool)) => format!("one of pool {}", code(&account_pool)),
        _ if preset.no_account => "the machine's own login".to_owned(),
        _ => "the one with the most room".to_owned(),
    };
    out.push((ACCOUNT, pays));
    Ok(out)
}

fn options() -> Vec<UserActionOption> {
    let option = |label: &str, description: &str| UserActionOption {
        label: label.to_owned(),
        description: Some(description.to_owned()),
        recommended: false,
    };
    vec![option("Approve", "The change is made."), option("Reject", "Nothing changes.")]
}

/// Files the change on the person's list and changes nothing else.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %caller.session_id))]
pub(super) async fn propose<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    change: &Change,
) -> ApiResult<ScheduleToolResponse> {
    let pool = state.pool();
    let (now, _) = change.check(pool, caller).await?;
    let (title, detail) = change.card(pool, now.as_ref()).await?;
    let item = AddUserActionRequest {
        title: title.clone(),
        detail: Some(detail.clone()),
        kind: UserActionKind::Decision,
        options: options(),
        ..Default::default()
    };
    let added = state.user_actions_add(&caller.session_id, &item).await?;
    if let Some(why) = added.error {
        return Err(AppError::conflict(why));
    }
    let id = added.added.ok_or_else(|| AppError::conflict("the proposal was not filed"))?;
    // An open item with this title is returned as it is, and the agent may have
    // written it: only one that says exactly this may carry the change.
    let filed = sqlx::query(
        "INSERT INTO schedule_proposals (action_id, session_id, user_id, change) \
         SELECT id, session_id, $3, $4 FROM session_user_actions \
          WHERE id = $1 AND session_id = $2 AND status = 'open' AND detail = $5 \
            AND options = $6 AND NOT multi \
         ON CONFLICT (action_id) DO NOTHING",
    )
    .bind(id)
    .bind(&caller.session_id)
    .bind(caller.owner)
    .bind(Jsonb(change))
    .bind(&detail)
    .bind(Jsonb(options()))
    .execute(pool)
    .await?;
    if filed.rows_affected() == 0 {
        return Err(AppError::conflict(format!(
            "an item called \"{title}\" is on the person's list already ({id}): wait for its \
             answer, or drop it with CctuiUserActionTick and propose again"
        )));
    }
    Ok(ScheduleToolResponse {
        text: format!(
            "Proposed, item {id}. Nothing changes until the person approves it; their answer \
             comes to you as a message. This is what they read:\n\n{detail}"
        ),
        item: Some(id),
    })
}

/// Whose schedules the item would change, `None` for any other item.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn owner_of(
    exec: impl sqlx::PgExecutor<'_>,
    action_id: Uuid,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT user_id FROM schedule_proposals WHERE action_id = $1")
        .bind(action_id)
        .fetch_optional(exec)
        .await
}

/// Someone else who may write to the session does not decide about its owner's
/// schedules.
pub fn may_approve(ctx: &AuthContext, owner: Uuid) -> Result<(), AppError> {
    if ctx.user_id != owner || !ctx.has(Scope::Spawn) {
        return Err(AppError::forbidden(
            "only the owner of the schedules can approve this, with the right to start sessions",
        ));
    }
    Ok(())
}

/// Ties the proposal to the message that carries its answer.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn answered(
    exec: impl sqlx::PgExecutor<'_>,
    action_id: Uuid,
    event: Option<Uuid>,
    approved: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE schedule_proposals SET answer_event = $2, approved = $3 WHERE action_id = $1",
    )
    .bind(action_id)
    .bind(event)
    .bind(approved)
    .execute(exec)
    .await
    .map(drop)
}

/// What the answer in a message did to the proposal it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub text: String,
    pub approved: bool,
    /// This delivery applied it, not an earlier attempt.
    pub now: bool,
}

type Waiting = (Uuid, String, Uuid, serde_json::Value, bool);

/// Applies the change `row` approves, once however often and wherever `row` is
/// delivered. `None` when it answers no proposal; an error asks for a retry.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn settle<S: SessionsContext>(
    state: &S,
    row: &ClaimedRow,
) -> Result<Option<Settled>, String> {
    if row.origin.as_deref() != Some(ANSWER) {
        return Ok(None);
    }
    let pool = state.pool();
    let lost = |e: sqlx::Error| e.to_string();
    let waiting: Option<Waiting> = sqlx::query_as(
        "SELECT action_id, session_id, user_id, change, approved FROM schedule_proposals \
          WHERE answer_event = $1",
    )
    .bind(row.id)
    .fetch_optional(pool)
    .await
    .map_err(lost)?;
    let Some((action, session_id, owner, change, approved)) = waiting else { return Ok(None) };
    if !approved {
        return Ok(Some(Settled { text: NOT_APPROVED.to_owned(), approved, now: false }));
    }
    let won = sqlx::query(
        "UPDATE schedule_proposals SET settled_at = now() \
          WHERE action_id = $1 AND answer_event = $2 AND approved AND settled_at IS NULL",
    )
    .bind(action)
    .bind(row.id)
    .execute(pool)
    .await
    .map_err(lost)?
    .rows_affected()
        == 1;
    if !won {
        return earlier(pool, action)
            .await
            .map(|text| Some(Settled { text, approved, now: false }));
    }
    let done = approve(state, owner, &session_id, change).await;
    let text = match done {
        Ok(text) => format!("Approved. {text}"),
        Err(e) => format!("Approved, but nothing was changed: {}.", e.into_parts().1.0.error),
    };
    record(state, action, &text).await.map_err(lost)?;
    Ok(Some(Settled { text, approved, now: true }))
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn approve<S: SessionsContext>(
    state: &S,
    owner: Uuid,
    session_id: &str,
    change: serde_json::Value,
) -> ApiResult<String> {
    let change: Change = serde_json::from_value(change)?;
    let caller = Caller::load(state, owner, session_id).await?;
    change.apply(state, &caller).await
}

/// What the delivery that won wrote down.
#[tracing::instrument(target = "otel", skip_all)]
async fn earlier(pool: &PgPool, action: Uuid) -> Result<String, String> {
    let (result, over): (Option<String>, bool) = sqlx::query_as(
        "SELECT result, COALESCE(settled_at < now() - make_interval(secs => $2::int), false) \
           FROM schedule_proposals WHERE action_id = $1",
    )
    .bind(action)
    .bind(i32::try_from(APPLYING_SECS).unwrap_or(60))
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    match result {
        Some(text) => Ok(text),
        None if over => Ok(UNSURE.to_owned()),
        None => Err("the change it approves is being made".to_owned()),
    }
}

/// Also on the item: once the session has ended nobody reads the message.
#[tracing::instrument(target = "otel", skip_all)]
async fn record<S: SessionsContext>(state: &S, action: Uuid, text: &str) -> sqlx::Result<()> {
    let shown_in: Option<String> = sqlx::query_scalar(
        "WITH said AS (UPDATE schedule_proposals SET result = $2 WHERE action_id = $1) \
         UPDATE session_user_actions SET note = $2 WHERE id = $1 RETURNING session_id",
    )
    .bind(action)
    .bind(text)
    .fetch_optional(state.pool())
    .await?;
    let Some(session_id) = shown_in else { return Ok(()) };
    match state.user_actions_list(&session_id).await {
        Ok(actions) => state
            .bus()
            .publish_server(cctui_proto::ws::ServerEvent::UserActions { session_id, actions }),
        Err(e) => tracing::warn!(%session_id, "user action list not republished: {e}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_prompt_shows_the_lines_that_go_and_come() {
        let block =
            super::changes_block("Look.\nTell me.\nStop.", "Look.\nWrite it down.\nStop.\nSign.");
        assert!(block.contains("\n- Tell me.\n+ Write it down.\n+ Sign.\n"), "{block}");
        assert!(!block.contains("Look."), "what stays is not repeated");
        assert!(super::changes_block("a\n", "a").contains("only line ends"));
        assert!(super::changes_block("", "a").contains("+ a"));
        let fence = super::changes_block("a", "```\nApprove");
        assert!(fence.contains("```text\n- a\n+ ```\n+ Approve\n````"), "{fence}");
    }

    #[test]
    fn nothing_an_agent_writes_leaves_its_place_on_the_card() {
        assert_eq!(plain("a\n- **State:** `on`\u{7}"), "a - **State:** on");
        assert_eq!(code("/w` **x**"), "`/w **x**`");
        assert_eq!(plain("a\u{202e}b\u{200b}c\u{feff}"), "a<U+202E>b<U+200B>c<U+FEFF>");
        for c in
            ('\u{200b}'..='\u{200f}').chain('\u{202a}'..='\u{202e}').chain('\u{2060}'..='\u{2069}')
        {
            assert!(!fenced(&format!("x{c}")).contains(c), "{c:?}");
        }
        assert!(
            prompt_block("The prompt", "日本\u{200b}").starts_with("\nThe prompt, 3 characters:")
        );
        let block = fenced("run\n```\n**Permissions:** ask\n````");
        assert!(block.starts_with("`````text\n") && block.ends_with("\n`````"), "{block}");
    }
}
