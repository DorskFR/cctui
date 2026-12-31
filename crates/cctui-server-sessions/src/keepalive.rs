//! Session keep-alive: ticks an idle session every `interval_secs` so the
//! provider's prompt cache stays warm.
//!
//! A tick is a real turn (tokens, activity
//! bump, possible worker resume), hence the skip rules and the tick budget.
//! Claims go through one guarded `UPDATE … RETURNING`, so replicas cannot
//! double-send.

use cctui_proto::api::{KeepaliveState, SessionKeepaliveRequest};
use cctui_proto::features::Feature;
use chrono::{DateTime, Duration, Utc};

use crate::context::SessionsContext;
use crate::soft_limit::UsageWindow;
use crate::store::sessions::SessionRowStatus;
use cctui_server_kernel::sessions_types::Incoming;

/// Ticks sent without a human message before the schedule pauses.
pub const DEFAULT_MAX_TICKS: u32 = 6;
/// Bounds on a user-chosen interval.
pub const MIN_INTERVAL_SECS: u32 = 60;
pub const MAX_INTERVAL_SECS: u32 = 24 * 3600;
/// Margin under the provider's cache TTL so the tick lands before expiry.
const TTL_MARGIN_SECS: u32 = 120;
/// Never tick an account past this share of any usage window.
pub const USAGE_CEILING_PCT: f64 = 90.0;
/// Sessions claimed per sweep.
const BATCH: i64 = 20;

/// Prefix of every tick; the webui and the stamp below key on it.
pub const TICK_MARKER: &str = "[cctui keep-alive";

/// Cache TTLs per provider family, mirroring the webui's `cacheTtl.ts`.
const ANTHROPIC_TTL_SECS: u32 = 60 * 60;
const OPENAI_GPT56_TTL_SECS: u32 = 30 * 60;
const DEFAULT_TTL_SECS: u32 = 5 * 60;

fn is_gpt56_or_later(model: &str) -> bool {
    let lower = model.to_lowercase();
    let Some(rest) = lower.find("gpt-").map(|i| &lower[i + 4..]) else {
        return false;
    };
    let mut parts = rest.split(|c: char| !c.is_ascii_digit() && c != '.');
    let ver = parts.next().unwrap_or("");
    let mut nums = ver.split('.');
    let major: u32 = nums.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let minor: u32 = nums.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    major > 5 || (major == 5 && minor >= 6)
}

/// [`ttl_secs`] of a session whose account keeps the default cache.
#[must_use]
pub fn cache_ttl_secs(adapter_id: Option<&str>, model: Option<&str>) -> u32 {
    ttl_secs(adapter_id, model, false)
}

/// How long the provider keeps a session's prompt cache.
///
/// `short`: the account turned the one-hour cache off, which only Claude Code
/// asks for; any other harness on a Claude model has the five minutes. For an
/// `OpenAI` model the model decides, whichever harness runs it.
#[must_use]
pub fn ttl_secs(adapter_id: Option<&str>, model: Option<&str>, short: bool) -> u32 {
    if adapter_id.is_some_and(|a| a.to_lowercase().contains("claude")) {
        return if short { DEFAULT_TTL_SECS } else { ANTHROPIC_TTL_SECS };
    }
    if model.is_some_and(is_gpt56_or_later) {
        return OPENAI_GPT56_TTL_SECS;
    }
    DEFAULT_TTL_SECS
}

/// Default tick interval: the provider TTL minus a two-minute margin, never
/// below [`MIN_INTERVAL_SECS`].
#[must_use]
pub fn default_interval_secs(adapter_id: Option<&str>, model: Option<&str>) -> u32 {
    cache_ttl_secs(adapter_id, model).saturating_sub(TTL_MARGIN_SECS).max(MIN_INTERVAL_SECS)
}

/// The tick text. The timestamp keeps every tick a distinct transcript event
/// (the dedup index would otherwise swallow a repeat).
#[must_use]
pub fn tick_prompt(now: DateTime<Utc>) -> String {
    format!(
        "{TICK_MARKER} {}] Cache keep-alive tick. Reply with a single word.",
        now.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

/// A timer wake carries the tick marker so it never counts as a human turn.
#[must_use]
pub fn timer_prompt(now: DateTime<Utc>, prompt: &str) -> String {
    format!("{TICK_MARKER} timer {}] {prompt}", now.format("%Y-%m-%dT%H:%M:%SZ"))
}

/// Whether a user-role message text is one of our ticks.
#[must_use]
pub fn is_tick(text: &str) -> bool {
    after_marker(text).is_some()
}

/// Whether a tick is a timer wake: it carries a prompt, so its turn is work.
#[must_use]
pub fn is_timer_wake(text: &str) -> bool {
    after_marker(text).is_some_and(|rest| rest.starts_with(" timer "))
}

fn after_marker(text: &str) -> Option<&str> {
    text.trim_start().trim_start_matches("▷ User:").trim_start().strip_prefix(TICK_MARKER)
}

/// Build the schedule a set request asks for, or `None` to clear it.
/// `adapter_id`/`model` drive the default interval.
pub fn schedule_from_request(
    req: &SessionKeepaliveRequest,
    adapter_id: Option<&str>,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Option<KeepaliveState>, String> {
    if !req.enabled {
        return Ok(None);
    }
    let interval_secs =
        req.interval_secs.unwrap_or_else(|| default_interval_secs(adapter_id, model));
    if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&interval_secs) {
        return Err(format!(
            "interval_secs must be between {MIN_INTERVAL_SECS} and {MAX_INTERVAL_SECS}"
        ));
    }
    let max_ticks = req.max_ticks.unwrap_or(DEFAULT_MAX_TICKS);
    Ok(Some(KeepaliveState {
        interval_secs,
        max_ticks,
        ticks_sent: 0,
        until: until_for(interval_secs, max_ticks, now),
    }))
}

fn until_for(interval_secs: u32, max_ticks: u32, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
    (max_ticks > 0)
        .then(|| from + Duration::seconds(i64::from(interval_secs) * i64::from(max_ticks)))
}

/// Why a session must not be ticked right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    NeedsInput,
    SoftLimitBlocked,
    Ended,
    MidTurn,
    Exhausted,
    UsageHigh,
}

/// The row signals the skip rules read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot<'a> {
    pub status: &'a str,
    pub tempo: Option<&'a str>,
    pub agent_state: Option<&'a str>,
    pub soft_limit_reason: Option<&'a str>,
    pub ended: bool,
    pub ticks_sent: u32,
    pub max_ticks: u32,
}

/// Pure skip rules, mirrored by the claim query's WHERE clause so a claimed
/// row is re-checked with the same logic before anything is sent.
#[must_use]
pub fn skip_reason(snap: &Snapshot<'_>) -> Option<Skip> {
    let keepalive_status = SessionRowStatus::parse(snap.status)
        .is_some_and(|s| SessionRowStatus::KEEPALIVE.contains(&s));
    if snap.ended || !keepalive_status {
        return Some(Skip::Ended);
    }
    if snap.soft_limit_reason.is_some() {
        return Some(Skip::SoftLimitBlocked);
    }
    if snap.tempo == Some("blocked") {
        return Some(Skip::NeedsInput);
    }
    if snap.tempo == Some("active") || matches!(snap.agent_state, Some("working" | "running")) {
        return Some(Skip::MidTurn);
    }
    if snap.max_ticks > 0 && snap.ticks_sent >= snap.max_ticks {
        return Some(Skip::Exhausted);
    }
    None
}

/// Whether any usage window of the account is past [`USAGE_CEILING_PCT`].
#[must_use]
pub fn usage_too_high(windows: &[UsageWindow]) -> bool {
    windows.iter().any(|w| w.utilization >= USAGE_CEILING_PCT)
}

/// Whether a due tick should fire, given the row and the usage of every
/// account bound to the session.
#[must_use]
pub fn decide(snap: &Snapshot<'_>, usage: &[Vec<UsageWindow>]) -> Option<Skip> {
    skip_reason(snap).or_else(|| usage.iter().any(|w| usage_too_high(w)).then_some(Skip::UsageHigh))
}

/// Stamp `metadata.keepalive = true` on the daemon's echo of a tick, in place.
/// Returns whether the payload was a tick.
pub fn stamp_tick(payload: &mut serde_json::Value) -> bool {
    let is_user_tick = payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
        && payload.get("text").and_then(serde_json::Value::as_str).is_some_and(is_tick);
    if is_user_tick && let Some(obj) = payload.as_object_mut() {
        let meta = obj.entry("metadata").or_insert_with(|| serde_json::json!({}));
        if let Some(m) = meta.as_object_mut() {
            m.insert("keepalive".to_owned(), serde_json::Value::Bool(true));
        }
    }
    is_user_tick
}

/// The text of a user message as Codex stores it: the raw item, without a role.
fn codex_user_text(payload: &serde_json::Value) -> Option<String> {
    if payload.get("type").and_then(serde_json::Value::as_str) != Some("userMessage") {
        return None;
    }
    let parts = payload.get("content").and_then(serde_json::Value::as_array);
    let texts = parts.into_iter().flatten().filter_map(|part| part.get("text")?.as_str());
    Some(texts.collect::<Vec<_>>().join("\n"))
}

/// Whether a message payload is a genuine human turn (resets `ticks_sent`).
#[must_use]
pub fn is_human_message(payload: &serde_json::Value) -> bool {
    if let Some(text) = codex_user_text(payload) {
        return !is_tick(&text);
    }
    payload.get("role").and_then(serde_json::Value::as_str) == Some("user")
        && !payload.get("text").and_then(serde_json::Value::as_str).is_some_and(is_tick)
}

/// SQL: the message `$2` of session `$1` is stored already. A Codex session sends
/// its whole history again after a daemon restart, partly without the turn ids by
/// which the insert would know it.
macro_rules! seen_before {
    () => {
        "EXISTS (SELECT 1 FROM stream_events e \
                  WHERE e.session_id = $1 AND e.event_type = 'message' \
                    AND e.content_hash = public.digest(($2::jsonb)::text, 'sha256'))"
    };
}

/// Called for every `message` event before it is persisted: stamps ticks and
/// resets the tick budget on human activity. A no-op with `automation` off.
pub async fn observe_message<S: SessionsContext>(
    state: &S,
    session_id: &str,
    payload: &mut serde_json::Value,
) {
    if !state.config().features.contains(Feature::Automation) {
        return;
    }
    if stamp_tick(payload) || !is_human_message(payload) {
        return;
    }
    let _ = sqlx::query(concat!(
        "UPDATE sessions SET keepalive_json = jsonb_set( \
             jsonb_set(keepalive_json, '{ticks_sent}', '0'::jsonb), \
             '{until}', \
             CASE WHEN (keepalive_json->>'max_ticks')::int > 0 \
                  THEN to_jsonb(now() + make_interval(secs => \
                       (keepalive_json->>'interval_secs')::int \
                       * (keepalive_json->>'max_ticks')::int)) \
                  ELSE 'null'::jsonb END) \
         WHERE id = $1 AND keepalive_json IS NOT NULL AND NOT ",
        seen_before!()
    ))
    .bind(session_id)
    .bind(&*payload)
    .execute(state.pool())
    .await
    .map_err(|e| tracing::warn!(%session_id, "keep-alive reset failed: {e}"));
    let _ = sqlx::query(concat!(
        "UPDATE session_timers SET timer_ticks = 0 \
         WHERE session_id = $1 AND timer_ticks > 0 AND NOT ",
        seen_before!()
    ))
    .bind(session_id)
    .bind(&*payload)
    .execute(state.pool())
    .await
    .map_err(|e| tracing::warn!(%session_id, "timer budget reset failed: {e}"));
}

/// Persist (or clear) a session's schedule. `Ok(None)` when the session does
/// not exist.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn apply<S: SessionsContext>(
    state: &S,
    session_id: &str,
    req: &SessionKeepaliveRequest,
) -> Result<Option<Result<Option<KeepaliveState>, String>>, sqlx::Error> {
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT adapter_id, model FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(state.pool())
            .await?;
    let Some((adapter_id, model)) = row else {
        return Ok(None);
    };
    let schedule =
        match schedule_from_request(req, adapter_id.as_deref(), model.as_deref(), Utc::now()) {
            Ok(s) => s,
            Err(e) => return Ok(Some(Err(e))),
        };
    let json = schedule.as_ref().map(serde_json::to_value).transpose().unwrap_or_default();
    sqlx::query("UPDATE sessions SET keepalive_json = $2, last_keepalive_at = NULL WHERE id = $1")
        .bind(session_id)
        .bind(json)
        .execute(state.pool())
        .await?;
    tracing::info!(%session_id, enabled = schedule.is_some(), "session keep-alive updated");
    Ok(Some(Ok(schedule)))
}

/// Claim every due tick in one statement. The inner predicate is the SQL twin
/// of [`skip_reason`]; the outer `last_keepalive_at` guard is what makes the
/// claim safe across replicas.
pub const CLAIM_SQL: &str = "WITH due AS ( \
        SELECT id FROM sessions \
        WHERE keepalive_json IS NOT NULL \
          AND status = ANY($2) \
          AND ended_at IS NULL \
          AND soft_limit_reason IS NULL \
          AND COALESCE(tempo, '') NOT IN ('blocked', 'active') \
          AND COALESCE(agent_state, '') NOT IN ('working', 'running') \
          AND (COALESCE((keepalive_json->>'max_ticks')::int, 0) = 0 \
               OR COALESCE((keepalive_json->>'ticks_sent')::int, 0) \
                  < (keepalive_json->>'max_ticks')::int) \
          AND GREATEST(COALESCE(last_keepalive_at, to_timestamp(0)), \
                       COALESCE(last_heartbeat, to_timestamp(0))) \
              < now() - make_interval(secs => (keepalive_json->>'interval_secs')::int) \
        ORDER BY last_keepalive_at NULLS FIRST \
        LIMIT $1 \
        FOR UPDATE SKIP LOCKED \
     ) \
     UPDATE sessions s \
     SET last_keepalive_at = now(), \
         keepalive_json = jsonb_set(s.keepalive_json, '{ticks_sent}', \
             to_jsonb(COALESCE((s.keepalive_json->>'ticks_sent')::int, 0) + 1)) \
     FROM due \
     WHERE s.id = due.id \
       AND (s.last_keepalive_at IS NULL \
            OR s.last_keepalive_at \
               < now() - make_interval(secs => (s.keepalive_json->>'interval_secs')::int)) \
     RETURNING s.id, s.status, s.tempo, s.agent_state, s.soft_limit_reason, \
               s.ended_at, s.keepalive_json";

#[derive(sqlx::FromRow)]
struct ClaimedRow {
    id: String,
    status: String,
    tempo: Option<String>,
    agent_state: Option<String>,
    soft_limit_reason: Option<String>,
    ended_at: Option<DateTime<Utc>>,
    keepalive_json: serde_json::Value,
}

/// One reaper-cadence sweep: claim the due ticks and timers and send each
/// through the same path as a human reply. A claimed tick that turns out
/// unsendable is simply deferred to the next interval.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    sweep_ticks(state).await;
    sweep_timers(state).await;
}

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_ticks<S: SessionsContext>(state: &S) {
    let rows: Vec<ClaimedRow> = match sqlx::query_as(CLAIM_SQL)
        .bind(BATCH)
        .bind(SessionRowStatus::names(SessionRowStatus::KEEPALIVE))
        .fetch_all(state.pool())
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("keep-alive claim query failed: {e}");
            return;
        }
    };
    let accounts: Vec<Vec<uuid::Uuid>> = futures_util::future::join_all(
        rows.iter().map(|row| state.resolve_session_accounts(&row.id)),
    )
    .await;
    let unique = unique_accounts(&accounts);
    let fetched = futures_util::future::join_all(unique.iter().map(|&account_id| async move {
        let windows = state
            .usage_for_soft_limit(account_id)
            .await
            .as_ref()
            .map(crate::soft_limit::normalize_usage_windows)
            .unwrap_or_default();
        (account_id, windows)
    }))
    .await;
    let usage_by_account: std::collections::HashMap<uuid::Uuid, Vec<UsageWindow>> =
        fetched.into_iter().collect();
    for (row, row_accounts) in rows.into_iter().zip(accounts) {
        let schedule: KeepaliveState = match serde_json::from_value(row.keepalive_json.clone()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(session_id = %row.id, "keep-alive schedule unreadable: {e}");
                continue;
            }
        };
        let snap = Snapshot {
            status: &row.status,
            tempo: row.tempo.as_deref(),
            agent_state: row.agent_state.as_deref(),
            soft_limit_reason: row.soft_limit_reason.as_deref(),
            ended: row.ended_at.is_some(),
            ticks_sent: schedule.ticks_sent.saturating_sub(1),
            max_ticks: schedule.max_ticks,
        };
        let usage: Vec<Vec<UsageWindow>> = row_accounts
            .iter()
            .map(|id| usage_by_account.get(id).cloned().unwrap_or_default())
            .collect();
        if let Some(reason) = decide(&snap, &usage) {
            tracing::info!(session_id = %row.id, ?reason, "keep-alive tick skipped");
            continue;
        }
        if being_replaced(state, &row.id).await {
            tracing::info!(session_id = %row.id, "keep-alive tick skipped: a follow-up starts");
            continue;
        }
        if matches!(crate::cold_gate::check(state.pool(), &row.id).await, Ok(Some(_))) {
            tracing::info!(session_id = %row.id, "keep-alive tick skipped: the cache is gone");
            continue;
        }
        if fire(state, &row.id, tick_prompt(Utc::now()), None).await.is_ok() {
            tracing::info!(session_id = %row.id, tick = schedule.ticks_sent, "keep-alive tick");
        }
    }
}

/// What reaches a session its follow-up is about to replace is lost to both.
async fn being_replaced<S: SessionsContext>(state: &S, session_id: &str) -> bool {
    crate::followup_op::in_progress(state.pool(), session_id).await.unwrap_or_else(|e| {
        tracing::warn!(%session_id, "follow-up lookup failed: {e}");
        false
    })
}

#[must_use]
pub fn unique_accounts(per_row: &[Vec<uuid::Uuid>]) -> Vec<uuid::Uuid> {
    let mut seen = std::collections::HashSet::new();
    per_row.iter().flatten().copied().filter(|id| seen.insert(*id)).collect()
}

/// `command_id` when the text may have to be sent again.
async fn fire<S: SessionsContext>(
    state: &S,
    session_id: &str,
    text: String,
    command_id: Option<uuid::Uuid>,
) -> Result<(), crate::bus::BusError> {
    let env = state.resume_env_for_session(session_id).await;
    let dispatch = crate::bus::dispatch(
        state,
        session_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: false,
            text,
            ask_picks: None,
            env,
            command_id,
            turn_id: None,
            prompt_id: None,
        },
    )
    .await;
    if let Err(err) = &dispatch {
        tracing::warn!(%session_id, %err, "keep-alive tick could not be dispatched");
    }
    dispatch
}

/// Arms the session's one pending timer, replacing an earlier one. `false`
/// when the timer budget is spent or the session does not exist.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn arm_timer(
    pool: &sqlx::PgPool,
    session_id: &str,
    at: DateTime<Utc>,
    prompt: &str,
) -> sqlx::Result<bool> {
    let armed: Option<String> = sqlx::query_scalar(
        "INSERT INTO session_timers (session_id, timer_at, timer_prompt) \
         SELECT $1, $2, $3 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
         ON CONFLICT (session_id) DO UPDATE \
         SET timer_at = EXCLUDED.timer_at, timer_prompt = EXCLUDED.timer_prompt, refusals = 0 \
         WHERE session_timers.timer_ticks < $4 \
         RETURNING session_id",
    )
    .bind(session_id)
    .bind(at)
    .bind(prompt)
    .bind(i32::try_from(DEFAULT_MAX_TICKS).unwrap_or(i32::MAX))
    .fetch_optional(pool)
    .await?;
    Ok(armed.is_some())
}

/// SQL: the latest turn activity in Claude's transcript closes the turn.
///
/// Claude writes `turn_duration` neither after an interruption nor when it dies or fails in a turn.
/// So the interruption counts too, and two minutes without any activity.
macro_rules! claude_turn_ended_sql {
    () => {
        "COALESCE((SELECT COALESCE(r.payload->>'annotation' = 'turn_duration', false) \
                OR COALESCE(r.payload->>'text' LIKE '[Request interrupted by user%', false) \
                OR r.created_at < now() - interval '2 minutes' \
            FROM stream_events r WHERE r.session_id = s.id \
              AND (r.event_type = 'tool_use' OR (r.event_type = 'message' \
                   AND (r.payload->>'role' IN ('user', 'assistant', 'assistant_thinking') \
                        OR r.payload->>'annotation' = 'turn_duration' \
                        OR r.payload->>'text' LIKE '[Request interrupted by user%'))) \
            ORDER BY r.id DESC LIMIT 1), false)"
    };
}

/// SQL: the turn of session `s` is over although `tempo` may still say `active`.
///
/// Either nothing was heard of it for longer than a tool of Claude may run: it died and nobody
/// reported that. Or its newest activity is an interruption: Claude reports no state after one in a
/// session's first turn. A message sent right after it has 20 seconds to show up.
macro_rules! turn_cut_off_sql {
    () => {
        "((COALESCE(s.last_heartbeat, s.registered_at) < now() - interval '10 minutes' \
           AND NOT EXISTS (SELECT 1 FROM stream_events r WHERE r.session_id = s.id \
                           AND r.created_at > now() - interval '10 minutes')) \
          OR COALESCE((SELECT r.payload->>'text' LIKE '[Request interrupted by user%' \
                AND r.created_at < now() - interval '20 seconds' \
              FROM stream_events r WHERE r.session_id = s.id \
                AND (r.event_type = 'tool_use' OR (r.event_type = 'message' \
                     AND (r.payload->>'role' IN ('user', 'assistant', 'assistant_thinking') \
                          OR r.payload->>'text' LIKE '[Request interrupted by user%'))) \
              ORDER BY r.id DESC LIMIT 1), false))"
    };
}

/// SQL: session `s` runs no turn and has no prompt open.
///
/// `working` and `blocked` can also be Claude's verdict on the task, read from
/// how the last reply ends. An idle sample alone can also fall between tools.
macro_rules! at_rest_sql {
    () => {
        concat!(
            "((COALESCE(s.tempo, '') <> 'active' OR ",
            $crate::keepalive::turn_cut_off_sql!(),
            ") \
          AND (s.tempo IS NOT NULL OR COALESCE(s.agent_state, '') NOT IN ('working', 'running')) \
          AND (s.adapter_id IS DISTINCT FROM 'claude-code' OR s.tempo IS DISTINCT FROM 'idle' \
               OR COALESCE(s.agent_state, '') NOT IN ('working', 'running') OR ",
            $crate::keepalive::claude_turn_ended_sql!(),
            ") \
          AND NOT EXISTS (SELECT 1 FROM open_prompts p WHERE p.session_id = s.id) \
          AND (COALESCE(s.tempo, '') <> 'blocked' \
               OR COALESCE((SELECT r.event_type = 'message' FROM stream_events r \
                   WHERE r.session_id = s.id AND (r.event_type = 'tool_use' \
                         OR (r.event_type = 'message' \
                             AND (r.payload->>'role' = 'assistant' \
                                  OR r.payload->>'type' = 'agentMessage'))) \
                   ORDER BY r.id DESC LIMIT 1), false)))"
        )
    };
}
pub(crate) use at_rest_sql;
pub(crate) use claude_turn_ended_sql;
pub(crate) use turn_cut_off_sql;

/// Waits only for a turn or an open prompt.
pub const TIMERS_DUE_SQL: &str = concat!(
    "SELECT t.session_id AS id, s.status, s.soft_limit_reason, s.ended_at, \
            t.timer_prompt AS prompt, t.timer_at AS due_at, t.timer_ticks, \
            CASE WHEN t.put_off_to = t.timer_at THEN t.first_due_at END AS first_due_at, \
            s.machine_uuid \
       FROM session_timers t JOIN sessions s ON s.id = t.session_id \
      WHERE t.timer_at <= now() AND t.timer_prompt IS NOT NULL \
        AND s.status = ANY($2) \
        AND s.ended_at IS NULL \
        AND s.soft_limit_reason IS NULL \
        AND ",
    at_rest_sql!(),
    " AND t.timer_ticks < $3 \
      ORDER BY t.timer_at \
      LIMIT $1"
);

const TIMER_USAGE_RETRY_SECS: i32 = 300;
/// A daemon that restarts is back within seconds.
const TIMER_AWAY_RETRY_SECS: i32 = 15;
/// Tries of one wake its daemon refuses, over about eight minutes.
pub const MAX_REFUSALS: i32 = 6;

/// A timer whose time has come. It stays set until its wake was sent, so a
/// server that stops in between loses nothing.
#[derive(Debug, sqlx::FromRow)]
pub struct DueTimer {
    pub id: String,
    status: String,
    soft_limit_reason: Option<String>,
    ended_at: Option<DateTime<Utc>>,
    pub prompt: String,
    pub due_at: DateTime<Utc>,
    pub timer_ticks: i32,
    /// When it was put off: the time it was set for.
    #[sqlx(default)]
    pub first_due_at: Option<DateTime<Utc>>,
    #[sqlx(default)]
    machine_uuid: Option<uuid::Uuid>,
}

impl DueTimer {
    /// Names this wake to the other servers and to the daemon, also once it was
    /// put off: whether the daemon has it already is not always known.
    #[must_use]
    pub fn wake_id(&self) -> uuid::Uuid {
        wake_id(&self.id, self.set_for())
    }

    fn set_for(&self) -> DateTime<Utc> {
        self.first_due_at.unwrap_or(self.due_at)
    }
}

fn wake_id(session_id: &str, set_for: DateTime<Utc>) -> uuid::Uuid {
    let what = format!("timer:{}", set_for.timestamp_micros());
    crate::turn_dedupe::repeatable_id(session_id, &what)
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn due_timers(pool: &sqlx::PgPool) -> sqlx::Result<Vec<DueTimer>> {
    sqlx::query_as(TIMERS_DUE_SQL)
        .bind(BATCH)
        .bind(SessionRowStatus::names(SessionRowStatus::KEEPALIVE))
        .bind(i32::try_from(DEFAULT_MAX_TICKS).unwrap_or(i32::MAX))
        .fetch_all(pool)
        .await
}

/// The right to send a wake, which lapses with [`crate::turn_dedupe::IN_FLIGHT_TTL`].
struct Taken {
    token: uuid::Uuid,
    /// Before anything was sent.
    since: DateTime<Utc>,
}

/// `None` when another server sends it or has sent it, or when the session set
/// another time.
async fn take(pool: &sqlx::PgPool, timer: &DueTimer) -> sqlx::Result<Option<Taken>> {
    use crate::turn_dedupe::Claim;
    let wake = timer.wake_id();
    let token = match crate::turn_dedupe::claim_for(pool, &timer.id, wake, wake).await? {
        Claim::Granted { token } => token,
        Claim::InFlight => return Ok(None),
        // Another server sent it while this one put the timer off.
        Claim::AlreadyDispatched { .. } => {
            sqlx::query(
                "UPDATE session_timers SET timer_at = NULL, timer_prompt = NULL \
                 WHERE session_id = $1 AND timer_at = $2",
            )
            .bind(&timer.id)
            .bind(timer.due_at)
            .execute(pool)
            .await?;
            return Ok(None);
        }
    };
    let since: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT clock_timestamp() FROM session_timers WHERE session_id = $1 AND timer_at = $2",
    )
    .bind(&timer.id)
    .bind(timer.due_at)
    .fetch_optional(pool)
    .await?;
    Ok(since.map(|since| Taken { token, since }))
}

/// The wake is out of the server's hands: it counts, and a timer the session
/// has set since stays.
///
/// `woken`: its turn starts in a moment. Until then the session must not look
/// silent or done, or a sweep archives it.
async fn settle(
    pool: &sqlx::PgPool,
    timer: &DueTimer,
    taken: &Taken,
    woken: bool,
) -> sqlx::Result<()> {
    let wake = timer.wake_id();
    let mut tx = pool.begin().await?;
    let confirmed =
        crate::turn_dedupe::confirm(&mut *tx, &timer.id, wake, taken.token, wake).await? > 0;
    // The refusal is back already, and has dropped the claim.
    let refused = woken && !confirmed;
    if woken && !refused {
        sqlx::query(
            "UPDATE sessions SET last_heartbeat = now(), \
                 metadata = CASE WHEN metadata->>'auto_archive' = 'true' \
                                 THEN metadata || jsonb_build_object('auto_archive_woken_at', \
                                                                     $2::timestamptz) \
                                 ELSE metadata END \
             WHERE id = $1",
        )
        .bind(&timer.id)
        .bind(taken.since)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE session_timers \
         SET timer_ticks = timer_ticks \
                 + CASE WHEN sent_wake = $3 THEN 0 ELSE 1 END, \
             timer_at = NULLIF(timer_at, $2), \
             timer_prompt = CASE WHEN timer_at = $2 THEN NULL ELSE timer_prompt END, \
             first_due_at = CASE WHEN timer_at = $2 THEN $5 ELSE first_due_at END, \
             put_off_to = CASE WHEN timer_at = $2 THEN NULL ELSE put_off_to END, \
             sent_wake = $3, sent_prompt = $4 \
         WHERE session_id = $1",
    )
    .bind(&timer.id)
    .bind(timer.due_at)
    .bind(woken.then_some(wake))
    .bind(woken.then_some(timer.prompt.as_str()))
    .bind(timer.set_for())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if refused {
        try_again(pool, None, wake).await?;
    }
    Ok(())
}

/// `false` when the database did not take it.
async fn put_off(pool: &sqlx::PgPool, timer: &DueTimer, secs: i32) -> bool {
    let put_off = sqlx::query(
        "UPDATE session_timers \
         SET timer_at = now() + make_interval(secs => $3), \
             put_off_to = now() + make_interval(secs => $3), \
             first_due_at = CASE WHEN put_off_to = timer_at THEN first_due_at ELSE timer_at END \
         WHERE session_id = $1 AND timer_at = $2",
    )
    .bind(&timer.id)
    .bind(timer.due_at)
    .bind(secs)
    .execute(pool)
    .await;
    if let Err(e) = &put_off {
        tracing::warn!(session_id = %timer.id, "putting a timer off failed: {e}");
    }
    put_off.is_ok()
}

/// The daemon of `machine_id` refused `command_id`. `true` when that was a wake.
pub async fn wake_refused(
    pool: &sqlx::PgPool,
    machine_id: uuid::Uuid,
    command_id: uuid::Uuid,
) -> sqlx::Result<bool> {
    try_again(pool, Some(machine_id), command_id).await
}

/// How long a daemon may take to say that a wake arrived.
const UNHEARD_SECS: i32 = 120;

/// The daemon of `machine_id` has given `command_id` to its agent. A wake among
/// them is not sent again.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn wake_arrived(
    pool: &sqlx::PgPool,
    machine_id: uuid::Uuid,
    command_id: uuid::Uuid,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE session_timers t SET first_due_at = NULL FROM sessions s \
         WHERE s.id = t.session_id AND s.machine_uuid = $1 AND t.sent_wake = $2 \
           AND t.timer_at IS NULL",
    )
    .bind(machine_id)
    .bind(command_id)
    .execute(pool)
    .await
    .map(drop)
}

/// Sets the timer of a wake again that went into a connection already dead.
///
/// Nothing says that it arrived, neither its daemon nor the transcript. It keeps
/// its id, by which a daemon that has it after all gives it to the agent once,
/// so daemons from before they kept such a ledger are left out: `session_purge`
/// came after it. The timer waits for the machine like any other.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn rearm_lost(pool: &sqlx::PgPool) -> sqlx::Result<u64> {
    let unheard: Vec<(String, uuid::Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT t.session_id, t.sent_wake, t.first_due_at \
           FROM session_timers t \
           JOIN dispatched_turns d ON d.session_id = t.session_id AND d.turn_id = t.sent_wake \
           JOIN sessions s ON s.id = t.session_id \
           JOIN machines m ON m.id = s.machine_uuid \
          WHERE t.timer_at IS NULL AND t.first_due_at IS NOT NULL AND t.sent_prompt IS NOT NULL \
            AND d.claimed_at < now() - make_interval(secs => $1) \
            AND m.session_purge \
            AND s.status <> 'archived' \
            AND (s.ended_at IS NULL OR s.end_reason IN ('daemon_lost', 'machine_offline')) \
            AND NOT EXISTS (SELECT 1 FROM stream_events e \
                             WHERE e.session_id = t.session_id AND e.event_type = 'message' \
                               AND e.created_at > d.claimed_at - interval '10 seconds' \
                               AND e.payload->'metadata'->>'keepalive' = 'true')",
    )
    .bind(f64::from(UNHEARD_SECS))
    .fetch_all(pool)
    .await?;
    let mut set = 0;
    for (session_id, wake, set_for) in unheard {
        // The time belongs to another timer.
        if wake_id(&session_id, set_for) != wake {
            continue;
        }
        let mut tx = pool.begin().await?;
        let again = sqlx::query(
            "UPDATE session_timers \
             SET timer_at = now(), put_off_to = now(), timer_prompt = sent_prompt, \
                 timer_ticks = GREATEST(timer_ticks - 1, 0), sent_wake = NULL, sent_prompt = NULL \
             WHERE session_id = $1 AND sent_wake = $2 AND timer_at IS NULL \
               AND first_due_at IS NOT NULL",
        )
        .bind(&session_id)
        .bind(wake)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if again == 0 {
            continue;
        }
        sqlx::query("DELETE FROM dispatched_turns WHERE session_id = $1 AND turn_id = $2")
            .bind(&session_id)
            .bind(wake)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::warn!(%session_id, %wake, "a wake was never heard of, its timer is set again");
        set += again;
    }
    Ok(set)
}

/// Sets the timer of a refused wake again, a little later each time, unless the
/// session has set another since; after [`MAX_REFUSALS`] the session says that
/// the wake never came. A refused try is none of the session's own wakes, and an
/// archived or ended session is not woken once somebody opens it again.
async fn try_again(
    pool: &sqlx::PgPool,
    machine_id: Option<uuid::Uuid>,
    wake: uuid::Uuid,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let refused: Option<(String, bool, Option<String>)> = sqlx::query_as(
        "WITH refused AS ( \
             SELECT t.session_id, t.sent_prompt, t.refusals + 1 AS refusals \
               FROM session_timers t JOIN sessions s ON s.id = t.session_id \
              WHERE t.sent_wake = $1 AND ($2::uuid IS NULL OR s.machine_uuid = $2) \
                AND s.ended_at IS NULL AND s.status <> 'archived' \
              FOR UPDATE OF t) \
         UPDATE session_timers t \
         SET timer_at = CASE WHEN t.timer_at IS NOT NULL THEN t.timer_at \
                             WHEN r.refusals < $3 \
                             THEN now() + make_interval(secs => $4 * (2 ^ (r.refusals - 1))) END, \
             timer_prompt = CASE WHEN t.timer_at IS NOT NULL THEN t.timer_prompt \
                                 WHEN r.refusals < $3 THEN r.sent_prompt END, \
             timer_ticks = GREATEST(t.timer_ticks - 1, 0), \
             refusals = CASE WHEN r.refusals < $3 THEN r.refusals ELSE 0 END, \
             sent_wake = NULL, sent_prompt = NULL \
         FROM refused r WHERE t.session_id = r.session_id \
         RETURNING t.session_id, t.timer_at IS NULL, r.sent_prompt",
    )
    .bind(wake)
    .bind(machine_id)
    .bind(MAX_REFUSALS)
    .bind(f64::from(TIMER_AWAY_RETRY_SECS))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((session_id, true, prompt)) = &refused {
        let prompt: String = prompt.as_deref().unwrap_or_default().chars().take(200).collect();
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
        )
        .bind(session_id)
        .bind(serde_json::json!({
            "role": "system_marker",
            "text": format!(
                "a wake this session had set did not come: its machine refused it \
                 {MAX_REFUSALS} times. It said: {prompt}"
            ),
            "audit_id": wake.to_string(),
        }))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(refused.is_some())
}

async fn usage_of<S: SessionsContext>(state: &S, session_id: &str) -> Vec<Vec<UsageWindow>> {
    let accounts = state.resolve_session_accounts(session_id).await;
    futures_util::future::join_all(accounts.into_iter().map(|account_id| async move {
        state
            .usage_for_soft_limit(account_id)
            .await
            .as_ref()
            .map(crate::soft_limit::normalize_usage_windows)
            .unwrap_or_default()
    }))
    .await
}

#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_timers<S: SessionsContext>(state: &S) {
    if let Err(e) = rearm_lost(state.pool()).await {
        tracing::warn!("looking for lost wakes failed: {e}");
    }
    let timers = match due_timers(state.pool()).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("due timers query failed: {e}");
            return;
        }
    };
    // Together: a dead connection takes the whole wait.
    let away = futures_util::future::join_all(timers.iter().map(|timer| away(state, timer))).await;
    for (timer, away) in timers.iter().zip(away) {
        if away {
            put_off(state.pool(), timer, TIMER_AWAY_RETRY_SECS).await;
        } else {
            send_timer(state, timer).await;
        }
    }
}

/// Nobody takes a wake for this session now. A connection that died counts as open for
/// another minute, and a wake sent into it is only missed two minutes later.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %timer.id))]
async fn away<S: SessionsContext>(state: &S, timer: &DueTimer) -> bool {
    use crate::bus::{BusError, PATIENT_ANSWER_TIMEOUT};
    let Some(machine) = timer.machine_uuid else { return false };
    let answered =
        state.bus().daemon_answers(machine, Some(&timer.id), PATIENT_ANSWER_TIMEOUT).await;
    matches!(answered, Err(BusError::NoDaemon(_) | BusError::Closed | BusError::Timeout))
}

/// Wakes the session of a due timer; one that cannot be sent now stays set.
pub async fn send_timer<S: SessionsContext>(state: &S, timer: &DueTimer) {
    let pool = state.pool();
    if being_replaced(state, &timer.id).await {
        put_off(pool, timer, TIMER_AWAY_RETRY_SECS).await;
        return;
    }
    let snap = Snapshot {
        status: &timer.status,
        // The query found no turn and no prompt open, whatever the state still says.
        tempo: None,
        agent_state: None,
        soft_limit_reason: timer.soft_limit_reason.as_deref(),
        ended: timer.ended_at.is_some(),
        ticks_sent: u32::try_from(timer.timer_ticks).unwrap_or(0),
        max_ticks: DEFAULT_MAX_TICKS,
    };
    if let Some(reason) = decide(&snap, &usage_of(state, &timer.id).await) {
        tracing::info!(session_id = %timer.id, ?reason, "timer put off");
        put_off(pool, timer, TIMER_USAGE_RETRY_SECS).await;
        return;
    }
    let sent = match take(pool, timer).await {
        Ok(Some(taken)) => send_taken(state, timer, &taken).await,
        Ok(None) => Ok(()),
        Err(e) => Err(e),
    };
    if let Err(e) = sent {
        tracing::warn!(session_id = %timer.id, "timer not settled, it is sent again: {e}");
    }
}

async fn send_taken<S: SessionsContext>(
    state: &S,
    timer: &DueTimer,
    taken: &Taken,
) -> sqlx::Result<()> {
    let text = timer_prompt(Utc::now(), &timer.prompt);
    let wake =
        Incoming { target: &timer.id, sender: None, source: "timer", text: &text, ask: true };
    if crate::cold_hold::hold_or_deliver(state, &wake).await.is_some() {
        return settle(state.pool(), timer, taken, false).await;
    }
    crate::lending::others_speak(state.bus(), &timer.id, Some(timer.wake_id()));
    match fire(state, &timer.id, text, Some(timer.wake_id())).await {
        Ok(()) => settle(state.pool(), timer, taken, true).await,
        // The daemon may have it: the next try goes out under the same id.
        Err(crate::bus::BusError::Unanswered) => Ok(()),
        Err(_) => {
            let pool = state.pool();
            // Still due, its claim must stand: without one, a server that sent the same
            // wake would take the missing claim for a refusal.
            if !put_off(pool, timer, TIMER_AWAY_RETRY_SECS).await {
                return Ok(());
            }
            crate::turn_dedupe::release(pool, &timer.id, timer.wake_id(), taken.token)
                .await
                .map(drop)
        }
    }
}

#[cfg(test)]
mod tests {
    use cctui_proto::api::SessionKeepaliveRequest;
    use chrono::{TimeZone, Utc};

    use super::{
        CLAIM_SQL, DEFAULT_MAX_TICKS, MIN_INTERVAL_SECS, Skip, Snapshot, TIMERS_DUE_SQL,
        cache_ttl_secs, decide, default_interval_secs, is_human_message, is_tick, is_timer_wake,
        schedule_from_request, skip_reason, stamp_tick, tick_prompt, timer_prompt, unique_accounts,
        usage_too_high,
    };
    use crate::soft_limit::UsageWindow;

    fn idle() -> Snapshot<'static> {
        Snapshot {
            status: "active",
            tempo: Some("idle"),
            agent_state: Some("idle"),
            soft_limit_reason: None,
            ended: false,
            ticks_sent: 0,
            max_ticks: DEFAULT_MAX_TICKS,
        }
    }

    fn window(utilization: f64) -> UsageWindow {
        UsageWindow {
            key: "session".into(),
            kind: "percent".into(),
            label: "5h".into(),
            utilization,
            amount_usd: None,
            resets_at: None,
            window_seconds: None,
            model_id: None,
            model_display_name: None,
        }
    }

    #[test]
    fn accounts_shared_by_sessions_are_fetched_once() {
        let a = uuid::Uuid::from_u128(1);
        let b = uuid::Uuid::from_u128(2);
        assert_eq!(unique_accounts(&[vec![a], vec![a, b], vec![], vec![b, a]]), vec![a, b]);
    }

    #[test]
    fn an_idle_live_session_is_ticked() {
        assert_eq!(skip_reason(&idle()), None);
        assert_eq!(decide(&idle(), &[vec![window(10.0)]]), None);
    }

    #[test]
    fn needs_input_blocked_ended_and_mid_turn_are_skipped() {
        assert_eq!(
            skip_reason(&Snapshot { tempo: Some("blocked"), ..idle() }),
            Some(Skip::NeedsInput)
        );
        assert_eq!(
            skip_reason(&Snapshot { soft_limit_reason: Some("weekly_all"), ..idle() }),
            Some(Skip::SoftLimitBlocked)
        );
        assert_eq!(skip_reason(&Snapshot { ended: true, ..idle() }), Some(Skip::Ended));
        assert_eq!(skip_reason(&Snapshot { status: "archived", ..idle() }), Some(Skip::Ended));
        assert_eq!(skip_reason(&Snapshot { status: "draft", ..idle() }), Some(Skip::Ended));
        assert_eq!(skip_reason(&Snapshot { tempo: Some("active"), ..idle() }), Some(Skip::MidTurn));
        assert_eq!(
            skip_reason(&Snapshot { agent_state: Some("working"), ..idle() }),
            Some(Skip::MidTurn)
        );
        assert_eq!(
            skip_reason(&Snapshot { agent_state: Some("running"), ..idle() }),
            Some(Skip::MidTurn)
        );
    }

    #[test]
    fn hibernated_sessions_are_still_ticked_so_a_reply_can_resume_them() {
        assert_eq!(skip_reason(&Snapshot { tempo: Some("hibernated"), ..idle() }), None);
    }

    #[test]
    fn the_tick_budget_stops_the_schedule_unless_indefinite() {
        assert_eq!(skip_reason(&Snapshot { ticks_sent: 5, ..idle() }), None);
        assert_eq!(skip_reason(&Snapshot { ticks_sent: 6, ..idle() }), Some(Skip::Exhausted));
        assert_eq!(skip_reason(&Snapshot { ticks_sent: 60, max_ticks: 0, ..idle() }), None);
    }

    #[test]
    fn any_window_over_ninety_percent_blocks_the_tick() {
        assert!(!usage_too_high(&[window(10.0), window(89.9)]));
        assert!(usage_too_high(&[window(10.0), window(90.0)]));
        assert_eq!(
            decide(&idle(), &[vec![window(5.0)], vec![window(95.0)]]),
            Some(Skip::UsageHigh)
        );
        assert_eq!(decide(&idle(), &[]), None);
        assert_eq!(
            decide(&Snapshot { ended: true, ..idle() }, &[vec![window(95.0)]]),
            Some(Skip::Ended)
        );
    }

    #[test]
    fn default_interval_is_the_provider_ttl_minus_two_minutes() {
        assert_eq!(cache_ttl_secs(Some("claude-code"), None), 3600);
        assert_eq!(default_interval_secs(Some("claude-code"), Some("claude-opus-5")), 3480);
        assert_eq!(default_interval_secs(Some("codex"), Some("gpt-5.6-codex")), 1680);
        assert_eq!(default_interval_secs(Some("codex"), Some("gpt-6")), 1680);
        assert_eq!(default_interval_secs(Some("codex"), Some("gpt-5.5")), 180);
        assert_eq!(default_interval_secs(Some("codex"), None), 180);
        assert_eq!(default_interval_secs(None, None), 180);
        assert!(default_interval_secs(None, None) >= MIN_INTERVAL_SECS);
    }

    #[test]
    fn a_set_request_fills_defaults_and_validates_the_interval() {
        let now = Utc.with_ymd_and_hms(2026, 9, 24, 12, 0, 0).unwrap();
        let req = SessionKeepaliveRequest { enabled: true, interval_secs: None, max_ticks: None };
        let s = schedule_from_request(&req, Some("claude-code"), None, now).unwrap().unwrap();
        assert_eq!((s.interval_secs, s.max_ticks, s.ticks_sent), (3480, 6, 0));
        assert_eq!(s.until, Some(now + chrono::Duration::seconds(3480 * 6)));

        let indefinite =
            SessionKeepaliveRequest { enabled: true, interval_secs: Some(600), max_ticks: Some(0) };
        let s = schedule_from_request(&indefinite, None, None, now).unwrap().unwrap();
        assert_eq!(s.until, None);

        let off =
            SessionKeepaliveRequest { enabled: false, interval_secs: Some(600), max_ticks: None };
        assert_eq!(schedule_from_request(&off, None, None, now).unwrap(), None);

        let too_short =
            SessionKeepaliveRequest { enabled: true, interval_secs: Some(30), max_ticks: None };
        assert!(schedule_from_request(&too_short, None, None, now).is_err());
    }

    #[test]
    fn ticks_are_recognised_and_stamped_and_human_messages_are_not() {
        let now = Utc.with_ymd_and_hms(2026, 9, 24, 12, 0, 0).unwrap();
        let text = tick_prompt(now);
        assert!(is_tick(&text));
        assert!(is_tick(&format!("▷ User: {text}")));
        assert!(!is_tick("continue"));

        let mut tick = serde_json::json!({"role": "user", "text": text});
        assert!(stamp_tick(&mut tick));
        assert_eq!(tick["metadata"]["keepalive"], serde_json::json!(true));
        assert!(!is_human_message(&tick));

        let mut human = serde_json::json!({"role": "user", "text": "please continue"});
        assert!(!stamp_tick(&mut human));
        assert!(human.get("metadata").is_none());
        assert!(is_human_message(&human));

        let mut assistant = serde_json::json!({"role": "assistant", "text": text});
        assert!(!stamp_tick(&mut assistant));
        assert!(!is_human_message(&assistant));
    }

    #[test]
    fn a_timer_wake_is_a_stamped_tick_that_never_resets_the_budget() {
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 9, 0, 0).unwrap();
        let text = timer_prompt(now, "check the CI run");
        assert_eq!(text, "[cctui keep-alive timer 2026-11-16T09:00:00Z] check the CI run");
        assert!(is_timer_wake(&text) && !is_timer_wake(&tick_prompt(now)));
        let mut payload = serde_json::json!({ "role": "user", "text": text });
        assert!(stamp_tick(&mut payload));
        assert!(!is_human_message(&payload));
    }

    /// A session with a timer that is due.
    async fn with_timer(name: &str) -> Option<(sqlx::PgPool, uuid::Uuid, super::DueTimer)> {
        use cctui_server_kernel::test_support::{db_url, seed_session};
        let pool = sqlx::PgPool::connect(&db_url(name)?).await.unwrap();
        let (user, id) = seed_session(&pool, name).await;
        let due_at = Utc::now() - chrono::Duration::seconds(1);
        super::arm_timer(&pool, &id, due_at, "look again").await.unwrap();
        let timer = read(&pool, &id).await;
        Some((pool, user, timer))
    }

    async fn read(pool: &sqlx::PgPool, id: &str) -> super::DueTimer {
        sqlx::query_as(
            "SELECT s.id, s.status, s.tempo, s.soft_limit_reason, s.ended_at, \
                    t.timer_prompt AS prompt, t.timer_at AS due_at, t.timer_ticks, \
                    CASE WHEN t.put_off_to = t.timer_at THEN t.first_due_at END AS first_due_at \
             FROM sessions s JOIN session_timers t ON t.session_id = s.id WHERE s.id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn stored(pool: &sqlx::PgPool, id: &str) -> (Option<String>, Option<bool>, i32) {
        sqlx::query_as(
            "SELECT timer_prompt, timer_at > now(), timer_ticks FROM session_timers \
             WHERE session_id = $1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn remove(pool: &sqlx::PgPool, user: uuid::Uuid) {
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(user).execute(pool).await.unwrap();
        }
    }

    /// The first server hangs until its claim has run out, and a second takes over.
    async fn taken_twice(
        pool: &sqlx::PgPool,
        timer: &super::DueTimer,
    ) -> (super::Taken, super::Taken) {
        let first = super::take(pool, timer).await.unwrap().expect("nobody else sends it");
        sqlx::query(
            "UPDATE dispatched_turns SET claimed_at = now() - interval '1 minute' \
             WHERE session_id = $1",
        )
        .bind(&timer.id)
        .execute(pool)
        .await
        .unwrap();
        let second = super::take(pool, timer).await.unwrap().expect("the claim has run out");
        (first, second)
    }

    /// The refusal is back before the server has noted the wake as sent.
    #[tokio::test]
    async fn a_wake_refused_at_once_is_tried_later_and_not_counted() {
        let Some((pool, user, timer)) = with_timer("keepalive_refused_at_once").await else {
            return;
        };
        let taken = super::take(&pool, &timer).await.unwrap().expect("nobody else sends it");
        let machine: uuid::Uuid =
            sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
                .bind(&timer.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        crate::turn_dedupe::release_command(&pool, machine, timer.wake_id()).await.unwrap();
        super::settle(&pool, &timer, &taken, true).await.unwrap();
        let (prompt, later, ticks) = stored(&pool, &timer.id).await;
        assert_eq!((prompt.as_deref(), later, ticks), (Some("look again"), Some(true), 0));
        remove(&pool, user).await;
    }

    #[tokio::test]
    async fn a_wake_two_servers_sent_is_not_taken_for_a_refused_one() {
        let Some((pool, user, timer)) = with_timer("keepalive_sent_by_two").await else { return };
        let (first, second) = taken_twice(&pool, &timer).await;
        super::settle(&pool, &timer, &second, true).await.unwrap();
        super::settle(&pool, &timer, &first, true).await.unwrap();
        assert_eq!(stored(&pool, &timer.id).await, (None, None, 1), "gone, and counted once");
        remove(&pool, user).await;
    }

    /// The daemon has the wake from the first server and knows it by its id.
    #[tokio::test]
    async fn a_wake_one_server_sent_and_the_other_put_off_goes_out_under_the_same_id() {
        let Some((pool, user, timer)) = with_timer("keepalive_sent_and_put_off").await else {
            return;
        };
        let (first, second) = taken_twice(&pool, &timer).await;
        let wake = timer.wake_id();
        assert!(super::put_off(&pool, &timer, 15).await);
        crate::turn_dedupe::release(&pool, &timer.id, wake, second.token).await.unwrap();
        super::settle(&pool, &timer, &first, true).await.unwrap();
        assert_eq!(read(&pool, &timer.id).await.wake_id(), wake);
        remove(&pool, user).await;
    }

    #[test]
    fn a_codex_user_item_is_human_unless_it_is_a_tick() {
        let now = Utc.with_ymd_and_hms(2026, 11, 16, 9, 0, 0).unwrap();
        let item = |kind: &str, text: &str| {
            let part = serde_json::json!({ "type": "text", "text": text });
            serde_json::json!({ "type": kind, "content": [part] })
        };
        assert!(is_human_message(&item("userMessage", "please continue")));
        assert!(!is_human_message(&item("userMessage", &tick_prompt(now))));
        assert!(!is_human_message(&item("userMessage", &timer_prompt(now, "check the CI run"))));
        assert!(!is_human_message(&item("reasoning", "please continue")));
        assert!(!is_human_message(&serde_json::json!({ "type": "agentMessage", "text": "ok" })));
    }

    #[test]
    fn due_timers_share_the_skip_rules() {
        for guard in [
            "s.status = ANY($2)",
            "s.ended_at IS NULL",
            "s.soft_limit_reason IS NULL",
            "COALESCE(s.tempo, '') <> 'active'",
            "NOT EXISTS (SELECT 1 FROM open_prompts p WHERE p.session_id = s.id)",
            "t.timer_ticks < $3",
            "t.timer_at <= now()",
        ] {
            assert!(TIMERS_DUE_SQL.contains(guard), "the timer query lost the `{guard}` guard");
        }
    }

    #[test]
    fn the_claim_is_guarded_by_last_keepalive_at_on_the_update_itself() {
        assert!(CLAIM_SQL.contains("FOR UPDATE SKIP LOCKED"));
        assert!(CLAIM_SQL.contains(
            "AND (s.last_keepalive_at IS NULL OR s.last_keepalive_at < now() - make_interval"
        ));
        assert!(CLAIM_SQL.contains("RETURNING s.id"));
        for guard in [
            "status = ANY($2)",
            "ended_at IS NULL",
            "soft_limit_reason IS NULL",
            "COALESCE(tempo, '') NOT IN ('blocked', 'active')",
            "COALESCE(agent_state, '') NOT IN ('working', 'running')",
        ] {
            assert!(CLAIM_SQL.contains(guard), "claim query lost the `{guard}` guard");
        }
    }
}
