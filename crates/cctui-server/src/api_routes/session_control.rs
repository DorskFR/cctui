//! Per-session control routes: launch, model, account and bindings.

use super::{GET, SCHEDULE_FROM_SESSION, sess_read, sess_write};
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::routing::{get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Draft sessions: launch promotes a draft to a live spawn
        // (env entered fresh in the body), discard deletes the draft row.
        .add(
            &[Method::POST],
            "/sessions/{id}/launch",
            post(cctui_server_sessions::routes::spawn::launch_draft::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/discard",
            post(cctui_server_sessions::routes::spawn::discard_draft::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/schedule-launch",
            post(cctui_server_sessions::routes::spawn::schedule_draft_launch::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/schedule-repeat",
            post(cctui_server_sessions::routes::presets::repeat_draft::<crate::state::AppState>),
            Authn::Bearer,
            SCHEDULE_FROM_SESSION,
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/cancel-launch",
            post(cctui_server_sessions::routes::spawn::cancel_draft_launch::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::PUT],
            "/sessions/{id}/draft",
            put(cctui_server_sessions::routes::sessions::update_draft::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::PUT],
            "/sessions/{id}/draft-attachments",
            put(cctui_server_sessions::routes::spawn::put_draft_attachments::<crate::state::AppState>)
                .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
            Authn::Bearer,
            sess_write(),
        )
}

pub(super) fn register_control(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/sessions/{id}/interrupt",
        post(cctui_server_sessions::routes::sessions::interrupt_session::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[GET],
        "/sessions/{id}/guard",
        get(cctui_server_sessions::guard_step::guard_step::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/guard/transition",
        post(cctui_server_sessions::guard_step::guard_transition::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/resume",
        post(cctui_server_sessions::routes::sessions::resume_session::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/set-model",
        post(cctui_server_sessions::routes::sessions::set_model::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/switch-account",
        post(cctui_server_sessions::routes::sessions::switch_account::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[GET],
        "/sessions/{id}/bindings",
        get(cctui_server_sessions::routes::sessions::session_bindings::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
}
