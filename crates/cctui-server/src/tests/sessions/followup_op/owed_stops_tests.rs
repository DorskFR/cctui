use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterCommand, RemoveInitiator};
use cctui_proto::injected::{PEER_MESSAGE, ROOM};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::state_events::Actor;
use cctui_server_sessions::owed_stops::{machine_back, sweep};
use cctui_server_sessions::routes::sessions::{archive_one, kill_session, unarchive_session};
use tokio::sync::mpsc::{Receiver, channel};
use uuid::Uuid;

use super::tests::{Fixture, cleanup, fixture, session, status};

async fn session_of(f: &Fixture, adapter: &str) -> String {
    let id = session(&f.pool, f.user, f.machine).await;
    let source = if adapter == "codex" { "codex-app-server" } else { "" };
    sqlx::query("UPDATE sessions SET adapter_id = $2, metadata = $3 WHERE id = $1")
        .bind(&id)
        .bind(adapter)
        .bind(serde_json::json!({ "source": source }))
        .execute(&f.pool)
        .await
        .unwrap();
    id
}

/// `Actor::System` waits for no undo window: the teardown runs at once.
async fn archive(f: &Fixture, id: &str, initiator: RemoveInitiator) {
    archive_one(&f.state, id, false, initiator, Actor::System).await.unwrap();
    assert_eq!(status(&f.pool, id).await, "archived");
}

async fn owed(f: &Fixture) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT o.session_id FROM owed_stops o JOIN sessions s ON s.id = o.session_id \
          WHERE s.user_id = $1 ORDER BY o.session_id",
    )
    .bind(f.user)
    .fetch_all(&f.pool)
    .await
    .unwrap()
}

/// Every stop the daemon was sent, sorted.
fn stops(frames: &mut Receiver<DaemonFrameDown>) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    while let Ok(DaemonFrameDown::Command { command, .. }) = frames.try_recv() {
        match *command {
            AdapterCommand::Kill { local_id, .. } => out.push((local_id, "kill")),
            AdapterCommand::Remove { local_id, .. } => out.push((local_id, "remove")),
            _ => {}
        }
    }
    out.sort();
    out
}

fn sorted<T: Ord>(mut items: Vec<T>) -> Vec<T> {
    items.sort();
    items
}

/// The machine is heard from again, and has been for longer than a backlog takes.
async fn back(f: &Fixture) {
    sqlx::query("UPDATE machines SET last_seen_at = now() WHERE id = $1")
        .bind(f.machine)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE owed_stops SET reachable_since = now() - interval '2 minutes' \
          WHERE session_id IN (SELECT id FROM sessions WHERE user_id = $1)",
    )
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_archive_that_missed_its_machine_stops_the_session_once_it_is_back() {
    let Some(f) = fixture("owed_stops").await else { return };
    let codex = session_of(&f, "codex").await;
    let goose = session_of(&f, "goose").await;
    let resumed = session_of(&f, "codex").await;
    let undone = session_of(&f, "codex").await;
    let reused = session_of(&f, "codex").await;
    let silent = session_of(&f, "codex").await;
    for id in [&codex, &goose, &resumed, &undone, &reused] {
        archive(&f, id, RemoveInitiator::User).await;
    }
    archive(&f, &silent, RemoveInitiator::Automatic).await;
    let noted = [&codex, &goose, &resumed, &undone, &reused].map(Clone::clone).to_vec();
    assert_eq!(owed(&f).await, sorted(noted), "a sweep's archive owes nothing");

    let resume = AdapterCommand::Resume {
        local_id: resumed.clone(),
        working_dir: None,
        env: std::collections::BTreeMap::new(),
        command_id: None,
    };
    let wake = async || {
        let id = Uuid::new_v4();
        cctui_server_sessions::ws::send_tracked(&f.state, &resumed, id, resume.clone()).await
    };
    assert!(wake().await.is_err(), "the machine is still away");
    let undo =
        unarchive_session(State(f.state.clone()), Extension(f.ctx.clone()), Path(undone.clone()));
    assert_eq!(undo.await.unwrap(), StatusCode::NO_CONTENT);
    sqlx::query("UPDATE sessions SET status = 'new' WHERE id = $1")
        .bind(&reused)
        .execute(&f.pool)
        .await
        .unwrap();
    archive(&f, &reused, RemoveInitiator::Automatic).await;

    let left = sorted(vec![codex.clone(), goose.clone(), resumed.clone()]);
    sweep(&f.state).await;
    assert_eq!(owed(&f).await, left, "kept while the machine is away");

    let (tx, mut frames) = channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    sqlx::query("UPDATE machines SET last_seen_at = now() WHERE id = $1")
        .bind(f.machine)
        .execute(&f.pool)
        .await
        .unwrap();
    sweep(&f.state).await;
    sweep(&f.state).await;
    assert!(stops(&mut frames).is_empty(), "its backlog comes first");
    assert!(wake().await.is_ok(), "now it goes on, and owes nothing");
    assert!(matches!(frames.try_recv(), Ok(DaemonFrameDown::Command { .. })));
    back(&f).await;
    machine_back(&f.pool, f.machine).await;
    sweep(&f.state).await;
    assert!(stops(&mut frames).is_empty(), "a new connection has a backlog of its own");
    back(&f).await;
    sweep(&f.state).await;
    assert_eq!(stops(&mut frames), sorted(vec![(codex, "kill"), (goose, "kill")]));
    assert!(owed(&f).await.is_empty());
    sweep(&f.state).await;
    assert!(stops(&mut frames).is_empty(), "sent once");

    let direct = session_of(&f, "codex").await;
    archive(&f, &direct, RemoveInitiator::User).await;
    assert_eq!(stops(&mut frames), [(direct, "remove")]);
    assert!(owed(&f).await.is_empty(), "nothing is owed when the machine was there");
    cleanup(&f).await;
}

/// Archived from the phone while the laptop is away, and used on at its
/// terminal: no late stop may end that.
#[tokio::test]
async fn a_late_stop_never_meets_a_session_its_person_goes_on_with() {
    let Some(f) = fixture("owed_stops_used").await else { return };
    let claude = f.source.clone();
    let watched = session_of(&f, "codex").await;
    sqlx::query("UPDATE sessions SET metadata = $2 WHERE id = $1")
        .bind(&watched)
        .bind(serde_json::json!({ "source": "codex-log-tail" }))
        .execute(&f.pool)
        .await
        .unwrap();
    let (codex, opencode) = (session_of(&f, "codex").await, session_of(&f, "opencode").await);
    let (told, asked) = (session_of(&f, "codex").await, session_of(&f, "goose").await);
    for id in [&claude, &watched, &codex, &opencode, &told, &asked] {
        archive(&f, id, RemoveInitiator::User).await;
    }
    let noted = sorted(vec![codex.clone(), opencode.clone(), told.clone(), asked.clone()]);
    assert_eq!(owed(&f).await, noted, "a session with a terminal of its own is owed nothing");

    // What was typed meanwhile arrives with the machine.
    for (id, payload) in [
        (&codex, serde_json::json!({ "type": "userMessage", "text": "go on" })),
        (&opencode, serde_json::json!({ "role": "user", "text": "go on" })),
        (
            &told,
            serde_json::json!({ "type": "userMessage", "content": [{ "type": "text",
                "text": format!("<{PEER_MESSAGE} from=\"x\">done</{PEER_MESSAGE}>") }] }),
        ),
        (&asked, serde_json::json!({ "role": "user", "text": format!("<{ROOM}>hi</{ROOM}>") })),
    ] {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
             VALUES ($1, 'message', $2, now() + interval '1 second')",
        )
        .bind(id)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
    }
    let (tx, mut frames) = channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    back(&f).await;
    sweep(&f.state).await;
    let expected = sorted(vec![(told, "kill"), (asked, "kill")]);
    assert_eq!(stops(&mut frames), expected, "another session or a room is no person");
    assert!(owed(&f).await.is_empty(), "the archive no longer stands for a stop");
    cleanup(&f).await;
}

#[tokio::test]
async fn a_kill_that_reaches_no_machine_says_so() {
    let Some(f) = fixture("kill_away").await else { return };
    let kill = async || {
        kill_session(State(f.state.clone()), Extension(f.ctx.clone()), Path(f.source.clone()))
            .await
            .map_err(|e| e.status())
    };
    assert_eq!(kill().await, Err(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(status(&f.pool, &f.source).await, "active", "the row stays as it was");
    let killed = async || -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE session_id = $1 AND kind = 'session.killed'",
        )
        .bind(&f.source)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    assert_eq!(killed().await, 0, "it may resume itself, and nobody reads that it was killed");
    let set = async |status: &str, reason: Option<&str>| {
        sqlx::query(
            "UPDATE sessions SET status = $2, end_reason = $3, \
                    ended_at = CASE WHEN $3::text IS NOT NULL THEN now() END WHERE id = $1",
        )
        .bind(&f.source)
        .bind(status)
        .bind(reason)
        .execute(&f.pool)
        .await
        .unwrap();
    };
    for lost in ["daemon_lost", "machine_offline"] {
        set("ended", Some(lost)).await;
        assert_eq!(kill().await, Err(StatusCode::SERVICE_UNAVAILABLE), "{lost}");
        assert_eq!(status(&f.pool, &f.source).await, "ended", "{lost}");
    }
    let revoke = async |at: &str| {
        sqlx::query("UPDATE machines SET revoked_at = $2::text::timestamptz WHERE id = $1")
            .bind(f.machine)
            .bind(Some(at).filter(|at| !at.is_empty()))
            .execute(&f.pool)
            .await
            .unwrap();
    };
    revoke("now").await;
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT), "that machine never comes back");
    revoke("").await;
    set("queued", None).await;
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT), "it never started");
    set("active", None).await;

    let (tx, mut frames) = channel(16);
    let conn = Uuid::new_v4();
    f.state.bus.register_daemon(f.machine, conn, tx.clone());
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT));
    assert_eq!(stops(&mut frames), [(f.source.clone(), "kill")]);
    assert_eq!(status(&f.pool, &f.source).await, "inactive");

    f.state.bus.unregister_daemon(f.machine, conn, &tx);
    set("ended", Some("completed")).await;
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT), "nothing is left to stop");
    cleanup(&f).await;
}
