use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterCommand, RemoveInitiator};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::state_events::Actor;
use cctui_server_sessions::owed_stops::sweep;
use cctui_server_sessions::routes::sessions::{archive_one, kill_session, unarchive_session};
use tokio::sync::mpsc::{Receiver, channel};
use uuid::Uuid;

use super::tests::{Fixture, cleanup, fixture, session, status};

async fn session_of(f: &Fixture, adapter: &str) -> String {
    let id = session(&f.pool, f.user, f.machine).await;
    sqlx::query("UPDATE sessions SET adapter_id = $2 WHERE id = $1")
        .bind(&id)
        .bind(adapter)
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

#[tokio::test]
async fn an_archive_that_missed_its_machine_stops_the_session_once_it_is_back() {
    let Some(f) = fixture("owed_stops").await else { return };
    let claude = f.source.clone();
    let codex = session_of(&f, "codex").await;
    let resumed = session_of(&f, "codex").await;
    let undone = session_of(&f, "codex").await;
    let reused = session_of(&f, "codex").await;
    let silent = session_of(&f, "codex").await;
    for id in [&claude, &codex, &resumed, &undone, &reused] {
        archive(&f, id, RemoveInitiator::User).await;
    }
    archive(&f, &silent, RemoveInitiator::Automatic).await;
    let noted = [&claude, &codex, &resumed, &undone, &reused].map(Clone::clone).to_vec();
    assert_eq!(owed(&f).await, sorted(noted), "a sweep's archive owes nothing");

    let resume = AdapterCommand::Resume {
        local_id: resumed.clone(),
        working_dir: None,
        env: std::collections::BTreeMap::new(),
        command_id: None,
    };
    let sent =
        cctui_server_sessions::ws::send_tracked(&f.state, &resumed, Uuid::new_v4(), resume).await;
    assert!(sent.is_err(), "the machine is still away");
    let undo =
        unarchive_session(State(f.state.clone()), Extension(f.ctx.clone()), Path(undone.clone()));
    assert_eq!(undo.await.unwrap(), StatusCode::NO_CONTENT);
    sqlx::query("UPDATE sessions SET status = 'new' WHERE id = $1")
        .bind(&reused)
        .execute(&f.pool)
        .await
        .unwrap();
    archive(&f, &reused, RemoveInitiator::Automatic).await;
    sqlx::query(
        "UPDATE owed_stops SET noted_at = now() - interval '1 minute' \
          WHERE session_id IN (SELECT id FROM sessions WHERE user_id = $1)",
    )
    .bind(f.user)
    .execute(&f.pool)
    .await
    .unwrap();

    sweep(&f.state).await;
    let left = vec![claude.clone(), codex.clone()];
    assert_eq!(owed(&f).await, sorted(left), "kept while the machine is away");

    let (tx, mut frames) = channel(16);
    f.state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    sweep(&f.state).await;
    assert_eq!(stops(&mut frames), sorted(vec![(claude, "kill"), (codex, "remove")]));
    assert!(owed(&f).await.is_empty());
    sweep(&f.state).await;
    assert!(stops(&mut frames).is_empty(), "sent once");

    let direct = session_of(&f, "codex").await;
    archive(&f, &direct, RemoveInitiator::User).await;
    assert_eq!(stops(&mut frames), [(direct, "remove")]);
    assert!(owed(&f).await.is_empty(), "nothing is owed when the machine was there");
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

    let (tx, mut frames) = channel(16);
    let conn = Uuid::new_v4();
    f.state.bus.register_daemon(f.machine, conn, tx.clone());
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT));
    assert_eq!(stops(&mut frames), [(f.source.clone(), "kill")]);
    assert_eq!(status(&f.pool, &f.source).await, "inactive");

    f.state.bus.unregister_daemon(f.machine, conn, &tx);
    sqlx::query("UPDATE sessions SET ended_at = now() WHERE id = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(kill().await, Ok(StatusCode::NO_CONTENT), "nothing is left to stop");
    cleanup(&f).await;
}
