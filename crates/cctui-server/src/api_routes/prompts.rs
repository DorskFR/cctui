//! Bookmark and prompt-library routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Write};
use cctui_server_kernel::routing::{delete, erase, get, patch, post};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/bookmarks",
        get(cctui_server_sessions::routes::bookmarks::list_bookmarks::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/bookmarks",
        post(cctui_server_sessions::routes::bookmarks::create_bookmark::<crate::state::AppState>),
        Authn::Bearer,
        Write,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/bookmarks/{id}",
        patch(cctui_server_sessions::routes::bookmarks::update_bookmark::<crate::state::AppState>)
            .delete(erase(
                cctui_server_sessions::routes::bookmarks::delete_bookmark::<crate::state::AppState>,
            )),
        Authn::Bearer,
        Write,
    )
    // Prompts: owner_filter() filter in the handler.
    .add(
        &[GET],
        "/prompts",
        get(cctui_server_sessions::routes::prompts::list_prompts::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/prompts",
        post(cctui_server_sessions::routes::prompts::create_prompt::<crate::state::AppState>),
        Authn::Bearer,
        Write,
    )
    .add(
        &[GET],
        "/prompts/resolve",
        get(cctui_server_sessions::routes::prompts::resolve_prompt::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/prompts/{id}",
        get(cctui_server_sessions::routes::prompts::get_prompt::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::DELETE],
        "/prompts/{id}",
        delete(cctui_server_sessions::routes::prompts::delete_prompt::<crate::state::AppState>),
        Authn::Bearer,
        Write,
    )
}
