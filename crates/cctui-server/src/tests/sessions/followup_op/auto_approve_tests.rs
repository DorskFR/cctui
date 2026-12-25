use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use cctui_proto::api::AutoApproveRequest;
use cctui_proto::features::{Feature, FeatureSet};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::auth::KeyKind;
use cctui_server_sessions::routes::daemon::bumps::Bumps;
use cctui_server_sessions::routes::daemon::events::prompts::on_permission_request;
use cctui_server_sessions::routes::sessions::{get_session, set_auto_approve};
use tokio::sync::mpsc::{Receiver, channel};
use uuid::Uuid;

use super::tests::{Fixture, cleanup, fixture, session};
use crate::state::AppState;

async fn toggle(state: &AppState, id: &str, enabled: bool) -> Result<StatusCode, StatusCode> {
    toggle_as(KeyKind::Human, state, id, enabled).await
}

async fn toggle_as(
    kind: KeyKind,
    state: &AppState,
    id: &str,
    enabled: bool,
) -> Result<StatusCode, StatusCode> {
    let body = axum::Json(AutoApproveRequest { enabled });
    set_auto_approve(State(state.clone()), Some(Extension(kind)), Path(id.to_owned()), body)
        .await
        .map_err(|e| e.status())
}

/// Another server process on the same database, which holds the daemon's socket.
fn another_server(f: &Fixture) -> (AppState, Receiver<DaemonFrameDown>) {
    let state = AppState::for_test(f.pool.clone());
    let (tx, frames) = channel(16);
    state.bus.register_daemon(f.machine, Uuid::new_v4(), tx);
    (state, frames)
}

/// The requests of `session` left for a person after it asked for `Bash`.
async fn left_open(state: &AppState, session: &str, request: &str) -> Vec<String> {
    let event = AdapterEvent::PermissionRequest {
        local_id: session.to_owned(),
        request_id: request.to_owned(),
        tool: "Bash".to_owned(),
        input: serde_json::Value::Null,
        options: Vec::new(),
    };
    on_permission_request(state, &Bumps::default(), event).await;
    let pending = state.permission_store.read().await.list_pending();
    pending.into_iter().filter(|p| p.session_id == session).map(|p| p.request_id).collect()
}

#[tokio::test]
async fn auto_approve_outlives_the_server_that_took_it() {
    let Some(f) = fixture("auto_approve_outlives").await else { return };
    let other = session(&f.pool, f.user, f.machine).await;
    assert_eq!(toggle(&f.state, &f.source, true).await, Ok(StatusCode::NO_CONTENT));
    assert_eq!(toggle(&f.state, "no-such-session", true).await, Err(StatusCode::NOT_FOUND));

    let (state, mut frames) = another_server(&f);
    assert!(left_open(&state, &f.source, "r1").await.is_empty(), "nobody is asked");
    let Ok(DaemonFrameDown::Command { command, .. }) = frames.try_recv() else {
        panic!("the answer goes to the daemon");
    };
    assert!(
        matches!(&*command, AdapterCommand::PermissionResponse { request_id, allow: true, .. }
            if request_id == "r1"),
        "{command:?}"
    );
    let shown = get_session(State(state.clone()), Path(f.source.clone())).await.unwrap();
    assert!(shown.0.auto_approve);

    assert_eq!(left_open(&state, &other, "r2").await, ["r2"], "another session still asks");
    let heir = session(&f.pool, f.user, f.machine).await;
    cctui_server_sessions::session_overrides::claim(&f.pool, &heir, Some(&f.source)).await;
    cctui_server_sessions::session_overrides::inherit(&f.pool, &heir, &f.source).await;
    assert_eq!(left_open(&state, &heir, "r3").await, ["r3"], "it is not passed on");

    let (mut without, _frames) = another_server(&f);
    without.config.features = FeatureSet::all().without(Feature::AutoApprove);
    assert_eq!(left_open(&without, &f.source, "r4").await, ["r4"], "the feature is off");

    assert_eq!(toggle(&f.state, &f.source, false).await, Ok(StatusCode::NO_CONTENT));
    assert_eq!(left_open(&state, &f.source, "r5").await, ["r5"], "switched off again");
    sqlx::query("DELETE FROM session_overrides WHERE session_key = ANY($1)")
        .bind(vec![f.source.clone(), heir])
        .execute(&f.pool)
        .await
        .ok();
    cleanup(&f).await;
}

#[tokio::test]
async fn auto_approve_keeps_to_the_rule_of_the_other_session_settings() {
    let Some(f) = fixture("auto_approve_rule").await else { return };
    for kind in [KeyKind::Machine, KeyKind::Dispatcher] {
        let on = toggle_as(kind.clone(), &f.state, &f.source, true).await;
        assert_eq!(on, Err(StatusCode::FORBIDDEN), "{kind:?}");
        let shown = get_session(State(f.state.clone()), Path(f.source.clone())).await.unwrap();
        assert!(!shown.0.auto_approve, "{kind:?}");
    }
    assert_eq!(toggle(&f.state, &f.source, true).await, Ok(StatusCode::NO_CONTENT));
    let off = toggle_as(KeyKind::Machine, &f.state, &f.source, false).await;
    assert_eq!(off, Ok(StatusCode::NO_CONTENT), "off is open to all who may write");
    sqlx::query("DELETE FROM session_overrides WHERE session_key = $1")
        .bind(&f.source)
        .execute(&f.pool)
        .await
        .ok();
    cleanup(&f).await;
}
