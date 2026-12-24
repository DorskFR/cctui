use axum::http::Method;
use cctui_server_kernel::routing::{erase, get, post};

use crate::authz::Routes;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Scope as ScopeAz};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/inbox/events",
        post(cctui_server_sessions::routes::inbox::create::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
    .add(
        &[Method::GET],
        "/inbox/events",
        get(cctui_server_sessions::routes::inbox::list::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::GET, Method::DELETE],
        "/inbox/events/{id}",
        get(cctui_server_sessions::routes::inbox::get_one::<crate::state::AppState>)
            .delete(erase(cctui_server_sessions::routes::inbox::cancel::<crate::state::AppState>)),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/inbox/lanes/{id}/pause",
        post(cctui_server_sessions::routes::inbox::pause_lane::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
    .add(
        &[Method::POST],
        "/inbox/lanes/{id}/resume",
        post(cctui_server_sessions::routes::inbox::resume_lane::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
    .add(
        &[Method::POST],
        "/inbox/events/{id}/retry",
        post(cctui_server_sessions::routes::inbox::retry::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
}
