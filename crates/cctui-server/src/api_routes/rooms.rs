//! Room routes.
//!
//! Rooms carry no `ResourceKind`, so they are `Authenticated` here and every
//! handler scopes its own queries by `user_id`. The per-session routes are
//! ownership-gated by the route guard like the rest of the `/sessions/{id}`
//! family. There is no timeline route: the room has no human-facing page.

use super::{GET, sess_write};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Authenticated;
use cctui_server_kernel::routing::{erase, get};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/rooms",
        get(cctui_server_extras::routes::rooms::list_rooms::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/rooms/{id}",
        cctui_server_kernel::routing::patch(
            cctui_server_extras::routes::rooms::update_room::<crate::state::AppState>,
        )
        .delete(erase(cctui_server_extras::routes::rooms::delete_room::<crate::state::AppState>)),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT, Method::DELETE],
        "/sessions/{id}/room",
        cctui_server_kernel::routing::put(
            cctui_server_extras::routes::rooms::set_session_room::<crate::state::AppState>,
        )
        .delete(erase(
            cctui_server_extras::routes::rooms::clear_session_room::<crate::state::AppState>,
        )),
        Authn::Bearer,
        sess_write(),
    )
}
