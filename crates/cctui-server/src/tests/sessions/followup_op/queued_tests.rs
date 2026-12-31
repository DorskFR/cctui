use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::adapter::AdapterCommand;
use cctui_proto::api::followup::FollowupState;
use cctui_proto::ws::{DaemonFrameDown, ServerEvent};
use cctui_server_sessions::inbox::claim::LaneFilter;
use cctui_server_sessions::store::sessions::SessionRowStatus;
use sqlx::PgPool;
use uuid::Uuid;

use super::tests::{Fixture, cleanup, fixture, followup_events, request, status};
use super::{load, op_by_key, settle, start};

async fn queued_rows(pool: &PgPool, machine: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT id FROM sessions WHERE machine_uuid = $1 AND status = 'queued' ORDER BY id",
    )
    .bind(machine)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn attach_to_source(f: &Fixture, name: &str, bytes: &'static [u8]) -> String {
    cctui_server_sessions::routes::attachments::record_uploads::<crate::state::AppState>(
        &f.pool,
        &f.source,
        &[cctui_server_sessions::uploads::RawUpload {
            name: name.to_owned(),
            bytes: bytes.into(),
            content_type: Some("text/plain".into()),
            stored: None,
        }],
        &[],
    )
    .await
    .unwrap();
    format!("/tmp/cctui-uploads/{}/{name}", f.source)
}

#[tokio::test]
async fn a_cold_followup_to_an_offline_machine_is_queued_not_failed() {
    let Some(f) = fixture("followup_op_offline_queues").await else { return };
    let path = attach_to_source(&f, "notes.txt", b"carry me").await;
    let instruction = format!("fix the flaky test\n\nAttached file: {path}");
    let mut rx = f.state.bus.subscribe_server();

    let (code, res) =
        start(&f.state, &f.ctx, &f.source, &request("k1", &instruction)).await.unwrap();

    assert_eq!((code, res.state), (StatusCode::ACCEPTED, FollowupState::Queued));
    assert!(res.error.is_none() && res.to.is_none());
    let queued = res.queued_session_id.clone().expect("the queued session is named");
    assert_eq!(queued_rows(&f.pool, f.machine).await, vec![queued.clone()]);
    let op = load(&f.pool, res.followup_id).await.unwrap().unwrap();
    assert_eq!(
        (op.state(), op.queued_session_id.as_deref()),
        (FollowupState::Queued, Some(&*queued))
    );
    assert!(followup_events(&mut rx).is_empty(), "a queued follow-up has not failed");
    assert_eq!(status(&f.pool, &f.source).await, "active");

    let (req, files, _) = cctui_server_sessions::routes::spawn::stored_spawn(
        &f.state,
        &queued,
        SessionRowStatus::Queued,
    )
    .await
    .unwrap();
    assert_eq!(req.parent_session_id.as_deref(), Some(f.source.as_str()));
    assert_eq!(req.relation.as_deref(), Some(cctui_server_sessions::followup::RELATION));
    assert!(req.prompt.as_deref().is_some_and(|p| p.contains("fix the flaky test")));
    assert!(files.iter().any(|file| file.name == "notes.txt"), "the attachment waits with it");
    cleanup(&f).await;
}

#[tokio::test]
async fn pressing_send_again_on_a_queued_followup_queues_nothing_more() {
    let Some(f) = fixture("followup_op_offline_idempotent").await else { return };

    let (_, first) = start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    let (again_code, again) =
        start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    let (busy_code, busy) =
        start(&f.state, &f.ctx, &f.source, &request("k2", "else")).await.unwrap();

    assert_eq!(again_code, StatusCode::OK);
    assert_eq!((again.followup_id, again.state), (first.followup_id, FollowupState::Queued));
    assert_eq!(again.queued_session_id, first.queued_session_id);
    assert_eq!(busy_code, StatusCode::CONFLICT, "a queued follow-up holds its source");
    assert_eq!(busy.followup_id, first.followup_id);
    assert!(op_by_key(&f.pool, &f.source, "k2").await.unwrap().is_none());
    assert_eq!(queued_rows(&f.pool, f.machine).await.len(), 1, "one queued spawn only");
    cleanup(&f).await;
}

#[tokio::test]
async fn the_queued_followup_launches_on_reconnect_and_supersedes_its_source() {
    let Some(f) = fixture("followup_op_offline_reconnect").await else { return };
    let (_, res) = start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    assert!(res.queued_session_id.is_some());
    let before = load(&f.pool, res.followup_id).await.unwrap().unwrap();
    let mut events = f.state.bus.subscribe_server();

    let daemon =
        cctui_server_sessions::routes::fs::answer_list_dirs(&f.state, f.machine, Ok(Vec::new()));
    cctui_server_sessions::inbox::deliver::deliver_due(
        &f.state,
        10,
        LaneFilter { lane: None, machine: Some(f.machine) },
    )
    .await;

    let mut rx = daemon.await.unwrap();
    let Some(DaemonFrameDown::Command { command, .. }) = rx.recv().await else {
        panic!("expected the queued spawn")
    };
    let AdapterCommand::Spawn { spec, .. } = *command else { panic!("expected a spawn") };
    assert!(spec.prompt.as_deref().is_some_and(|p| p.contains("go on")));
    assert_eq!(spec.name.as_deref(), Some("triage 2"));
    assert!(queued_rows(&f.pool, f.machine).await.is_empty(), "the queued row is gone");

    let op = load(&f.pool, res.followup_id).await.unwrap().unwrap();
    assert_eq!(op.state(), FollowupState::Pending);
    assert_ne!(op.command_id, before.command_id, "the launch has its own command");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM machine_launches WHERE command_id = $1")
            .bind(op.command_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(recorded, 1, "the launch is recorded under the op's new command id");
    let to = op.target_session_id.clone().expect("claude pre-mints the follow-up's id");

    super::tests::session_with_id(&f.pool, &to, f.user, f.machine).await;
    cctui_server_sessions::followup::claim_intent(&f.pool, &to, Some(&to)).await;
    assert!(settle(&f.state, op.id).await.unwrap());

    assert_eq!(status(&f.pool, &f.source).await, "archived");
    let (parent, relation): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT parent_id, metadata->>'relation' FROM sessions WHERE id = $1")
            .bind(&to)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(parent.as_deref(), Some(f.source.as_str()), "the thread links to its source");
    assert_eq!(relation.as_deref(), Some(cctui_server_sessions::followup::RELATION));
    let fired = followup_events(&mut events);
    assert!(
        matches!(
            fired.as_slice(),
            [ServerEvent::SessionSuperseded { followup_id, from, to: got, archived: true, .. }]
                if *followup_id == op.id && *from == f.source && *got == to
        ),
        "{fired:?}"
    );
    cleanup(&f).await;
}

#[tokio::test]
async fn cancelling_the_queued_spawn_fails_its_followup() {
    let Some(f) = fixture("followup_op_offline_cancel").await else { return };
    let (_, res) = start(&f.state, &f.ctx, &f.source, &request("k1", "go on")).await.unwrap();
    let queued = res.queued_session_id.clone().unwrap();
    let mut rx = f.state.bus.subscribe_server();

    cctui_server_sessions::routes::spawn::discard_draft(State(f.state.clone()), Path(queued))
        .await
        .unwrap();

    let op = load(&f.pool, res.followup_id).await.unwrap().unwrap();
    assert_eq!(op.state(), FollowupState::Failed);
    let fired = followup_events(&mut rx);
    assert!(
        matches!(fired.as_slice(), [ServerEvent::FollowupFailed { followup_id, .. }] if *followup_id == op.id),
        "{fired:?}"
    );
    assert_eq!(status(&f.pool, &f.source).await, "active");
    cleanup(&f).await;
}
