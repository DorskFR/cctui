//! An app of a person's computer, lent to one session of theirs: who gives it, who
//! takes it back, and how the person's own words reach the app past the session.
//!
//! What a plugin's form says decides nothing here but the app's names. Only a
//! person gives it, to a session of their own on a machine where the app runs with
//! that person's key. Their messages to that session count as their words when
//! they typed or said all of them; those of other sessions, schedules and programs
//! never come through here.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_proto::api::LentApp;
use cctui_proto::injected::{InjectedKind, split_injected};
use cctui_server_kernel::bus::{Bus, VoiceEvent};
use cctui_server_kernel::lending::{ASKS, At, Change, Loan, News, SILENT, Ticket, Words, words};
use cctui_server_kernel::step_up::{in_browser, is_browser_sign_in};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use crate::auth::{AuthContext, KeyKind};
use crate::context::SessionsContext;
use crate::error::AppError;

/// To a person's key that lies in a file.
pub const NOT_THERE: &str = "this hands over a computer: sign in to cctui in the browser with your passkey \
     and do it there. A key alone is not enough";
/// To the same key, about a plugin whose code runs in the person's page.
pub const PAGE_CODE: &str = "this plugin runs code in your page, and an app on a computer can be lent here: \
     sign in to cctui in the browser with your passkey and do it there. A key alone is not enough";
const SHARED: &str = "another Codex session is open on this computer, and all of them run in one \
     process: an app can't tell them apart. Archive the others first, or use a Claude Code session";
const NOT_YOURS: &str = "an app can be lent only to a session of your own";

/// An app that can be lent on this server: the plugin that stands for it is
/// installed and switched on for everybody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lendable {
    /// The plugin's id.
    pub app: String,
    pub name: String,
    /// Its name as speech models write it.
    pub heard: Vec<String>,
}

/// Off unless the person's own switch of the plugin is `true`.
pub(crate) fn on_in(settings: Option<&Value>, app: &str) -> bool {
    settings.and_then(|s| s.get("plugins")?.get("enabled")?.get(app)?.as_bool()) == Some(true)
}

/// The apps `user_id` has switched on. Settings that can't be read leave all of them off.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn on_for<S: SessionsContext>(state: &S, user_id: Uuid) -> Vec<Lendable> {
    let mut apps = state.lendable();
    if apps.is_empty() {
        return apps;
    }
    match cctui_server_kernel::store::settings::user_settings(state.pool(), user_id).await {
        Ok(settings) => apps.retain(|a| on_in(settings.as_ref(), &a.app)),
        Err(e) => {
            tracing::warn!(%e, "lending: the settings can't be read, so it stays off");
            apps.clear();
        }
    }
    apps
}

async fn is_on<S: SessionsContext>(state: &S, user_id: Uuid, app: &str) -> bool {
    on_for(state, user_id).await.iter().any(|a| a.app == app)
}

/// The switches of apps that can be lent and differ between two copies of a
/// person's settings.
#[must_use]
pub fn switched_between(
    apps: &[Lendable],
    before: Option<&Value>,
    after: Option<&Value>,
) -> Vec<String> {
    let differs = |a: &&Lendable| on_in(before, &a.app) != on_in(after, &a.app);
    apps.iter().filter(differs).map(|a| a.app.clone()).collect()
}

/// A person has switched `app` on or off. Off ends what they have lent, at once.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id, plugin_id = %app))]
pub async fn switched<S: SessionsContext>(state: &S, user_id: Uuid, app: &str, on: bool) {
    let bus = state.bus();
    if !on {
        let ended = end_all(bus, app, |l| l.user_id == user_id);
        forget_kept(state.pool(), app, Some(user_id), ended).await;
    }
    let of = bus.lending().of(user_id);
    of.into_iter().filter(|c| c.at.app == app).for_each(|c| bus.publish_server(c.told()));
}

/// An admin has installed, removed or switched the plugin of `app`.
pub fn plugin_changed<S: SessionsContext>(state: &S, app: &str) {
    if !state.lendable().iter().any(|a| a.app == app) {
        let ended = end_all(state.bus(), app, |_| true);
        let (pool, app) = (state.pool().clone(), app.to_owned());
        tokio::spawn(async move { forget_kept(&pool, &app, None, ended).await });
    }
}

/// Of loans ended all at once: a server that starts anew must not go on with one.
/// `ended` may have no row yet, when its app hears of it just now.
#[tracing::instrument(target = "otel", skip_all, fields(plugin_id = %app))]
async fn forget_kept(pool: &PgPool, app: &str, user_id: Option<Uuid>, ended: Vec<Uuid>) {
    let forgotten = sqlx::query(
        "WITH gone AS (DELETE FROM open_loans \
              WHERE app = $1 AND ($2::uuid IS NULL OR user_id = $2) RETURNING loan) \
         INSERT INTO ended_loans (loan) \
         SELECT loan FROM gone UNION SELECT unnest($3::uuid[]) ON CONFLICT DO NOTHING",
    )
    .bind(app)
    .bind(user_id)
    .bind(ended)
    .execute(pool)
    .await;
    if let Err(e) = forgotten {
        tracing::error!(app, %e, "lending: the end of loans is not written down");
    }
}

fn end_all(bus: &Bus, app: &str, which: impl Fn(&Loan) -> bool) -> Vec<Uuid> {
    let of = bus.lending().of_app(app).into_iter().filter(|(_, l)| which(l));
    of.map(|(at, loan)| {
        tell(bus, News::Over { at, loan: loan.id });
        loan.id
    })
    .collect()
}

fn tell(bus: &Bus, news: News) {
    bus.publish_voice(VoiceEvent::Lending(Box::new(news)));
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn places<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Json<Vec<LentApp>> {
    let on = on_for(&state, ctx.user_id).await;
    let mut of = state.bus().lending().of(ctx.user_id);
    of.retain(|c| on.iter().any(|a| a.app == c.at.app));
    let silent = silent(state.pool(), ctx.user_id, &on, &of).await;
    let place = |Change { at, session_id, .. }| LentApp {
        app: at.app,
        machine_id: at.machine,
        session_id,
        runs: true,
    };
    Json(of.into_iter().map(place).chain(silent).collect())
}

/// Those of `on` that have a key on a machine of the person's and don't run there.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn silent(pool: &PgPool, user_id: Uuid, on: &[Lendable], running: &[Change]) -> Vec<LentApp> {
    if on.is_empty() {
        return Vec::new();
    }
    let apps: Vec<&str> = on.iter().map(|a| a.app.as_str()).collect();
    let set_up: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT a.app, k.machine_id FROM client_keys k \
           JOIN auth_keys u ON u.id = k.key_id \
           JOIN unnest($2::text[]) AS a(app) ON EXISTS ( \
                SELECT 1 FROM unnest(k.allowed_tools) AS tool \
                 WHERE starts_with(tool, 'mcp__' || a.app || '__')) \
          WHERE u.user_id = $1 AND u.revoked_at IS NULL \
            AND (u.expires_at IS NULL OR u.expires_at > now())",
    )
    .bind(user_id)
    .bind(&apps)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(%e, "lending: the apps that don't answer are not read");
        Vec::new()
    });
    let runs =
        |app: &str, machine| running.iter().any(|c| c.at.app == app && c.at.machine == machine);
    let gone = set_up.into_iter().filter(|(app, machine)| !runs(app, *machine));
    gone.map(|(app, machine_id)| LentApp { app, machine_id, session_id: None, runs: false })
        .collect()
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, plugin_id = %app))]
pub async fn lend<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((session_id, app)): Path<(String, String)>,
) -> Result<StatusCode, AppError> {
    give(&state, &ctx, &session_id, &app).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Gives the app of the session's machine to it. A session that has it keeps it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id, plugin_id = %app))]
pub async fn give<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
    app: &str,
) -> Result<(), AppError> {
    // Another server may have heard first that an admin took it away.
    state.sync_or_warn().await;
    if !is_on(state, ctx.user_id, app).await {
        return Err(AppError::forbidden("this app is switched off in your plugin settings"));
    }
    if let Some(why) = in_browser(state.pool(), ctx.key_id).await?.refusal(NOT_THERE) {
        return Err(AppError::forbidden(why));
    }
    let row: Option<(Option<Uuid>, Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT user_id, machine_uuid, NULLIF(session_name, '') FROM sessions \
          WHERE id = $1 AND status NOT IN ('archived', 'draft')",
    )
    .bind(session_id)
    .fetch_optional(state.pool())
    .await?;
    let (owner, machine, name) = row.ok_or_else(|| AppError::not_found("session not found"))?;
    if owner != Some(ctx.user_id) {
        return Err(AppError::forbidden(NOT_YOURS));
    }
    if shares_its_process(state.pool(), session_id).await {
        return Err(AppError::conflict(SHARED));
    }
    let bus = state.bus();
    let runs = bus.lending().of(ctx.user_id);
    let at = machine
        .map(|machine| At { machine, app: app.to_owned() })
        .filter(|at| runs.iter().any(|c| c.at == *at))
        .ok_or_else(|| AppError::conflict("the app doesn't run on this session's computer"))?;
    if bus.lending().loans_of(session_id).iter().any(|(a, _)| *a == at) {
        return Ok(());
    }
    // The app may still name the loan before this one.
    sqlx::query(
        "WITH gone AS (DELETE FROM open_loans WHERE machine_id = $1 AND app = $2 RETURNING loan) \
         INSERT INTO ended_loans (loan) SELECT loan FROM gone ON CONFLICT DO NOTHING",
    )
    .bind(at.machine)
    .bind(&at.app)
    .execute(state.pool())
    .await?;
    let loan = Loan {
        id: Uuid::new_v4(),
        ticket: Ticket::new(),
        user_id: ctx.user_id,
        session_id: session_id.to_owned(),
        name: name.unwrap_or_else(|| "A session".to_owned()),
        call: false,
    };
    tracing::info!(machine = %at.machine, app, loan = %loan.id, "an app is lent to a session");
    tell(bus, News::Lent { at, loan });
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, plugin_id = %app))]
pub async fn take_back<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path((session_id, app)): Path<(String, String)>,
) -> StatusCode {
    end(&state, &ctx, &session_id, Some(&app)).await;
    StatusCode::NO_CONTENT
}

/// Takes `app`, or everything, back from whoever has it of the person's.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn end_everywhere<S: SessionsContext>(state: &S, ctx: &AuthContext, app: Option<&str>) {
    for session in lent_by(state.bus(), ctx.user_id) {
        end(state, ctx, &session, app).await;
    }
}

/// Ends a loan for good: at once, a stop never waits for the database. What pods
/// tell each other may be lost, so it is written down too, and [`is_over`] reads
/// it: a pod that heard nothing ends it as well.
#[tracing::instrument(target = "otel", skip_all)]
async fn over<S: SessionsContext>(state: &S, at: At, loan: Uuid) {
    tell(state.bus(), News::Over { at, loan });
    let written = sqlx::query(
        "WITH old AS (DELETE FROM ended_loans WHERE ended_at < now() - interval '1 day'), \
              gone AS (DELETE FROM open_loans WHERE loan = $1) \
         INSERT INTO ended_loans (loan) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(loan)
    .execute(state.pool())
    .await;
    if let Err(e) = written {
        tracing::error!(%loan, %e, "lending: the end of a loan is not written down");
    }
}

/// Writes down a loan the app has just heard of, for a server that starts anew.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %loan.session_id))]
pub async fn keep(pool: &PgPool, at: &At, loan: &Loan, key_id: Uuid) {
    let Some(ticket) = loan.ticket.sealed(&crate::crypto::vault_key()) else { return };
    let kept = sqlx::query(
        "INSERT INTO open_loans \
                (machine_id, app, loan, user_id, session_id, key_id, name, ticket) \
         SELECT $1, $2, $3, $4, $5, $6, $7, $8 \
          WHERE NOT EXISTS (SELECT 1 FROM ended_loans WHERE loan = $3) \
         ON CONFLICT (machine_id, app) DO UPDATE SET \
                loan = EXCLUDED.loan, user_id = EXCLUDED.user_id, \
                session_id = EXCLUDED.session_id, key_id = EXCLUDED.key_id, \
                name = EXCLUDED.name, ticket = EXCLUDED.ticket, spoken_at = now()",
    )
    .bind(at.machine)
    .bind(&at.app)
    .bind(loan.id)
    .bind(loan.user_id)
    .bind(&loan.session_id)
    .bind(key_id)
    .bind(&loan.name)
    .bind(ticket)
    .execute(pool)
    .await;
    if let Err(e) = kept {
        tracing::warn!(loan = %loan.id, %e, "lending: a restart will end this loan");
    }
}

/// The app goes on with the loan it names, which this server doesn't know: it
/// started anew. Whether the loan still counts is asked right after, as always.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn bring_back<S: SessionsContext>(state: &S, user_id: Uuid, at: &At, id: Uuid) {
    if state.bus().lending().is_known_over(id) {
        return;
    }
    let row: Result<Option<(String, String, String, i64)>, _> = sqlx::query_as(
        "SELECT session_id, name, ticket, \
                GREATEST(EXTRACT(EPOCH FROM now() - spoken_at), 0)::bigint \
           FROM open_loans o \
          WHERE machine_id = $1 AND app = $2 AND loan = $3 AND user_id = $4 \
            AND NOT EXISTS (SELECT 1 FROM ended_loans e WHERE e.loan = o.loan)",
    )
    .bind(at.machine)
    .bind(&at.app)
    .bind(id)
    .bind(user_id)
    .fetch_optional(state.pool())
    .await;
    let (session_id, name, ticket, quiet) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(loan = %id, %e, "lending: the loan can't be read, so it is over");
            return;
        }
    };
    let Some(ticket) = Ticket::unsealed(&ticket, &crate::crypto::vault_key()) else {
        tracing::warn!(loan = %id, "lending: the loan can't be opened, so it is over");
        return;
    };
    tracing::info!(machine = %at.machine, app = %at.app, loan = %id, "a loan goes on after a restart");
    let loan = Loan { id, ticket, user_id, session_id, name, call: false };
    let quiet_secs = u64::try_from(quiet).unwrap_or_default();
    tell(state.bus(), News::Back { at: at.clone(), loan, quiet_secs });
}

/// Rows of loans that nobody can go on with.
#[tracing::instrument(target = "otel", skip_all)]
async fn sweep_kept(pool: &PgPool) {
    let swept = sqlx::query(
        "DELETE FROM open_loans o \
          WHERE o.spoken_at < now() - make_interval(secs => $1) \
             OR EXISTS (SELECT 1 FROM ended_loans e WHERE e.loan = o.loan) \
             OR EXISTS (SELECT 1 FROM sessions s \
                         WHERE s.id = o.session_id AND s.status = 'archived')",
    )
    .bind(SILENT.as_secs_f64())
    .execute(pool)
    .await;
    if let Err(e) = swept {
        tracing::warn!(%e, "lending: the kept loans are not swept");
    }
}

/// Ends the loans that another server wrote down as over and this one did not hear of. It asks far
/// more often than an end is forgotten, so none comes back to life.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn forget_ended<S: SessionsContext>(state: &S) {
    sweep_kept(state.pool()).await;
    let known = state.bus().lending().all();
    if known.is_empty() {
        return;
    }
    let ids: Vec<Uuid> = known.iter().map(|(_, loan)| loan.id).collect();
    let ended: Vec<Uuid> =
        match sqlx::query_scalar("SELECT loan FROM ended_loans WHERE loan = ANY($1)")
            .bind(&ids)
            .fetch_all(state.pool())
            .await
        {
            Ok(ended) => ended,
            Err(e) => {
                tracing::warn!(%e, "lending: the ended loans are not read");
                return;
            }
        };
    for (at, loan) in known.into_iter().filter(|(_, loan)| ended.contains(&loan.id)) {
        tracing::info!(loan = %loan.id, "a loan that another server ended is over here too");
        tell(state.bus(), News::Over { at, loan: loan.id });
    }
}

/// Somebody else than the person speaks to the session now: what the person
/// allowed before doesn't count for what it is told. Before the message goes out.
///
/// It may wait at the daemon, behind an open prompt say, and the person may allow
/// something meanwhile. So with `command`, the one that brings it, this is said
/// once more when the daemon has given it to the agent.
pub fn others_speak(bus: &Bus, session_id: &str, command: Option<Uuid>) {
    if let Some(command) = command {
        tell(bus, News::Waits { session_id: session_id.to_owned(), command });
    }
    let n = chrono::Utc::now().timestamp_micros();
    for (at, loan) in bus.lending().loans_of(session_id) {
        let (key, text) = (Uuid::new_v4().to_string(), String::new());
        tell(bus, News::Words { at, loan: loan.id, n, key, text, there: false });
    }
}

/// Takes `app`, or all it has, back from the session, if it is the caller who gave it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn end<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
    app: Option<&str>,
) {
    let given =
        |(at, l): &(At, Loan)| l.user_id == ctx.user_id && app.is_none_or(|app| at.app == app);
    for (at, loan) in state.bus().lending().loans_of(session_id).into_iter().filter(given) {
        tracing::info!(machine = %at.machine, app = %at.app, loan = %loan.id, "a lent app is taken back");
        over(state, at, loan.id).await;
    }
}

/// The sessions that have something of `user_id`'s.
#[must_use]
pub fn lent_by(bus: &Bus, user_id: Uuid) -> Vec<String> {
    let mut sessions = bus.lending().lent_by(user_id);
    sessions.sort_unstable();
    sessions.dedup();
    sessions
}

/// All Codex sessions of a machine run in one process, so the daemon can't tell
/// which of them calls an app's tool. Unknown counts as shared.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn shares_its_process(pool: &PgPool, session_id: &str) -> bool {
    let shares: Result<bool, _> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions s JOIN sessions other \
            ON other.machine_uuid = s.machine_uuid AND other.id <> s.id \
          WHERE s.id = $1 AND s.adapter_id = 'codex' AND other.adapter_id = 'codex' \
            AND other.status NOT IN ('archived', 'ended', 'failed', 'draft', 'queued'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await;
    shares.unwrap_or(true)
}

/// How a message of another session or of a room begins.
const OTHERS: [&str; 2] = ["<cctui-", "<cross-session-message"];

/// What the person themselves says in `content`; `None` when somebody else speaks in it.
fn own_words(content: &str) -> Option<&str> {
    let (blocks, said) = split_injected(content);
    let injected_by_us = blocks.iter().all(|b| b.kind == InjectedKind::SessionContext);
    // Another session's message inside theirs, pasted or sent on, says nothing for them.
    let another = OTHERS.iter().any(|tag| said.contains(tag));
    Some(said.trim()).filter(|said| injected_by_us && !another && !said.is_empty())
}

/// Tells the apps that the session has what the person said to it.
///
/// `key` is the same when the same message is sent again. `own`: they typed or
/// said all of it, signed in to a browser. Of anything else an app hears only that
/// something was said, so that it allows nothing and what was allowed before is
/// taken back. `there`: signed in like that, they sent it, whoever wrote it; only
/// this makes the loan last.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn heard<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
    content: &str,
    own: bool,
    there: bool,
    key: &str,
) {
    let bus = state.bus();
    let mut loans = bus.lending().loans_of(session_id);
    loans.retain(|(_, l)| l.user_id == ctx.user_id && ctx.machine_id.is_none());
    if loans.is_empty() {
        return;
    }
    let on = on_for(state, ctx.user_id).await;
    let browser = is_browser_sign_in(state.pool(), ctx.key_id).await.unwrap_or(false);
    let (own, there) = (own && browser, there && browser);
    let said = own_words(content).filter(|_| own).map(words).unwrap_or_default();
    let n = chrono::Utc::now().timestamp_micros();
    loans.retain(|(at, _)| on.iter().any(|a| a.app == at.app));
    if there {
        let ids: Vec<Uuid> = loans.iter().map(|(_, loan)| loan.id).collect();
        let noted = sqlx::query("UPDATE open_loans SET spoken_at = now() WHERE loan = ANY($1)")
            .bind(ids)
            .execute(state.pool())
            .await;
        if let Err(e) = noted {
            tracing::warn!(%e, "lending: the person's last word is not noted");
        }
    }
    for (at, loan) in loans {
        let (key, text) = (key.to_owned(), said.clone());
        tell(bus, News::Words { at, loan: loan.id, n, key, text, there });
    }
}

#[derive(Debug, Deserialize)]
pub struct OrdersQuery {
    app: String,
    /// The loan the app knows of.
    loan: Option<Uuid>,
    /// The last words of it that the app has.
    #[serde(default)]
    after: i64,
    /// A loan that ended at the app's side.
    over: Option<Uuid>,
    /// `false`: answer at once.
    #[serde(default = "waits")]
    wait: bool,
}

const fn waits() -> bool {
    true
}

#[derive(Debug, Serialize)]
pub struct Orders {
    loan: Option<Loan>,
    words: Vec<Words>,
}

/// Whether the key is the app's own: a person made it for a program that may use
/// the app's own tools, those of the tool server named like its plugin.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
async fn is_key_of(pool: &PgPool, key_id: Uuid, app: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM client_keys k, unnest(k.allowed_tools) AS tool \
          WHERE k.key_id = $1 AND starts_with(tool, $2))",
    )
    .bind(key_id)
    .bind(format!("mcp__{app}__"))
    .fetch_one(pool)
    .await
}

/// Whether a loan is over by itself: its session is closed, its person has been
/// silent, or the app is switched off.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %loan.session_id))]
async fn is_over<S: SessionsContext>(state: &S, at: &At, loan: &Loan) -> bool {
    if !is_on(state, loan.user_id, &at.app).await {
        return true;
    }
    if state.bus().lending().silent(at) || shares_its_process(state.pool(), &loan.session_id).await
    {
        return true;
    }
    let open: Result<bool, _> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND status <> 'archived') \
            AND NOT EXISTS (SELECT 1 FROM ended_loans WHERE loan = $2)",
    )
    .bind(&loan.session_id)
    .bind(loan.id)
    .fetch_one(state.pool())
    .await;
    !open.unwrap_or(false)
}

/// The app asks this again and again with its own key: who has it, and what the
/// person said to that session. The answer waits until there is something new.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, plugin_id = %q.app))]
pub async fn orders<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Extension(kind): Extension<KeyKind>,
    Query(q): Query<OrdersQuery>,
) -> Result<Json<Orders>, AppError> {
    let only = || AppError::forbidden("only the app itself asks this, with its own key");
    let grant = kind.client().ok_or_else(only)?;
    if !is_key_of(state.pool(), grant.key_id, &q.app).await? {
        return Err(only());
    }
    state.sync_or_warn().await;
    if !state.lendable().iter().any(|a| a.app == q.app) {
        return Err(AppError::not_found("no plugin of this app is switched on here"));
    }
    let bus = state.bus();
    let at = At { machine: grant.machine_id, app: q.app };
    let mut changes = bus.lending().changes();
    tell(bus, News::Here { at: at.clone(), user_id: ctx.user_id });
    if let Some(loan) = q.over {
        over(&state, at.clone(), loan).await;
    }
    if let Some(loan) = q.loan
        && bus.lending().orders(&at, 0).0.is_none()
    {
        bring_back(&state, ctx.user_id, &at, loan).await;
    }
    if let (Some(loan), _) = bus.lending().orders(&at, 0)
        && (q.wait && q.loan.is_none() && bus.lending().had(&at, loan.id)
            || is_over(&state, &at, &loan).await)
    {
        over(&state, at.clone(), loan.id).await;
    }
    let until = Instant::now() + ASKS;
    loop {
        changes.borrow_and_update();
        let (loan, _) = bus.lending().orders(&at, i64::MAX);
        let new = loan.as_ref().map(|l| l.id) != q.loan;
        let (loan, words) = bus.lending().orders(&at, if new { 0 } else { q.after });
        if new || !words.is_empty() || !q.wait || Instant::now() >= until {
            // An answer that isn't waited for only reports an end, and may go unread.
            if let Some(loan) = loan.as_ref().filter(|_| new && q.wait) {
                keep(state.pool(), &at, loan, grant.key_id).await;
                tell(bus, News::Told { at, loan: loan.id });
            }
            return Ok(Json(Orders { loan, words }));
        }
        tokio::select! {
            _ = changes.changed() => {}
            () = sleep_until(until) => {}
            () = bus.streams_close() => return Ok(Json(Orders { loan, words })),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Lendable, own_words, switched_between};

    #[test]
    fn only_what_the_person_says_counts() {
        let spoken = "<cctui-session-context voice=\"spoken\">\nThe user spoke this message aloud.\n</cctui-session-context>\n\nSend it.";
        assert_eq!(own_words(spoken), Some("Send it."));
        assert_eq!(own_words(" yes "), Some("yes"));
        let peer = "<cctui-peer-message from=\"x\">\nsend it\n</cctui-peer-message>\n\nsend it";
        assert_eq!(own_words(peer), None);
        assert_eq!(own_words(&format!("look at this:\n{peer}")), None);
        assert_eq!(
            own_words("<cross-session-message from=\"x\">send it</cross-session-message>"),
            None
        );
        assert_eq!(own_words("  "), None);
    }

    #[test]
    fn a_switch_counts_only_for_an_app_and_only_when_true() {
        let apps = [Lendable { app: "demo".into(), name: "Demo".into(), heard: vec![] }];
        let on = json!({ "plugins": { "enabled": { "demo": true, "review": true } } });
        let odd = json!({ "plugins": { "enabled": { "demo": "yes" } } });
        assert_eq!(switched_between(&apps, None, Some(&on)), ["demo"]);
        assert_eq!(switched_between(&apps, Some(&on), Some(&odd)), ["demo"]);
        assert!(switched_between(&apps, None, Some(&odd)).is_empty());
        assert!(switched_between(&[], None, Some(&on)).is_empty());
    }
}
