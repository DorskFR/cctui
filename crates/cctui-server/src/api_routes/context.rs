//! Reusable session context: rules, memory notes and prompt templates.

use super::{GET, sess_read, sess_write};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanWrite};
use cctui_server_kernel::routing::{erase, get, patch, post};

pub(super) fn register(r: Routes) -> Routes {
    history_and_groups(r)
        .add(
            &[GET],
            "/context",
            get(cctui_server_sessions::routes::context::list_items::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST, Method::PATCH],
            "/context",
            post(cctui_server_sessions::routes::context::create_item::<crate::state::AppState>)
                .patch(erase(
                    cctui_server_sessions::routes::context::reach::bulk_update::<
                        crate::state::AppState,
                    >,
                )),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[GET],
            "/context/resolve",
            get(cctui_server_sessions::routes::context::resolve_items::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::PATCH, Method::DELETE],
            "/context/{id}",
            patch(cctui_server_sessions::routes::context::update_item::<crate::state::AppState>)
                .delete(erase(
                    cctui_server_sessions::routes::context::delete_item::<crate::state::AppState>,
                )),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::POST],
            "/context/{id}/pending/approve",
            post(cctui_server_sessions::routes::context::approve_pending::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::POST],
            "/context/{id}/pending/reject",
            post(cctui_server_sessions::routes::context::reject_pending::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[GET],
            "/sessions/{id}/context",
            get(cctui_server_sessions::routes::context::session_context::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[Method::POST],
            "/sessions/{id}/context",
            post(
                cctui_server_sessions::routes::context::attach_to_session::<crate::state::AppState>,
            ),
            Authn::Bearer,
            sess_write(),
        )
}

fn history_and_groups(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/context/{id}/revisions",
        get(cctui_server_sessions::routes::context::revisions::list_revisions::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/context/groups",
        get(cctui_server_sessions::routes::context::groups::list_groups::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::POST],
        "/context/groups",
        post(
            cctui_server_sessions::routes::context::groups::create_group::<crate::state::AppState>,
        ),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/context/groups/{id}",
        patch(
            cctui_server_sessions::routes::context::groups::update_group::<crate::state::AppState>,
        )
        .delete(erase(
            cctui_server_sessions::routes::context::groups::delete_group::<crate::state::AppState>,
        )),
        Authn::Bearer,
        HumanWrite,
    )
}
