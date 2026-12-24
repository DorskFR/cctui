//! Speech routes for signed-in users, and the voice of one session.

use super::{GET, sess_write};
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Human;
use cctui_server_kernel::routing::{get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/voice/config",
        "Whether speech is enabled and its effective models and voice.",
        get(cctui_server_voice::routes::config::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/voice/voices",
        "The voices of the instance text-to-speech model.",
        get(cctui_server_voice::routes::voices::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/voice/transcribe",
        "Transcribe a multipart `file` audio part (size-capped) to text.",
        post(cctui_server_voice::routes::transcribe::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(cctui_server_voice::routes::TRANSCRIBE_BODY_LIMIT)),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/voice/speak",
        "Synthesize text to audio with the instance speech service.",
        post(cctui_server_voice::routes::speak::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::PUT],
        "/sessions/{id}/voice",
        "Set or clear the voice and speed a session speaks with.",
        put(cctui_server_sessions::session_voice::put_override::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
}
