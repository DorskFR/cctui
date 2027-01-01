use axum::http::Method;
use cctui_server_kernel::routing::{delete, get, post};

use super::{sess_read, sess_write};
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::GET],
        "/sessions/{id}/user-actions",
        get(cctui_server_notify::routes::user_actions::get_list::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/user-actions/{aid}/tick",
        post(cctui_server_notify::routes::user_actions::ui_tick::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/user-actions/{aid}/answer",
        post(crate::routes::user_action_answer::answer),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::DELETE],
        "/sessions/{id}/user-actions/{aid}/answer",
        delete(crate::routes::user_action_answer::take_back),
        Authn::Bearer,
        sess_write(),
    )
}
