use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::bus::{BusError, VoiceEvent};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::lending::{At, Loan, News, Ticket};
use cctui_server_sessions::routes::daemon::events::relay::on_relay_event;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::Source;
use super::claim::LaneFilter;
use super::deliver::deliver_due;
use super::store::{NewEvent, insert_event, session_lane};
use super::verdict::{REFUSED, UNCONFIRMED, mark_unconfirmed};
use crate::state::AppState;

async fn replica(name: &str) -> Option<AppState> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some(AppState::for_test(pool))
}

struct Fixture {
    state: AppState,
    owner: Uuid,
    machine: Uuid,
    session: String,
    lane: Uuid,
    daemon: Receiver<DaemonFrameDown>,
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    status: String,
    verdict: Option<String>,
    attempts: i32,
    last_error: Option<String>,
}

impl Fixture {
    async fn seed(name: &str) -> Option<Self> {
        let state = replica(name).await?;
        let pool = state.pool.clone();
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(owner)
            .bind(format!("verdict-{owner}"))
            .bind(format!("hv-{owner}"))
            .execute(&pool)
            .await
            .unwrap();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(owner)
            .bind(format!("mkv-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        let session = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, tempo) VALUES ($1, $2, $3, $4, '/w', 'inactive', 'claude-code', 'idle')",
        )
        .bind(&session)
        .bind(machine.to_string())
        .bind(machine)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
        let lane = session_lane(&pool, owner, &session).await.unwrap();
        insert_event(
            &pool,
            &NewEvent {
                lane_id: lane,
                user_id: owner,
                source: Source::N8n,
                source_id: Some(&Uuid::new_v4().to_string()),
                body: "ticket moved",
                payload: None,
                not_before: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
        let (tx, daemon) = tokio::sync::mpsc::channel(8);
        state.bus.register_daemon(machine, Uuid::new_v4(), tx);
        Some(Self { state, owner, machine, session, lane, daemon })
    }

    async fn deliver(&self) {
        deliver_due(&self.state, 1, LaneFilter { lane: Some(self.lane), machine: None }).await;
    }

    fn handed(&mut self) -> Option<(Uuid, Uuid)> {
        let Ok(DaemonFrameDown::Command { command, .. }) = self.daemon.try_recv() else {
            return None;
        };
        match *command {
            AdapterCommand::Reply { command_id, turn_id, .. } => command_id.zip(turn_id),
            _ => None,
        }
    }

    async fn row(&self) -> Row {
        let (status, verdict, attempts, last_error) = sqlx::query_as(
            "SELECT status, delivery_verdict, attempts, last_error FROM inbox_events \
             WHERE lane_id = $1",
        )
        .bind(self.lane)
        .fetch_one(&self.state.pool)
        .await
        .unwrap();
        Row { status, verdict, attempts, last_error }
    }

    async fn verdict_on(&self, replica: &AppState, command_id: Uuid, ok: bool) {
        let error = (!ok).then(|| "session not running".to_owned());
        let event = AdapterEvent::CommandResult { command_id, ok, error };
        on_relay_event(replica, self.machine, self.owner, event).await;
    }

    async fn exec(&self, sql: &'static str) {
        sqlx::query(sql).bind(self.lane).execute(&self.state.pool).await.unwrap();
    }

    async fn turn_claimed(&self, turn: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatched_turns WHERE session_id = $1 AND turn_id = $2)",
        )
        .bind(&self.session)
        .bind(turn)
        .fetch_one(&self.state.pool)
        .await
        .unwrap()
    }
}

const DUE_NOW: &str = "UPDATE inbox_events SET next_attempt_at = now() WHERE lane_id = $1";

#[tokio::test]
async fn an_idle_working_session_receives_its_due_timer_once() {
    let Some(mut lane) = Fixture::seed("inbox_finished_turn_wake").await else { return };
    lane.exec(
        "UPDATE inbox_events e SET source = 'timer', parent_session_id = l.session_id
         FROM inbox_lanes l WHERE e.lane_id = l.id AND l.id = $1",
    )
    .await;
    let pool = &lane.state.pool;
    sqlx::query("UPDATE sessions SET agent_state = 'working' WHERE id = $1")
        .bind(&lane.session)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload)
         VALUES ($1, 'tool_use', '{\"type\":\"tool_result\"}')",
    )
    .bind(&lane.session)
    .execute(pool)
    .await
    .unwrap();
    lane.deliver().await;
    assert!(lane.handed().is_none(), "an idle sample between tools is not a turn end");

    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload)
         VALUES ($1, 'message', '{\"role\":\"turn_annotation\",\"annotation\":\"turn_duration\"}')",
    )
    .bind(&lane.session)
    .execute(&lane.state.pool)
    .await
    .unwrap();
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the wake reached the daemon");
    lane.verdict_on(&lane.state, command, true).await;
    lane.deliver().await;

    assert!(lane.handed().is_none(), "the delivered wake is not sent again");
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.attempts), ("delivered", 0));
}

#[tokio::test]
async fn a_refused_reply_goes_back_to_retry_and_releases_its_turn() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_refused").await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"));
    assert!(lane.turn_claimed(turn).await);

    lane.verdict_on(&lane.state, command, false).await;
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict, row.attempts),
        ("pending", None, 1),
        "a refused reply is a failed attempt, not a delivery"
    );
    assert_eq!(row.last_error.as_deref(), Some("session not running"));
    assert!(!lane.turn_claimed(turn).await, "the dedupe claim is released");

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (again, same_turn) = lane.handed().expect("the retry is dispatched, not deduped");
    assert_eq!(same_turn, turn, "the retry keeps its turn");
    assert_ne!(again, command);
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"));
}

/// Another server that holds the connection: it passes the frame on and answers too late.
struct Late(tokio::sync::mpsc::UnboundedSender<DaemonFrameDown>);

#[async_trait::async_trait]
impl cctui_server_kernel::bus::Transport for Late {
    async fn forward_daemon(&self, _: Uuid, frame: DaemonFrameDown) -> Result<(), BusError> {
        self.0.send(frame).unwrap();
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

fn reply_in(frame: DaemonFrameDown) -> (Uuid, Uuid) {
    let DaemonFrameDown::Command { command, .. } = frame else { panic!("not a command") };
    match *command {
        AdapterCommand::Reply { command_id, turn_id, .. } => command_id.zip(turn_id).unwrap(),
        other => panic!("not a reply: {other:?}"),
    }
}

/// The daemon knows a repeat by its command: under another one the agent reads it twice.
#[tokio::test]
async fn a_reply_another_server_took_without_answering_goes_out_again_as_the_same_one() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_unanswered").await else { return };
    let (tx, mut elsewhere) = tokio::sync::mpsc::unbounded_channel();
    let own_bus = lane.state.bus.clone();
    lane.state.bus = cctui_server_kernel::bus::Bus::new(Box::new(Late(tx)));
    lane.deliver().await;
    let (command, turn) = reply_in(elsewhere.try_recv().expect("the other server took it"));
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.attempts), ("pending", 1));

    lane.state.bus = own_bus;
    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let again = lane.handed().expect("sent again");
    assert_eq!(again, (command, turn));

    // Its daemon restarted in the middle of it and never takes that one again.
    lane.verdict_on(&lane.state, command, false).await;
    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (other, same_turn) = lane.handed().expect("and again");
    assert_ne!(other, command);
    assert_eq!(same_turn, turn);
    lane.verdict_on(&lane.state, other, true).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));
}

/// The daemon may have had the first words: under their command it would not give out the new ones.
#[tokio::test]
async fn a_scheduled_message_edited_after_a_failed_send_goes_out_as_a_new_one() {
    use crate::host_tests::key_management_tx::{call, key};
    use cctui_server_kernel::auth::Scope;
    let Some(mut lane) = Fixture::seed("inbox_verdict_edited").await else { return };
    // It goes out under what its author may do.
    let rights = [Scope::Read, Scope::Spawn];
    let mut conn = lane.state.pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, lane.owner, &rights)
        .await
        .unwrap();
    lane.exec(
        "UPDATE inbox_events SET source = 'human', payload = '{\"kind\": \"scheduled_message\"}' \
         WHERE lane_id = $1",
    )
    .await;
    let (tx, mut elsewhere) = tokio::sync::mpsc::unbounded_channel();
    let own_bus = lane.state.bus.clone();
    lane.state.bus = cctui_server_kernel::bus::Bus::new(Box::new(Late(tx)));
    lane.deliver().await;
    let row = lane.row().await;
    let (command, _) = reply_in(elsewhere.try_recv().unwrap_or_else(|_| panic!("{row:?}")));
    assert_eq!(row.status, "pending");
    lane.state.bus = own_bus;

    let id: Uuid = sqlx::query_scalar("SELECT id FROM inbox_events WHERE lane_id = $1")
        .bind(lane.lane)
        .fetch_one(&lane.state.pool)
        .await
        .unwrap();
    let token = key(&lane.state.pool, lane.owner, &rights).await.token;
    let uri = format!("/sessions/{}/messages/scheduled/{id}", lane.session);
    let edit = async |body: &str| {
        let words = Some(serde_json::json!({ "body": body }));
        let (state, token, uri) = (lane.state.clone(), token.clone(), uri.clone());
        call(state, token, axum::http::Method::PATCH, uri, words).await.0
    };
    let stamped = async || -> Option<Uuid> {
        sqlx::query_scalar("SELECT command_id FROM inbox_events WHERE lane_id = $1")
            .bind(lane.lane)
            .fetch_one(&lane.state.pool)
            .await
            .unwrap()
    };
    assert_eq!(edit("ticket moved").await, axum::http::StatusCode::NO_CONTENT);
    assert_eq!(stamped().await, Some(command), "the same words are the same message");
    assert_eq!(edit("ticket moved back").await, axum::http::StatusCode::NO_CONTENT);

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (other, _) = lane.handed().expect("the new words go out");
    assert_ne!(other, command);
}

#[tokio::test]
async fn a_new_batch_takes_no_command_of_an_old_one_over() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_new_batch").await else { return };
    let old = Uuid::new_v4();
    sqlx::query("UPDATE inbox_events SET command_id = $2 WHERE lane_id = $1")
        .bind(lane.lane)
        .bind(old)
        .execute(&lane.state.pool)
        .await
        .unwrap();
    lane.deliver().await;
    let (command, _) = lane.handed().expect("delivered");
    assert_ne!(command, old, "the daemon would take it for what it had before");
}

/// A message sent from the page belongs to no inbox batch. Refused by the daemon, its retry under
/// the same turn has to be dispatched, not acked as a duplicate.
#[tokio::test]
async fn a_refused_message_of_a_client_releases_its_turn() {
    use cctui_server_sessions::turn_dedupe::{Claim, claim, confirm};
    let Some(lane) = Fixture::seed("client_verdict_refused").await else { return };
    let (turn, command) = (Uuid::new_v4(), Uuid::new_v4());
    let pool = &lane.state.pool;
    let Claim::Granted { token } = claim(pool, &lane.session, turn).await.unwrap() else {
        panic!("a new turn is granted");
    };
    confirm(pool, &lane.session, turn, token, command).await.unwrap();
    assert!(lane.turn_claimed(turn).await);

    lane.verdict_on(&lane.state, command, false).await;
    assert!(!lane.turn_claimed(turn).await, "the retry reaches the daemon");
}

#[tokio::test]
async fn a_reply_with_no_verdict_is_marked_unconfirmed_and_not_resent() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_unconfirmed").await else { return };
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the reply reached the daemon");

    mark_unconfirmed(&lane.state.pool).await.unwrap();
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"), "inside the bound");

    lane.exec(
        "UPDATE inbox_events SET delivered_at = now() - interval '11 minutes' WHERE lane_id = $1",
    )
    .await;
    mark_unconfirmed(&lane.state.pool).await.unwrap();
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.last_error.as_deref()),
        ("delivered", Some("unconfirmed"), Some(UNCONFIRMED))
    );

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    assert!(lane.handed().is_none(), "an unconfirmed reply is never resent");
    assert_eq!(lane.row().await.verdict.as_deref(), Some("unconfirmed"));

    lane.verdict_on(&lane.state, command, true).await;
    let row = lane.row().await;
    assert_eq!((row.verdict.as_deref(), row.last_error), (Some("confirmed"), None));
}

/// Whatever a server sent into a connection that was dead goes out again on the next one, once and
/// under its id.
#[tokio::test]
async fn a_reply_lost_with_its_connection_goes_out_again_as_the_same_one() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_dead_link").await else { return };
    let state = lane.state.clone();
    let pool = state.pool.clone();
    let sweep = async || cctui_server_sessions::unanswered::sweep(&state).await;
    lane.deliver().await;
    let sent = lane.handed().expect("written into the dead connection");
    let connected = async |ago: &str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO events (kind, machine_id, actor, summary, occurred_at) \
             VALUES ('machine.daemon_connected', $1, 'daemon', 'x', now() - interval '{ago}')"
        )))
        .bind(lane.machine)
        .execute(&pool)
        .await
        .unwrap();
    };
    let purge = async |on: Option<bool>| {
        sqlx::query("UPDATE machines SET session_purge = $2 WHERE id = $1")
            .bind(lane.machine)
            .bind(on)
            .execute(&pool)
            .await
            .unwrap();
    };
    connected("1 hour").await;
    purge(Some(true)).await;
    let mut daemon = std::mem::replace(&mut lane.daemon, tokio::sync::mpsc::channel(1).1);
    let mut handed = || loop {
        match daemon.try_recv().ok()? {
            DaemonFrameDown::Lent { .. } => {}
            frame => return Some(reply_in(frame)),
        }
    };
    sweep().await;
    assert_eq!(handed(), None, "the connection it went into is the newest");

    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    connected("0 seconds").await;
    purge(None).await;
    sweep().await;
    assert_eq!(handed(), None, "this daemon would give it to the agent twice");
    purge(Some(true)).await;
    // The person has allowed something since.
    let at = At { machine: lane.machine, app: "osprey".into() };
    let user_id = Uuid::new_v4();
    let (id, name, text) = (Uuid::new_v4(), "S".to_owned(), "Yes, send it.".to_owned());
    let session_id = lane.session.clone();
    let loan = Loan { id, ticket: Ticket::new(), user_id, session_id, name, call: false };
    for news in [
        News::Here { at: at.clone(), user_id },
        News::Lent { at: at.clone(), loan },
        News::Words { at: at.clone(), loan: id, n: 1, key: "m".into(), text, there: true },
    ] {
        state.bus.publish_voice(VoiceEvent::Lending(Box::new(news)));
    }
    let heard = || {
        let words = state.bus.lending().orders(&at, 0).1;
        words.into_iter().map(|w| w.text).collect::<Vec<_>>()
    };
    assert_eq!(heard(), ["Yes, send it."]);
    sweep().await;
    assert_eq!(handed(), Some(sent), "the machine is back");
    assert_eq!(heard(), ["Yes, send it.", ""], "it isn't said to what comes again");
    sweep().await;
    assert_eq!(handed(), None, "once for each connection");

    lane.verdict_on(&lane.state, sent.0, true).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    connected("0 seconds").await;
    sweep().await;
    assert_eq!(handed(), None, "it was answered");
}

#[tokio::test]
async fn an_accepted_reply_is_confirmed_delivered() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_accepted").await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&lane.state, command, true).await;
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.attempts),
        ("delivered", Some("confirmed"), 0)
    );
    assert!(lane.turn_claimed(turn).await, "a delivered turn stays deduped");

    lane.exec(
        "UPDATE inbox_events SET delivered_at = now() - interval '1 hour' WHERE lane_id = $1",
    )
    .await;
    mark_unconfirmed(&lane.state.pool).await.unwrap();
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));

    let stranger = Uuid::new_v4();
    let event = AdapterEvent::CommandResult { command_id: command, ok: false, error: None };
    on_relay_event(&lane.state, stranger, lane.owner, event).await;
    assert_eq!(lane.row().await.status, "delivered", "another machine cannot reopen it");
}

#[tokio::test]
async fn a_verdict_landing_on_another_replica_settles_the_row() {
    let name = "inbox_verdict_other_replica";
    let Some(mut lane) = Fixture::seed(name).await else { return };
    let Some(other) = replica(name).await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&other, command, false).await;
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.attempts), ("pending", 1));
    assert!(!lane.turn_claimed(turn).await);
    assert!(
        lane.state.pending_commands().contains_key(&command),
        "the sending replica's memory played no part"
    );

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (again, _) = lane.handed().expect("redelivered");
    lane.verdict_on(&other, again, true).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));
}

#[tokio::test]
async fn a_refusal_that_beats_the_settle_still_sends_the_batch_back() {
    let Some(lane) = Fixture::seed("inbox_verdict_before_settle").await else { return };
    let pool = &lane.state.pool;
    let events = super::claim::claim_batch(pool, lane.lane).await.unwrap();
    let batch = events[0].held();
    let reply = super::verdict::Reply { text: "hi".into(), ask_picks: None };
    let (command, sent) = super::verdict::dispatch(&lane.state, &lane.session, batch, reply).await;
    sent.unwrap();

    lane.verdict_on(&lane.state, command, false).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("refused"));

    let retry = super::verdict::settle_sent(pool, batch, &lane.session, command).await.unwrap();
    assert!(retry.is_some());
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.attempts, row.last_error.as_deref()),
        ("pending", 1, Some(REFUSED))
    );
}

#[tokio::test]
async fn the_owner_hears_of_a_batch_the_daemon_refused_for_the_last_time() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_dead_notice").await else { return };
    lane.exec("UPDATE inbox_events SET attempts = 10 WHERE lane_id = $1").await;
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&lane.state, command, false).await;

    assert_eq!(lane.row().await.status, "dead");
    let mut bodies: Vec<String> = Vec::new();
    for _ in 0..100 {
        bodies = sqlx::query_scalar(
            "SELECT body FROM notifications WHERE user_id = $1 AND kind = 'inbox_stuck'",
        )
        .bind(lane.owner)
        .fetch_all(&lane.state.pool)
        .await
        .unwrap();
        if !bodies.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(matches!(&bodies[..], [one] if one.contains("session not running")), "{bodies:?}");
}
