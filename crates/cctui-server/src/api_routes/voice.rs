//! Speech routes for signed-in users, and the voice of one session.

use super::{GET, sess_write};
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanOrClient};
use cctui_server_kernel::routing::{get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/voice/config",
        get(cctui_server_voice::routes::config::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/voice/voices",
        get(cctui_server_voice::routes::voices::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/voice/calls",
        get(cctui_server_voice::routes::calls::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/voice/calls/end",
        post(cctui_server_voice::routes::end_call::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/voice/transcribe",
        post(cctui_server_voice::routes::transcribe::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(cctui_server_voice::routes::TRANSCRIBE_BODY_LIMIT)),
        Authn::Bearer,
        HumanOrClient,
    )
    .add(
        &[Method::POST],
        "/voice/speak",
        post(cctui_server_voice::routes::speak::<crate::state::AppState>),
        Authn::Bearer,
        HumanOrClient,
    )
    .add(
        &[Method::PUT],
        "/sessions/{id}/voice",
        put(cctui_server_sessions::session_voice::put_override::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
}
