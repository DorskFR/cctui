use axum::http::Method;
use cctui_server_kernel::routing::{delete, get, post};

use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanWrite};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::GET],
        "/notifications",
        get(cctui_server_notify::routes::notifications::list::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::GET],
        "/notifications/endpoints",
        get(cctui_server_notify::routes::notification_endpoints::list::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/notifications/endpoints",
        post(cctui_server_notify::routes::notification_endpoints::create::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::DELETE],
        "/notifications/endpoints/{id}",
        delete(cctui_server_notify::routes::notification_endpoints::delete::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::POST],
        "/notifications/endpoints/{id}/test",
        post(cctui_server_notify::routes::notification_endpoints::send_test::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::GET],
        "/notifications/settings",
        get(cctui_server_notify::routes::notification_endpoints::settings::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/notifications/read-all",
        post(cctui_server_notify::routes::notifications::read_all::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/notifications/clear-all",
        post(cctui_server_notify::routes::notifications::clear_all::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::POST],
        "/notifications/{id}/read",
        post(cctui_server_notify::routes::notifications::read::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/notifications/{id}/act",
        post(cctui_server_notify::routes::notifications::act::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::POST],
        "/notifications/{id}/dismiss",
        post(cctui_server_notify::routes::notifications::dismiss::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
}
