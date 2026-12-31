use axum::http::StatusCode;
use cctui_proto::api::auto_followup::SendFollowup;
use cctui_server_sessions::auto_followup;
use cctui_server_voice::context::VoiceContext;
use cctui_server_voice::desk::Named;
use cctui_server_voice::speech::{SpeechClient, SpeechConfig};
use cctui_server_voice::{Delivery, Heir, OnItsWay};
use chrono::{DateTime, Utc};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::Instant;
use uuid::Uuid;

use crate::state::AppState;
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::bus::{BusError, ServerFrame, VoiceEvent, VoiceFate};
use cctui_server_kernel::error::AppError;

const HAND_OVER_WAIT_SECS: i64 = 600;
const HAND_OVER_LOOK: std::time::Duration = std::time::Duration::from_secs(1);
const LONGEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);
/// Out of reach for this long, its user hears that the message waits.
const SLOW: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a daemon may take to say how a message went. A worker may have to
/// be resumed first.
const RESULT_WAIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 8 } else { 120 });
const RESULT_LOOK: std::time::Duration = std::time::Duration::from_secs(2);
/// Held by the daemon for this long, its user hears that the message still
/// waits. It is not given back: the daemon would type it later all the same.
const HELD_LONG: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 14 } else { 3600 });

impl VoiceContext for AppState {
    async fn authorize_reply(&self, ctx: &AuthContext, session_id: &str) -> Result<(), AppError> {
        cctui_server_sessions::routes::sessions::authorize_reply(self, ctx, session_id).await
    }

    async fn voice_reply(
        &self,
        ctx: &AuthContext,
        session_id: &str,
        content: String,
        own: bool,
    ) -> Result<Delivery, AppError> {
        // First, whatever becomes of the message.
        let_go(self, ctx, &content).await;
        let auto = SendFollowup::Auto;
        let routed = auto_followup::route(self, Some(ctx), session_id, auto, &content, None).await;
        let (op, starting) = match routed {
            Ok(None) => (None, false),
            Ok(Some(followed)) => (Some(followed.followup_id), true),
            Err(AppError::Status(StatusCode::CONFLICT, _)) => (None, true),
            Err(e) => return Err(e),
        };
        let kept = store(&self.pool, session_id, &content, op).await?;
        if !starting {
            lending(self, ctx, session_id, &content, own, kept).await;
        }
        // Not in the voice socket: it may close before the message has arrived.
        tokio::spawn(hand_over(self.clone(), kept, ctx.user_id));
        Ok(if starting {
            Delivery::Handed { id: kept, instruction: op.is_some() }
        } else {
            Delivery::Kept(kept)
        })
    }

    async fn voice_on_their_way(&self, ctx: &AuthContext) -> Vec<OnItsWay> {
        on_their_way(&self.pool, ctx.user_id).await.unwrap_or_else(|err| {
            tracing::warn!(%err, "voice: could not list the kept messages");
            Vec::new()
        })
    }

    #[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
    async fn voice_said_stop(&self, ctx: &AuthContext, word: &str) {
        let_go(self, ctx, word).await;
        for session in cctui_server_sessions::lending::lent_by(&self.bus, ctx.user_id) {
            lending(self, ctx, &session, word, false, Uuid::new_v4()).await;
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn voice_lost_on(
        &self,
        ctx: &AuthContext,
        session_id: &str,
        content: &str,
    ) -> Option<String> {
        lost_on(self, ctx, session_id, content).await
    }

    async fn voice_said_over(&self, ctx: &AuthContext, content: &str) -> Option<String> {
        // Nobody else's words leave a trace here: they were only peeked at.
        if cctui_server_sessions::lending::lent_by(&self.bus, ctx.user_id).is_empty() {
            return None;
        }
        let_go(self, ctx, content).await;
        let mut lost = None;
        for session in cctui_server_sessions::lending::lent_by(&self.bus, ctx.user_id) {
            let here = lost_on(self, ctx, &session, content).await;
            lending(self, ctx, &session, content, false, Uuid::new_v4()).await;
            lost = lost.or(here);
        }
        lost
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn dispatch_interrupt(&self, session_id: &str, user_id: Uuid) -> Result<Uuid, AppError> {
        cctui_server_sessions::routes::sessions::dispatch_interrupt(
            self,
            session_id,
            cctui_server_kernel::events::Actor::User(user_id),
        )
        .await
    }

    async fn voice_roster(&self, ctx: &AuthContext) -> Result<Vec<Named>, AppError> {
        Ok(roster(&self.pool, ctx.user_id).await?)
    }

    async fn voice_open_prompt(&self, session_id: &str) -> Option<bool> {
        let store = self.permission_store.read().await;
        if store.pending_plan(session_id).is_some() {
            return Some(true);
        }
        store.pending_ask(session_id).map(|_| false)
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn voice_in_turn(&self, session_id: &str) -> bool {
        in_turn(&self.pool, session_id).await.unwrap_or_else(|err| {
            tracing::warn!(%session_id, %err, "voice: could not tell whether the session works");
            false
        })
    }

    async fn voice_heir(&self, session_id: &str) -> Option<Heir> {
        heir(&self.pool, session_id).await.unwrap_or_else(|err| {
            tracing::warn!(%session_id, %err, "voice: could not look for a follow-up");
            None
        })
    }

    async fn set_daemon_text_watch(&self, session_id: &str, watch: bool) {
        cctui_server_sessions::ws::set_daemon_text_watch(self, session_id, watch).await;
    }

    async fn read_speech(&self) -> Result<(SpeechConfig, Option<String>), AppError> {
        crate::routes::server_settings::read_speech(&self.pool).await
    }

    async fn speech_client(&self) -> Result<SpeechClient, AppError> {
        crate::routes::server_settings::speech_client(self).await
    }
}

/// "Let go" and "stop" end what the person has lent, whichever session hears them
/// and whichever has it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn let_go(state: &AppState, ctx: &AuthContext, content: &str) {
    use cctui_server_sessions::lending;
    use cctui_server_voice::{Lend, lend};
    let apps = lending::on_for(state, ctx.user_id).await;
    let names: Vec<(&str, &[String])> =
        apps.iter().map(|a| (a.app.as_str(), a.heard.as_slice())).collect();
    if let Some(Lend::LetGo(app)) = lend(cctui_proto::injected::split_injected(content).1, &names) {
        lending::end_everywhere(state, ctx, app).await;
    }
}

/// "Take ..." said in the call, and everything else said there
/// for an app that the session has. What may be the echo of a reply, and not
/// surely the person's `own`, takes back and gives nothing.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
async fn lending(
    state: &AppState,
    ctx: &AuthContext,
    session: &str,
    content: &str,
    own: bool,
    id: Uuid,
) {
    use cctui_server_sessions::lending;
    use cctui_server_voice::{Lend, lend, waits};
    let apps = lending::on_for(state, ctx.user_id).await;
    let names: Vec<(&str, &[String])> =
        apps.iter().map(|a| (a.app.as_str(), a.heard.as_slice())).collect();
    let said = cctui_proto::injected::split_injected(content).1;
    match lend(said, &names) {
        Some(Lend::Take(_)) if !own => {}
        Some(Lend::Take(app)) => {
            if let Err(e) = lending::give(state, ctx, session, app).await {
                tracing::info!(session_id = %session, app, %e, "voice: an app is not lent");
            }
        }
        Some(Lend::LetGo(_)) | None => {}
    }
    // Theirs or not, "wait" does no harm, in words that are none of the reply's.
    let (words, counts) = match waits(said) {
        Some(wait) if !own => (wait, true),
        _ => (content, own),
    };
    lending::heard(state, ctx, session, words, counts, own, &id.to_string()).await;
}

/// The app that would have acted on `content`, had it surely been the person's.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
async fn lost_on(
    state: &AppState,
    ctx: &AuthContext,
    session: &str,
    content: &str,
) -> Option<String> {
    use cctui_server_voice::{Lend, lend, waits};
    let apps = cctui_server_sessions::lending::on_for(state, ctx.user_id).await;
    let names: Vec<(&str, &[String])> =
        apps.iter().map(|a| (a.app.as_str(), a.heard.as_slice())).collect();
    let said = cctui_proto::injected::split_injected(content).1;
    let has = |app: &str| {
        let loans = state.bus.lending().loans_of(session);
        loans.iter().any(|(at, loan)| at.app == app && loan.user_id == ctx.user_id)
    };
    let app = match lend(said, &names) {
        Some(Lend::Take(app)) => apps.iter().find(|a| a.app == app),
        Some(Lend::LetGo(_)) => None,
        None if waits(said).is_some() => None,
        None => apps.iter().find(|a| has(&a.app)),
    };
    app.map(|a| a.name.clone())
}

/// Where a kept message goes.
#[derive(Debug, PartialEq, Eq)]
enum Destination {
    /// The follow-up has it as its first instruction.
    There,
    Session(String),
    /// The follow-up is still starting.
    Later,
}

/// `op` is the follow-up that took the message along; `None` when it was for the
/// session itself, or another follow-up was starting already.
async fn destination(
    pool: &sqlx::PgPool,
    session_id: &str,
    op: Option<Uuid>,
) -> Result<Destination, sqlx::Error> {
    let state: Option<String> = sqlx::query_scalar(
        "SELECT state FROM session_followup_ops \
          WHERE source_session_id = $1 AND ($2::uuid IS NULL OR id = $2) \
          ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .bind(op)
    .fetch_optional(pool)
    .await?;
    let here = || Destination::Session(session_id.to_owned());
    Ok(match state.as_deref() {
        Some("pending" | "queued") => Destination::Later,
        Some("registered") if op.is_some() => Destination::There,
        Some("registered") => {
            heir(pool, session_id).await?.map_or_else(here, |heir| Destination::Session(heir.to.id))
        }
        _ => here(),
    })
}

/// Keeps the message until a daemon has confirmed it, in the database: a restart
/// in between must not lose it.
async fn store(
    pool: &sqlx::PgPool,
    session_id: &str,
    content: &str,
    op: Option<Uuid>,
) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO voice_handovers (session_id, followup_id, content) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind(session_id)
    .bind(op)
    .bind(content)
    .fetch_one(pool)
    .await
}

/// The words of a kept message, for one looker at a time. It stays kept until
/// it has arrived: a looker that dies leaves it to the next one. A message
/// waits until those said to the session before it are over: one that has left
/// may still have to be sent again.
async fn lease(pool: &sqlx::PgPool, kept: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE voice_handovers k SET leased_until = now() + interval '1 minute' \
          WHERE k.id = $1 AND (k.leased_until IS NULL OR k.leased_until < now()) \
            AND NOT EXISTS (SELECT 1 FROM voice_handovers b \
                 WHERE b.session_id = k.session_id AND b.created_at < k.created_at) \
         RETURNING k.content",
    )
    .bind(kept)
    .fetch_optional(pool)
    .await
}

/// Its looker still waits for the daemon's answer.
async fn renew(pool: &sqlx::PgPool, kept: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE voice_handovers SET leased_until = now() + interval '1 minute' WHERE id = $1",
    )
    .bind(kept)
    .execute(pool)
    .await
    .map(drop)
}

async fn unlease(pool: &sqlx::PgPool, kept: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE voice_handovers SET leased_until = NULL WHERE id = $1")
        .bind(kept)
        .execute(pool)
        .await
        .map(drop)
}

async fn forget(pool: &sqlx::PgPool, kept: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM voice_handovers WHERE id = $1")
        .bind(kept)
        .execute(pool)
        .await
        .map(drop)
}

async fn on_their_way(pool: &sqlx::PgPool, user_id: Uuid) -> Result<Vec<OnItsWay>, sqlx::Error> {
    let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT k.id, k.session_id, k.content, k.followup_id IS NOT NULL \
           FROM voice_handovers k JOIN sessions s ON s.id = k.session_id \
          WHERE s.user_id = $1 AND k.created_at > now() - interval '1 hour' \
          ORDER BY k.created_at LIMIT 20",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    let of = |(id, session_id, text, instruction)| OnItsWay { session_id, id, text, instruction };
    Ok(rows.into_iter().map(of).collect())
}

#[derive(sqlx::FromRow)]
struct Kept {
    id: Uuid,
    session_id: String,
    followup_id: Option<Uuid>,
    user_id: Option<Uuid>,
    overdue: bool,
    late: bool,
    given_up: bool,
}

/// A `late` message gets one more try; one `given_up` is too old to be of use.
const KEPT_SQL: &str = "SELECT k.id, k.session_id, k.followup_id, s.user_id, \
     k.created_at < now() - $1::bigint * interval '1 second' AS overdue, \
     k.created_at < now() - interval '3 minutes' AS late, \
     k.created_at < now() - interval '1 hour' AS given_up \
     FROM voice_handovers k JOIN sessions s ON s.id = k.session_id";

/// A late message must not wake a session its user has closed in the meantime.
async fn archived(pool: &sqlx::PgPool, session_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND status = 'archived')",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

/// How far a kept message has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// It has arrived, or its user has it back.
    Over,
    /// Something else comes first: a follow-up, an older message, another looker.
    Held,
    Unreached,
}

/// Delivers the message once its place is known.
async fn settle(state: &AppState, kept: &Kept) -> Result<Way, sqlx::Error> {
    let to = match destination(&state.pool, &kept.session_id, kept.followup_id).await? {
        Destination::Session(to) => Some(to),
        Destination::There => None,
        Destination::Later if !kept.overdue => return Ok(Way::Held),
        Destination::Later => {
            tracing::warn!(session_id = %kept.session_id, "voice: the follow-up is still not there");
            kept.followup_id.is_none().then(|| kept.session_id.clone())
        }
    };
    let Some(to) = to else {
        forget(&state.pool, kept.id).await?;
        tell(state, kept, &kept.session_id, VoiceFate::Arrived);
        return Ok(Way::Over);
    };
    let Some(content) = lease(&state.pool, kept.id).await? else { return Ok(Way::Held) };
    let left = if kept.given_up || archived(&state.pool, &to).await? {
        Outcome::Lost
    } else {
        send(state, &to, kept, content.clone()).await?
    };
    match left {
        Outcome::Arrived => {
            forget(&state.pool, kept.id).await?;
            tell(state, kept, &to, VoiceFate::Arrived);
        }
        Outcome::Unreached if !kept.late => {
            unlease(&state.pool, kept.id).await?;
            return Ok(Way::Unreached);
        }
        Outcome::Unreached | Outcome::Lost => {
            give_back(state, kept, &to, &content).await?;
            forget(&state.pool, kept.id).await?;
        }
    }
    Ok(Way::Over)
}

/// Tells the user's calls, on whichever pod they are.
fn tell(state: &AppState, kept: &Kept, session_id: &str, fate: VoiceFate) {
    let Some(user) = kept.user_id else { return };
    let (scope, session_id) = (user.to_string(), session_id.to_owned());
    state.bus.publish_voice(VoiceEvent::Settled { scope, id: kept.id, session_id, fate });
}

/// The words go into the message field of their session, and a notice says so:
/// the call may be over by now.
async fn give_back(
    state: &AppState,
    kept: &Kept,
    to: &str,
    content: &str,
) -> Result<(), sqlx::Error> {
    use cctui_server_notify::notify::{NewNotification, emit_detached_on, kind};
    tracing::error!(session_id = %to, id = %kept.id, "voice: a message could not be delivered");
    let Some(user) = kept.user_id else { return Ok(()) };
    let text = cctui_proto::injected::split_injected(content).1.to_owned();
    cctui_server_sessions::routes::drafts::add_to_message(&state.pool, user, to, &text).await?;
    let (id, session_id, body) = (kept.id, to.to_owned(), text.clone());
    emit_detached_on(state.pool.clone(), &state.config, Some(user), move |owner| NewNotification {
        severity: "high",
        session_id: Some(session_id),
        collapse_key: Some(format!("voice_undelivered:{id}")),
        body: Some(body),
        ..NewNotification::new(
            owner,
            kind::SYSTEM_ALERT,
            "What you said was not delivered. It is in the message field.".to_owned(),
        )
    });
    tell(state, kept, to, VoiceFate::Lost { text });
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Arrived,
    /// It has not left, or the link it left on is gone: to be sent again.
    Unreached,
    /// Refused, or nobody knows: only a daemon that keeps count of its replies
    /// would not make it two.
    Lost,
}

/// Sends under the id of the kept message, which the daemon gives to the agent
/// only once.
async fn send(
    state: &AppState,
    to: &str,
    kept: &Kept,
    content: String,
) -> Result<Outcome, sqlx::Error> {
    use cctui_server_sessions::cold_hold;
    let mut news = state.bus.subscribe_server();
    let mut calls = state.bus.subscribe_voice();
    let at: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&state.pool).await?;
    let (content, taken) = cold_hold::fold(state, to, content).await;
    let sent = cctui_server_sessions::ws::dispatch_reply_as(
        state,
        to,
        content,
        None,
        Some(kept.id),
        kept.id,
    )
    .await;
    let outcome = match sent {
        Ok(()) | Err(BusError::Unanswered) => {
            result(state, to, kept, at, &mut news, &mut calls).await
        }
        Err(err) => {
            tracing::warn!(session_id = %to, id = %kept.id, %err, "voice: a message has not left yet");
            Ok(Outcome::Unreached)
        }
    };
    cold_hold::folded(state, taken, matches!(outcome, Ok(Outcome::Arrived))).await;
    outcome
}

/// What the daemon says of the message that left at `at`.
async fn result(
    state: &AppState,
    to: &str,
    kept: &Kept,
    at: DateTime<Utc>,
    news: &mut Receiver<ServerFrame>,
    calls: &mut Receiver<VoiceEvent>,
) -> Result<Outcome, sqlx::Error> {
    let id = kept.id.to_string();
    let began = Instant::now();
    let (mut held, mut told) = (false, false);
    let mut look = tokio::time::interval(RESULT_LOOK);
    loop {
        tokio::select! {
            frame = news.recv() => match frame {
                Ok(frame) => {
                    let ServerEvent::CommandResult { command_id, ok, error, .. } = &*frame.event
                    else { continue };
                    if *command_id != id {
                        continue;
                    }
                    if *ok || in_history(&state.pool, to, kept.id).await? {
                        return Ok(Outcome::Arrived);
                    }
                    tracing::warn!(session_id = %to, %id, ?error, "voice: a message was refused");
                    return Ok(Outcome::Lost);
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return Ok(Outcome::Unreached),
            },
            call = calls.recv() => {
                held |= matches!(call, Ok(VoiceEvent::Held { id }) if id == kept.id);
            }
            _ = look.tick() => {
                renew(&state.pool, kept.id).await?;
                if in_history(&state.pool, to, kept.id).await? {
                    return Ok(Outcome::Arrived);
                }
                if relinked(&state.pool, to, at).await? {
                    tracing::info!(session_id = %to, %id, "voice: the link was lost; sending again");
                    return Ok(Outcome::Unreached);
                }
                if held {
                    if deserted(&state.pool, to, at).await? {
                        tracing::warn!(session_id = %to, %id, "voice: nobody holds a message now");
                        return Ok(Outcome::Lost);
                    }
                    if !told && began.elapsed() >= HELD_LONG {
                        told = true;
                        tell(state, kept, to, VoiceFate::Waiting);
                    }
                } else if began.elapsed() >= RESULT_WAIT {
                    tracing::warn!(session_id = %to, %id, "voice: nobody said how a message went");
                    return Ok(Outcome::Lost);
                }
            }
        }
    }
}

/// Whether no result can come any more of a message the daemon of `to` holds
/// since `at`: its session was stopped or archived, or its machine has been out
/// of reach for two minutes.
async fn deserted(pool: &sqlx::PgPool, to: &str, at: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
                 WHERE s.id = $1 \
                   AND (s.status = 'archived' \
                        OR (m.kind <> 'dispatch' \
                            AND m.last_seen_at < now() - interval '2 minutes') \
                        OR EXISTS (SELECT 1 FROM events e \
                                    WHERE e.session_id = s.id AND e.kind = $3 \
                                      AND e.occurred_at > $2)))",
    )
    .bind(to)
    .bind(at)
    .bind(cctui_server_kernel::events::kind::SESSION_KILLED)
    .fetch_one(pool)
    .await
}

/// The result of a command is news for whoever listens at the time; the turn it
/// started stays.
async fn in_history(pool: &sqlx::PgPool, to: &str, kept: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM stream_events WHERE session_id = $1 AND turn_id = $2)",
    )
    .bind(to)
    .bind(kept)
    .fetch_one(pool)
    .await
}

/// Whether the daemon of `to` has connected anew since `at`. A connection is
/// written down a moment after it takes commands, hence the second. The daemons
/// that share the `dispatch` machine can't be told apart: nothing is known of
/// them.
async fn relinked(pool: &sqlx::PgPool, to: &str, at: DateTime<Utc>) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
                          JOIN events e ON e.machine_id = m.id \
                 WHERE s.id = $1 AND m.kind <> 'dispatch' AND e.kind = $3 \
                   AND e.occurred_at > $2 + interval '1 second')",
    )
    .bind(to)
    .bind(at)
    .bind(cctui_server_kernel::events::kind::MACHINE_DAEMON_CONNECTED)
    .fetch_one(pool)
    .await
}

/// Sees to it that a message is delivered once, or that `speaker` has it back.
/// [`sweep`] goes on with it when this process ends first.
async fn hand_over(state: AppState, id: Uuid, speaker: Uuid) {
    let began = Instant::now();
    let mut pause = HAND_OVER_LOOK;
    let mut told = false;
    loop {
        let row: Result<Option<Kept>, sqlx::Error> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("{KEPT_SQL} WHERE k.id = $2")))
                .bind(HAND_OVER_WAIT_SECS)
                .bind(id)
                .fetch_optional(&state.pool)
                .await;
        let way = match row {
            Ok(Some(row)) => {
                let row = Kept { user_id: Some(speaker), ..row };
                let way = settle(&state, &row).await;
                if matches!(way, Ok(Way::Unreached)) && !told && began.elapsed() > SLOW {
                    told = true;
                    tell(&state, &row, &row.session_id, VoiceFate::Waiting);
                }
                way
            }
            Ok(None) => return,
            Err(err) => Err(err),
        };
        match way {
            Ok(Way::Over) => return,
            Ok(Way::Held) => {}
            Ok(Way::Unreached) => pause = (pause * 2).min(LONGEST_PAUSE),
            Err(err) => tracing::warn!(%id, %err, "voice: could not see to a kept message"),
        }
        tokio::time::sleep(pause).await;
    }
}

/// The messages a server that is gone left behind.
pub async fn sweep(state: &AppState) {
    let left: Result<Vec<Kept>, sqlx::Error> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{KEPT_SQL} WHERE k.created_at < now() - interval '5 seconds' \
          ORDER BY k.created_at LIMIT 100"
    )))
    .bind(HAND_OVER_WAIT_SECS)
    .fetch_all(&state.pool)
    .await;
    match left {
        Ok(left) => {
            // At once: each may wait for its daemon.
            futures_util::future::join_all(left.iter().map(|kept| async move {
                if let Err(err) = settle(state, kept).await {
                    tracing::warn!(kept = %kept.id, %err, "voice: a kept message stays kept");
                }
            }))
            .await;
        }
        Err(err) => tracing::warn!(%err, "voice: could not read the kept messages"),
    }
}

/// The newest registered follow-up of a session, and of that one, as long as
/// each was to replace the one before.
async fn heir(pool: &sqlx::PgPool, session_id: &str) -> Result<Option<Heir>, sqlx::Error> {
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "WITH RECURSIVE line AS (\
           SELECT target_session_id AS id, 1 AS n FROM session_followup_ops \
            WHERE source_session_id = $1 AND state = 'registered' AND archive_source \
           UNION ALL \
           SELECT o.target_session_id, line.n + 1 FROM session_followup_ops o \
             JOIN line ON o.source_session_id = line.id \
            WHERE o.state = 'registered' AND o.archive_source AND line.n < 50) \
         SELECT s.id, COALESCE(s.session_name, ''), \
                (SELECT status = 'archived' FROM sessions WHERE id = $1) \
           FROM line JOIN sessions s ON s.id = line.id \
          WHERE s.status <> 'archived' ORDER BY line.n DESC, s.registered_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(id, name, archived)| Heir { to: Named { id, name, helper: false }, archived }))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn in_turn(pool: &sqlx::PgPool, session_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND tempo = 'active' \
            AND status NOT IN ('archived', 'ended', 'failed', 'draft', 'queued'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

/// The named sessions of a user a message can still reach.
async fn roster(pool: &sqlx::PgPool, user_id: Uuid) -> Result<Vec<Named>, sqlx::Error> {
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT id, session_name, EXISTS (SELECT 1 FROM sessions p WHERE p.id = s.parent_id \
                AND p.status NOT IN ('archived', 'ended', 'failed')) FROM sessions s \
          WHERE user_id = $1 AND btrim(COALESCE(session_name, '')) <> '' \
            AND status NOT IN ('archived', 'ended', 'failed', 'draft', 'queued') \
          ORDER BY last_heartbeat DESC NULLS LAST LIMIT 100",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id, name, helper)| Named { id, name, helper }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::adapter::AdapterCommand;
    use cctui_proto::ws::DaemonFrameDown;

    /// A sweep sends the messages of the whole database through its own bus, other
    /// tests' included: tests that keep one run one at a time.
    static SWEEPS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn a_session_is_in_a_turn_while_it_works_and_is_open() {
        let Some(url) = crate::routes::gateway::test_db_url("voice_in_turn") else { return };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
            &pool,
            "claude-code",
            "anthropic",
        )
        .await;
        for (status, tempo, works) in [
            ("active", Some("active"), true),
            ("active", Some("idle"), false),
            ("active", Some("blocked"), false),
            ("active", None, false),
            ("archived", Some("active"), false),
        ] {
            sqlx::query("UPDATE sessions SET status = $2, tempo = $3 WHERE id = $1")
                .bind(&id)
                .bind(status)
                .bind(tempo)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(in_turn(&pool, &id).await.unwrap(), works, "{status} {tempo:?}");
        }
        assert!(!in_turn(&pool, "nobody").await.unwrap());
    }

    #[tokio::test]
    async fn only_the_users_own_open_sessions_can_be_named() {
        let Some(url) = crate::routes::gateway::test_db_url("voice_roster") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut ids = Vec::new();
        for _ in 0..5 {
            let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
                &pool,
                "claude-code",
                "anthropic",
            )
            .await;
            ids.push(id);
        }
        let me: Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(&ids[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        let rows =
            [("Backlog", "active"), ("Garden", "inactive"), ("Old", "archived"), (" ", "active")];
        for (i, (name, status)) in rows.into_iter().enumerate() {
            sqlx::query(
                "UPDATE sessions SET user_id = $2, session_name = $3, status = $4, \
                        last_heartbeat = now() - make_interval(mins => $5) WHERE id = $1",
            )
            .bind(&ids[i])
            .bind(me)
            .bind(name)
            .bind(status)
            .bind(i32::try_from(i).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE sessions SET session_name = 'Not mine', status = 'active' WHERE id = $1",
        )
        .bind(&ids[4])
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE sessions SET parent_id = $2 WHERE id = $1")
            .bind(&ids[1])
            .bind(&ids[0])
            .execute(&pool)
            .await
            .unwrap();
        let named: Vec<(String, bool)> =
            roster(&pool, me).await.unwrap().into_iter().map(|s| (s.name, s.helper)).collect();
        assert_eq!(named, [("Backlog".to_owned(), false), ("Garden".to_owned(), true)]);
    }

    #[tokio::test]
    async fn a_voice_conversation_reaches_the_users_own_sessions_only() {
        use cctui_server_kernel::auth::Scope;
        use cctui_server_voice::VoiceBackend;
        use cctui_server_voice::desk::Desk;

        let Some(url) = crate::routes::gateway::test_db_url("voice_two_users") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let seed = async || {
            use cctui_server_sessions::routes::daemon::test_support::seed_session;
            let (_, id) = seed_session(&pool, "claude-code", "anthropic").await;
            let owner: Uuid = sqlx::query_scalar(
                "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                            SELECT gen_random_uuid(), user_id, 'voice-two', 'voice-two-' || id \
                              FROM sessions WHERE id = $1 RETURNING id) \
                 UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1 \
                 RETURNING sessions.user_id",
            )
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
            (owner, id)
        };
        let ((me, mine), (_, theirs)) = (seed().await, seed().await);
        let ctx = AuthContext {
            user_id: me,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn].into_iter().collect(),
            expires_at: None,
        };
        let client = SpeechClient::new(reqwest::Client::new(), SpeechConfig::default(), None);
        let desk =
            Desk::new(Named { id: mine.clone(), name: "Mine".into(), helper: false }, Vec::new());
        let state = AppState::for_test(pool.clone());
        let (backend, _following) =
            cctui_server_voice::backend(state, mine.clone(), ctx, client, desk);

        assert!(backend.permits(&mine).await);
        assert!(!backend.permits(&theirs).await);
        let _ = backend.interrupt(Some(mine.clone())).await;
        assert!(backend.interrupt(Some(theirs.clone())).await.unwrap_err().contains("403"));
        assert!(backend.send_message(Some(theirs.clone()), "Hi".into(), true).await.is_err());
        let interrupted: Vec<String> = sqlx::query_scalar(
            "SELECT session_id FROM events WHERE kind = 'session.interrupted' \
                AND session_id = ANY($1)",
        )
        .bind([&mine, &theirs])
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(interrupted, std::slice::from_ref(&mine));
        // Nobody relays here, so a session that is followed is waited for.
        let brief = std::time::Duration::from_millis(500);
        assert!(tokio::time::timeout(brief, backend.follow(theirs)).await.is_ok());
        assert!(!backend.permits("another").await, "nor one that does not exist");
    }

    /// A session on a machine, of a user who may speak with it.
    struct Spoken {
        state: AppState,
        ctx: AuthContext,
        session: String,
        machine: Uuid,
    }

    async fn spoken(name: &str) -> Option<Spoken> {
        use cctui_server_kernel::auth::Scope;
        use cctui_server_sessions::routes::daemon::test_support::{
            seed_machine, seed_owned_session,
        };
        let url = crate::routes::gateway::test_db_url(name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let (user_id, machine) = seed_machine(&pool, name).await;
        let session = seed_owned_session(&pool, user_id, machine).await;
        let ctx = AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn].into_iter().collect(),
            expires_at: None,
        };
        Some(Spoken { state: AppState::for_test(pool), ctx, session, machine })
    }

    type Link = (Uuid, tokio::sync::mpsc::Sender<DaemonFrameDown>);

    impl Spoken {
        /// The daemon connects, as its socket's handler sees it.
        async fn link(&self) -> (Link, tokio::sync::mpsc::Receiver<DaemonFrameDown>) {
            use cctui_server_kernel::events::{Actor, Event, kind, record_now};
            let (conn, (tx, rx)) = (Uuid::new_v4(), tokio::sync::mpsc::channel(8));
            self.state.bus.register_exclusive_daemon(self.machine, conn, tx.clone());
            let event =
                Event::new(kind::MACHINE_DAEMON_CONNECTED, Actor::Daemon).machine(self.machine);
            record_now(&self.state.pool, &self.state.bus, event).await.unwrap();
            ((conn, tx), rx)
        }

        async fn say(&self, words: &str) {
            let said = cctui_server_voice::text::spoken_prompt(words, None);
            self.state
                .voice_reply(&self.ctx, &self.session, said, true)
                .await
                .expect("it is heard, link or no link");
        }

        async fn kept(&self) -> i64 {
            sqlx::query_scalar("SELECT count(*) FROM voice_handovers WHERE session_id = $1")
                .bind(&self.session)
                .fetch_one(&self.state.pool)
                .await
                .unwrap()
        }
    }

    fn result_of(command_id: Uuid, ok: bool) -> ServerEvent {
        let command_id = command_id.to_string();
        ServerEvent::CommandResult { command_id, ok, error: None, session_id: None }
    }

    /// The next reply a daemon gets, within the time a link takes to come back.
    async fn next_reply(
        rx: &mut tokio::sync::mpsc::Receiver<DaemonFrameDown>,
    ) -> Option<(Uuid, String)> {
        let brief = std::time::Duration::from_secs(15);
        tokio::time::timeout(brief, async {
            loop {
                let DaemonFrameDown::Command { command, .. } = rx.recv().await? else { continue };
                if let AdapterCommand::Reply { command_id, text, .. } = *command {
                    return Some((command_id?, text));
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    async fn fate_of(
        voice: &mut tokio::sync::broadcast::Receiver<VoiceEvent>,
        user: Uuid,
    ) -> VoiceFate {
        let brief = std::time::Duration::from_secs(20);
        let fate = async {
            loop {
                match voice.recv().await.unwrap() {
                    VoiceEvent::Settled { scope, fate, .. } if scope == user.to_string() => {
                        return fate;
                    }
                    _ => {}
                }
            }
        };
        tokio::time::timeout(brief, fate).await.expect("the user's calls are told")
    }

    #[tokio::test]
    async fn a_message_lost_with_the_link_is_sent_again_and_confirmed_once() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_link_lost").await else { return };
        let ((conn, tx), mut rx) = s.link().await;
        s.say("water the plants").await;
        let (first, _) = next_reply(&mut rx).await.expect("it leaves");
        // The server's connection dies with the message in it.
        s.state.bus.unregister_daemon(s.machine, conn, &tx);
        drop((rx, tx));
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;

        let mut voice = s.state.bus.subscribe_voice();
        let (_link, mut rx) = s.link().await;
        let (again, text) = next_reply(&mut rx).await.expect("it is sent again");
        assert!(text.ends_with("water the plants"), "{text}");
        assert_eq!(again, first, "under the same id, which the daemon knows");
        assert_eq!(s.kept().await, 1, "nobody has confirmed it yet");
        s.state.bus.publish_server(result_of(again, true));
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, VoiceFate::Arrived);
        assert_eq!(s.kept().await, 0);
        assert!(rx.try_recv().is_err(), "and not once more");
    }

    #[tokio::test]
    async fn a_message_lost_with_the_link_still_goes_before_the_next_one() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_order").await else { return };
        let ((conn, tx), mut rx) = s.link().await;
        s.say("first").await;
        next_reply(&mut rx).await.expect("it leaves");
        s.state.bus.unregister_daemon(s.machine, conn, &tx);
        drop((rx, tx));
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let (_link, mut rx) = s.link().await;
        s.say("second").await;
        for words in ["first", "second"] {
            let (id, text) = next_reply(&mut rx).await.expect("it leaves");
            assert!(text.ends_with(words), "in the order they were said: {text}");
            s.state.bus.publish_server(result_of(id, true));
        }
    }

    #[tokio::test]
    async fn a_sign_of_life_is_no_confirmation() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_silent").await else { return };
        let mut voice = s.state.bus.subscribe_voice();
        let (_link, mut rx) = s.link().await;
        s.say("water the plants").await;
        next_reply(&mut rx).await.expect("it leaves");
        sqlx::query("UPDATE machines SET last_seen_at = now() + interval '1 minute' WHERE id = $1")
            .bind(s.machine)
            .execute(&s.state.pool)
            .await
            .unwrap();
        let lost = VoiceFate::Lost { text: "water the plants".into() };
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, lost);
        assert!(rx.try_recv().is_err(), "an older daemon would make it two");
    }

    #[tokio::test]
    async fn a_message_said_while_no_daemon_is_linked_leaves_once_one_is() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_no_link").await else { return };
        s.say("first").await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        s.say("second").await;
        let mut voice = s.state.bus.subscribe_voice();
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, VoiceFate::Waiting);
        let (_link, mut rx) = s.link().await;
        for words in ["first", "second"] {
            let (id, text) = next_reply(&mut rx).await.expect("it leaves");
            assert!(text.ends_with(words), "in the order they were said: {text}");
            s.state.bus.publish_server(result_of(id, true));
        }
    }

    #[tokio::test]
    async fn a_kept_message_is_on_its_way_for_its_own_user_until_it_arrives() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_on_its_way").await else { return };
        let id = store(&s.state.pool, &s.session, "water the plants", None).await.unwrap();
        let (session_id, text) = (s.session.clone(), "water the plants".to_owned());
        let own = OnItsWay { session_id, id, text, instruction: false };
        assert_eq!(on_their_way(&s.state.pool, s.ctx.user_id).await.unwrap(), [own]);
        assert!(on_their_way(&s.state.pool, Uuid::new_v4()).await.unwrap().is_empty());
        forget(&s.state.pool, id).await.unwrap();
        assert!(on_their_way(&s.state.pool, s.ctx.user_id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_message_nobody_takes_goes_back_to_its_user() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_given_back").await else { return };
        let mut voice = s.state.bus.subscribe_voice();
        let said = cctui_server_voice::text::spoken_prompt("water the plants", None);
        let id = store(&s.state.pool, &s.session, &said, None).await.unwrap();
        sqlx::query(
            "UPDATE voice_handovers SET created_at = now() - interval '4 minutes' WHERE id = $1",
        )
        .bind(id)
        .execute(&s.state.pool)
        .await
        .unwrap();
        sweep(&s.state).await;
        let lost = VoiceFate::Lost { text: "water the plants".into() };
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, lost);
        assert_eq!(s.kept().await, 0);
        let field: String =
            sqlx::query_scalar("SELECT text FROM user_drafts WHERE user_id = $1 AND key = $2")
                .bind(s.ctx.user_id)
                .bind(cctui_proto::drafts::composer_draft_key(&s.session))
                .fetch_one(&s.state.pool)
                .await
                .unwrap();
        assert_eq!(field, "water the plants");
    }

    /// The daemon holds a message its agent does not take yet: it is not given back meanwhile, or
    /// the user would send it a second time.
    #[tokio::test]
    async fn a_message_the_daemon_holds_is_waited_for() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_held").await else { return };
        let mut voice = s.state.bus.subscribe_voice();
        let (_link, mut rx) = s.link().await;
        s.say("water the plants").await;
        let (command, _) = next_reply(&mut rx).await.expect("it leaves");
        s.state.bus.publish_voice(VoiceEvent::Held { id: command });
        tokio::time::sleep(RESULT_WAIT + RESULT_LOOK * 2).await;
        assert_eq!(s.kept().await, 1, "still with the daemon");
        s.state.bus.publish_server(result_of(command, true));
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, VoiceFate::Arrived);
    }

    /// No result comes of a held message once its session is stopped or its machine is gone.
    #[tokio::test]
    async fn a_held_message_nobody_can_deliver_goes_back_soon() {
        use cctui_server_kernel::events::{Actor, Event, kind, record_now};
        let _alone = SWEEPS.lock().await;
        for stopped in [true, false] {
            let Some(s) = spoken("voice_held_deserted").await else { return };
            let mut voice = s.state.bus.subscribe_voice();
            let (_link, mut rx) = s.link().await;
            s.say("water the plants").await;
            let (id, _) = next_reply(&mut rx).await.expect("it leaves");
            s.state.bus.publish_voice(VoiceEvent::Held { id });
            if stopped {
                let killed = Event::new(kind::SESSION_KILLED, Actor::User(s.ctx.user_id));
                record_now(&s.state.pool, &s.state.bus, killed.session(&s.session)).await.unwrap();
            } else {
                sqlx::query(
                    "UPDATE machines SET last_seen_at = now() - interval '3 minutes' WHERE id = $1",
                )
                .bind(s.machine)
                .execute(&s.state.pool)
                .await
                .unwrap();
            }
            let given_back =
                tokio::time::timeout(RESULT_WAIT * 3 / 4, fate_of(&mut voice, s.ctx.user_id));
            let lost = VoiceFate::Lost { text: "water the plants".into() };
            assert_eq!(given_back.await.expect("soon"), lost, "stopped: {stopped}");
        }
    }

    #[tokio::test]
    async fn a_message_held_for_long_is_said_to_wait_and_not_given_back() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_held_long").await else { return };
        let mut voice = s.state.bus.subscribe_voice();
        let (_link, mut rx) = s.link().await;
        s.say("water the plants").await;
        let (id, _) = next_reply(&mut rx).await.expect("it leaves");
        s.state.bus.publish_voice(VoiceEvent::Held { id });
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, VoiceFate::Waiting);
        assert_eq!(s.kept().await, 1, "the daemon may still type it");
        s.state.bus.publish_server(result_of(id, true));
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, VoiceFate::Arrived);
    }

    #[tokio::test]
    async fn a_message_the_daemon_refuses_goes_back_at_once() {
        let _alone = SWEEPS.lock().await;
        let Some(s) = spoken("voice_refused").await else { return };
        let mut voice = s.state.bus.subscribe_voice();
        let (_link, mut rx) = s.link().await;
        s.say("water the plants").await;
        let (id, _) = next_reply(&mut rx).await.expect("it leaves");
        s.state.bus.publish_server(result_of(id, false));
        let lost = VoiceFate::Lost { text: "water the plants".into() };
        assert_eq!(fate_of(&mut voice, s.ctx.user_id).await, lost);
        assert!(rx.try_recv().is_err(), "it may have arrived: not twice");
    }

    /// Nothing in this process waits for the message: it was kept by a server
    /// that restarted while the follow-up was starting.
    #[tokio::test]
    async fn a_message_kept_through_a_restart_is_delivered_once() {
        let _alone = SWEEPS.lock().await;
        let Some(url) = crate::routes::gateway::test_db_url("voice_kept") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let state = AppState::for_test(pool.clone());
        let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
            &pool,
            "claude-code",
            "anthropic",
        )
        .await;
        let machine: Uuid = sqlx::query_scalar(
            "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                        SELECT gen_random_uuid(), user_id, 'voice-kept', 'voice-kept-' || id \
                          FROM sessions WHERE id = $1 RETURNING id) \
             UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1 RETURNING m.id",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let op: Uuid = sqlx::query_scalar(
            "INSERT INTO session_followup_ops \
               (idempotency_key, command_id, source_session_id, reason, instruction, \
                archive_source, state) \
             VALUES ('k', gen_random_uuid(), $1, 'auto', '', true, 'pending') RETURNING id",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let kept = store(&pool, &id, "water the plants", Some(op)).await.unwrap();
        sqlx::query(
            "UPDATE voice_handovers SET created_at = now() - interval '1 minute' WHERE id = $1",
        )
        .bind(kept)
        .execute(&pool)
        .await
        .unwrap();
        let kept_still = async || -> bool {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM voice_handovers WHERE id = $1)")
                .bind(kept)
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        sweep(&state).await;
        assert!(kept_still().await, "it waits while the follow-up is starting");

        sqlx::query("UPDATE session_followup_ops SET state = 'failed' WHERE id = $1")
            .bind(op)
            .execute(&pool)
            .await
            .unwrap();
        sweep(&state).await;
        assert!(kept_still().await, "the machine is away: nothing is lost");
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bus.register_daemon(machine, Uuid::new_v4(), tx);
        let daemon = async {
            let (id, text) = next_reply(&mut rx).await.expect("it goes back to the session");
            state.bus.publish_server(result_of(id, true));
            text
        };
        let ((), (), sent) = tokio::join!(sweep(&state), sweep(&state), daemon);
        assert!(sent.contains("water the plants"), "{sent}");
        assert!(rx.try_recv().is_err(), "sent once");
        assert!(!kept_still().await);
    }

    /// Another pod that got the frame and never answered.
    struct Unanswering(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl cctui_server_kernel::bus::Transport for Unanswering {
        async fn forward_daemon(
            &self,
            _: Uuid,
            _: cctui_proto::ws::DaemonFrameDown,
        ) -> Result<(), BusError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(BusError::Unanswered)
        }
        async fn forward_dispatcher(
            &self,
            d: Uuid,
            _: cctui_proto::ws::DispatcherFrameDown,
        ) -> Result<(), BusError> {
            Err(BusError::NoDispatcher(d))
        }
        async fn request_daemon(
            &self,
            m: Uuid,
            _: cctui_server_kernel::bus::DaemonRequest,
        ) -> Result<cctui_server_kernel::bus::DaemonResponse, BusError> {
            Err(BusError::NoDaemon(m))
        }
        async fn request_dispatcher(
            &self,
            d: Uuid,
            _: Uuid,
            _: cctui_proto::ws::DispatcherFrameDown,
        ) -> Result<cctui_proto::ws::DispatcherFrameUp, BusError> {
            Err(BusError::NoDispatcher(d))
        }
        fn relay(&self, _: &cctui_server_kernel::bus::BusEvent) {}
        async fn session_elsewhere(&self, _: &str) -> bool {
            false
        }
    }

    #[tokio::test]
    async fn a_message_another_pod_took_without_answering_waits_for_the_daemons_word() {
        let _alone = SWEEPS.lock().await;
        let Some(url) = crate::routes::gateway::test_db_url("voice_unanswered") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        // A leftover of a run that was killed makes the sweep wait past the one word below.
        sqlx::query("DELETE FROM voice_handovers").execute(&pool).await.unwrap();
        let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
            &pool,
            "claude-code",
            "anthropic",
        )
        .await;
        sqlx::query(
            "WITH m AS (INSERT INTO machines (id, user_id, name, key_hash) \
                        SELECT gen_random_uuid(), user_id, 'voice-lost', 'voice-lost-' || id \
                          FROM sessions WHERE id = $1 RETURNING id) \
             UPDATE sessions SET machine_uuid = m.id FROM m WHERE sessions.id = $1",
        )
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
        let sent = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut state = AppState::for_test(pool.clone());
        state.bus = cctui_server_kernel::bus::Bus::new(Box::new(Unanswering(sent.clone())));
        let id = store(&pool, &id, "water the plants", None).await.unwrap();
        let daemon = async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            sweep(&state).await;
            state.bus.publish_server(result_of(id, true));
        };
        tokio::join!(hand_over(state.clone(), id, Uuid::new_v4()), daemon);
        sweep(&state).await;
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_newest_follow_up_that_replaces_a_session_is_its_heir() {
        let Some(url) = crate::routes::gateway::test_db_url("voice_heir") else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let mut ids = Vec::new();
        for _ in 0..4 {
            let (_, id) = cctui_server_sessions::routes::daemon::test_support::seed_session(
                &pool,
                "claude-code",
                "anthropic",
            )
            .await;
            ids.push(id);
        }
        let follow = |from: usize, to: usize, replaces: bool, state: &'static str| {
            sqlx::query(
                "INSERT INTO session_followup_ops \
                   (idempotency_key, command_id, source_session_id, target_session_id, reason, instruction, \
                    archive_source, state) \
                 VALUES (gen_random_uuid()::text, gen_random_uuid(), $1, $2, 'manual', '', $3, $4)",
            )
            .bind(ids[from].clone())
            .bind(ids[to].clone())
            .bind(replaces)
            .bind(state)
            .execute(&pool)
        };
        assert_eq!(heir(&pool, &ids[0]).await.unwrap(), None);
        let here = Destination::Session(ids[3].clone());
        assert_eq!(destination(&pool, &ids[3], None).await.unwrap(), here);
        follow(3, 3, true, "pending").await.unwrap();
        let op: Uuid =
            sqlx::query_scalar("SELECT id FROM session_followup_ops WHERE source_session_id = $1")
                .bind(&ids[3])
                .fetch_one(&pool)
                .await
                .unwrap();
        for (state, given) in [("pending", Destination::Later), ("failed", here)] {
            sqlx::query("UPDATE session_followup_ops SET state = $2 WHERE id = $1")
                .bind(op)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(destination(&pool, &ids[3], Some(op)).await.unwrap(), given, "{state}");
        }
        follow(0, 1, true, "registered").await.unwrap();
        follow(1, 2, true, "registered").await.unwrap();
        follow(2, 3, false, "registered").await.unwrap();
        for i in [0, 1] {
            sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
                .bind(&ids[i])
                .execute(&pool)
                .await
                .unwrap();
        }
        let kept = Destination::Session(ids[2].clone());
        assert_eq!(destination(&pool, &ids[0], None).await.unwrap(), kept);
        let taken: Uuid =
            sqlx::query_scalar("SELECT id FROM session_followup_ops WHERE source_session_id = $1")
                .bind(&ids[0])
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(destination(&pool, &ids[0], Some(taken)).await.unwrap(), Destination::There);
        let newest = heir(&pool, &ids[0]).await.unwrap().expect("a follow-up");
        assert_eq!((newest.to.id, newest.archived), (ids[2].clone(), true));
        assert_eq!(heir(&pool, &ids[2]).await.unwrap(), None, "a second session, no successor");
        assert!(archived(&pool, &ids[0]).await.unwrap());
        assert!(!archived(&pool, &ids[2]).await.unwrap());
    }
}
