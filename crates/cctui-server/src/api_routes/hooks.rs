use axum::http::Method;
use cctui_server_kernel::routing::{erase, get, post, put};

use super::SCHEDULE_WRITE;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Public};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/hooks/{id}",
        cctui_server_sessions::routes::hooks::receive_route(),
        Authn::None,
        Public,
    )
    .add(
        &[Method::GET],
        "/webhooks",
        get(cctui_server_sessions::routes::hooks::list::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/webhooks",
        post(cctui_server_sessions::routes::hooks::create::<crate::state::AppState>),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::GET],
        "/webhooks/{id}",
        get(cctui_server_sessions::routes::hooks::get_one::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT, Method::DELETE],
        "/webhooks/{id}",
        put(cctui_server_sessions::routes::hooks::update::<crate::state::AppState>)
            .delete(erase(cctui_server_sessions::routes::hooks::delete::<crate::state::AppState>)),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::POST],
        "/webhooks/{id}/secret",
        post(cctui_server_sessions::routes::hooks::rotate_secret::<crate::state::AppState>),
        Authn::Bearer,
        SCHEDULE_WRITE,
    )
    .add(
        &[Method::GET],
        "/webhooks/{id}/deliveries",
        get(cctui_server_sessions::routes::hooks::deliveries::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
}
