//! Session registration, spawn and staged-file routes.

use super::sess_write;
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Scope as ScopeAz, Write};
use cctui_server_kernel::routing::{erase, get, post, put};

fn body_limit() -> usize {
    cctui_server_kernel::config::upload_body_limit() as usize
}

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/sessions/register",
        post(cctui_server_sessions::routes::sessions::register::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: machine key only; binds to that machine and its owner.
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/deregister",
        post(cctui_server_sessions::routes::sessions::deregister::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/spawn",
        // Multipart spawn with small files; large ones came through `/uploads`.
        post(cctui_server_sessions::routes::spawn::spawn_session::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(body_limit())),
        Authn::Bearer,
        // In-handler: the machine's owner, an admin, or a `spawn` share grantee.
        ScopeAz(auth::Scope::Spawn),
    )
    .add(
        // Mid-chat file attachments — same multipart shape + caps
        // as spawn, same body-limit ceiling.
        &[Method::POST],
        "/sessions/{id}/files",
        post(cctui_server_sessions::routes::spawn::stage_session_files::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(body_limit())),
        Authn::Bearer,
        sess_write(),
    )
    .add(&[Method::POST], "/uploads", post(crate::routes::uploads::begin), Authn::Bearer, Write)
    .add(
        &[super::GET, Method::DELETE],
        "/uploads/{id}",
        get(erase(crate::routes::uploads::progress)).delete(erase(crate::routes::uploads::cancel)),
        Authn::Bearer,
        Write,
    )
    .add(
        // The raw body goes to the blob store as it arrives, held to the size
        // of its part in-handler.
        &[Method::PUT],
        "/uploads/{id}/parts/{part}",
        put(crate::routes::uploads::take_part),
        Authn::Bearer,
        Write,
    )
    .add(
        &[Method::POST],
        "/uploads/{id}/finish",
        post(crate::routes::uploads::finish),
        Authn::Bearer,
        Write,
    )
}
