use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::routing::{erase, get, post, put};

use super::SCHEDULE_WRITE;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Write};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::GET],
        "/presets",
        get(cctui_server_sessions::routes::presets::list::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/presets",
        post(cctui_server_sessions::routes::presets::create::<crate::state::AppState>),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::GET],
        "/presets/{id}",
        get(cctui_server_sessions::routes::presets::get_one::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT, Method::DELETE],
        "/presets/{id}",
        put(cctui_server_sessions::routes::presets::update::<crate::state::AppState>).delete(
            erase(cctui_server_sessions::routes::presets::delete::<crate::state::AppState>),
        ),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::PUT],
        "/presets/{id}/attachments",
        put(cctui_server_sessions::routes::presets::put_attachments::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::POST],
        "/presets/{id}/run",
        post(cctui_server_sessions::routes::presets::run::<crate::state::AppState>),
        Authn::Bearer,
        Write,
    )
}
