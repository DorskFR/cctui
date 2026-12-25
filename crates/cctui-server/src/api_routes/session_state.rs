//! Per-session brief, thread, fork, archive, pin, keepalive and policy routes.

use super::{sess_read, sess_write};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::routing::{erase, get, patch, post, put};

pub(super) fn register(r: Routes) -> Routes {
    let r = r
        .add(
            &[Method::GET],
            "/sessions/{id}/brief",
            get(cctui_server_sessions::brief::session_brief::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[Method::GET],
            "/sessions/{id}/thread",
            get(cctui_server_sessions::followup::session_thread::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/fork",
            post(cctui_server_sessions::routes::sessions::fork_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/auto-approve",
            post(cctui_server_sessions::routes::sessions::set_auto_approve::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::PUT],
            "/sessions/{id}/auto-archive",
            put(cctui_server_sessions::routes::sessions::set_auto_archive::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/archive",
            post(cctui_server_sessions::routes::sessions::archive_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/unarchive",
            post(cctui_server_sessions::routes::sessions::unarchive_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/pin",
            post(cctui_server_sessions::routes::sessions::pin_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/unpin",
            post(cctui_server_sessions::routes::sessions::unpin_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/keepalive",
            post(cctui_server_sessions::routes::sessions::set_keepalive::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        );
    let r = r
        .add(
            &[Method::POST],
            "/sessions/{id}/detach",
            post(cctui_server_sessions::detach::detach_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[Method::PUT],
            "/sessions/{id}/agent-answers",
            put(cctui_server_sessions::child_answers::put_grant::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        );
    register_policies(r)
}

fn register_policies(r: Routes) -> Routes {
    r.add(
        &[Method::GET],
        "/sessions/{id}/hook-policy",
        get(cctui_server_accounts::routes::tool_policy::get_session_hook_policy::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        sess_read(),
    )
    .add(
        &[Method::GET, Method::PUT],
        "/sessions/{id}/settings",
        get(cctui_server_sessions::routes::session_settings::get_session_settings::<
            crate::state::AppState,
        >)
        .put(erase(
            cctui_server_sessions::routes::session_settings::put_session_settings::<
                crate::state::AppState,
            >,
        )),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::GET, Method::PUT],
        "/sessions/{id}/tool-guard",
        get(cctui_server_accounts::routes::tool_guard::get_tool_guard::<crate::state::AppState>)
            .put(erase(
                cctui_server_accounts::routes::tool_guard::put_tool_guard::<crate::state::AppState>,
            )),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[Method::PATCH],
        "/sessions/{id}/plugins/{plugin_id}",
        patch(
            cctui_server_extras::routes::session_plugins::set_session_plugin::<
                crate::state::AppState,
            >,
        ),
        Authn::Bearer,
        sess_write(),
    )
}
