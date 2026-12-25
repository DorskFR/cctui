use axum::http::Method;
use cctui_server_kernel::routing::{get, post};

use super::sess_read;
use crate::authz::Routes;
use cctui_server_extras::preview::routes;
use cctui_server_kernel::authz::Authn;

pub fn register(r: Routes) -> Routes {
    r.add(
        &[Method::GET],
        "/sessions/{id}/previews",
        get(routes::list::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/previews/{pid}/ticket",
        post(routes::ticket::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
}
