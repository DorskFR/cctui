//! Per-session messaging, scheduling, pins and read-state routes.

use super::{GET, SPEAKS, SPEAKS_OR_CLIENT, sess_read, sess_write};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::routing::{erase, get, patch, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/sessions/{id}/message",
        post(cctui_server_sessions::routes::sessions::send_message::<crate::state::AppState>),
        Authn::Bearer,
        SPEAKS_OR_CLIENT,
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/followup",
        post(cctui_server_sessions::followup_op::create::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::PUT],
        "/sessions/{id}/auto-followup",
        put(cctui_server_sessions::auto_followup::put_override::<crate::state::AppState>),
        Authn::Bearer,
        SPEAKS,
    )
    .add(
        &[GET],
        "/sessions/{id}/messages/scheduled",
        get(cctui_server_sessions::routes::scheduled_messages::list::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/sessions/{id}/messages/scheduled/{queue_id}",
        patch(cctui_server_sessions::routes::scheduled_messages::update::<crate::state::AppState>)
            .delete(erase(
                cctui_server_sessions::routes::scheduled_messages::cancel::<crate::state::AppState>,
            )),
        Authn::Bearer,
        SPEAKS,
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/messages/scheduled/{queue_id}/send-now",
        post(cctui_server_sessions::routes::scheduled_messages::send_now::<crate::state::AppState>),
        Authn::Bearer,
        SPEAKS,
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/kill",
        post(cctui_server_sessions::routes::sessions::kill_session::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[GET],
        "/sessions/{id}/pins",
        get(cctui_server_sessions::routes::message_pins::list_pins::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/pins",
        post(cctui_server_sessions::routes::message_pins::create_pin::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::DELETE],
        "/sessions/{id}/pins/{seq}",
        cctui_server_kernel::routing::delete(
            cctui_server_sessions::routes::message_pins::delete_pin::<crate::state::AppState>,
        ),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::POST],
        "/sessions/{id}/seen",
        post(cctui_server_sessions::routes::sessions::mark_seen::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
}
