//! Draft store and spawn-memory routes.

use axum::http::Method;
use cctui_server_kernel::routing::{delete, erase, get, put};

use super::GET;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Write};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/drafts",
        get(cctui_server_sessions::routes::drafts::list_drafts::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    // Wildcard segment: draft keys embed working directories, so they carry slashes.
    .add(
        &[GET],
        "/drafts/{*key}",
        get(cctui_server_sessions::routes::drafts::get_draft::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT, Method::DELETE],
        "/drafts/{*key}",
        put(cctui_server_sessions::routes::drafts::put_draft::<crate::state::AppState>).delete(
            erase(cctui_server_sessions::routes::drafts::delete_draft::<crate::state::AppState>),
        ),
        Authn::Bearer,
        Write,
    )
    .add(
        &[GET],
        "/spawn-memory",
        get(
            cctui_server_sessions::routes::spawn_memory::get_spawn_memory::<crate::state::AppState>,
        ),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT],
        "/spawn-memory",
        put(
            cctui_server_sessions::routes::spawn_memory::put_spawn_memory::<crate::state::AppState>,
        ),
        Authn::Bearer,
        Write,
    )
}
