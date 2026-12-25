//! Permission and skill routes.

use super::GET;
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Write};
use cctui_server_kernel::routing::{get, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/permissions/pending",
        get(cctui_server_sessions::routes::permissions::list_pending::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler owner join on session machine_uuid -> machines.user_id.
        Authenticated,
    )
    .add(
        &[GET],
        "/waiting",
        get(cctui_server_sessions::waiting::list::<crate::state::AppState>),
        Authn::Bearer,
        // Every query is scoped to the caller's user id.
        Authenticated,
    )
    .add(
        &[GET],
        "/skills/index",
        get(cctui_server_extras::skills::index),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/skills/{name}",
        get(cctui_server_extras::skills::get),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT],
        "/skills/{name}",
        put(cctui_server_extras::skills::put).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        Authn::Bearer,
        Write,
    )
}
