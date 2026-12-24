//! Runtime plugin routes.

use super::GET;
use crate::authz::Routes;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Scope as ScopeAz};
use cctui_server_kernel::routing::{erase, get, patch, post};

const INSTALL_BODY_LIMIT: usize =
    cctui_server_extras::plugin_archive::MAX_ARCHIVE_BYTES + 1024 * 1024;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/plugins",
        get(cctui_server_extras::routes::plugins::list::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE],
        "/plugins/{id}/backend/{*path}",
        // Explicit methods, not `any`: `any` sets only the MethodRouter's
        // fallback, and `route_layer` — which attaches the authz policy — panics
        // unless a named method slot is filled.
        get(cctui_server_extras::plugin_proxy::backend::<crate::state::AppState>)
            .post(erase(cctui_server_extras::plugin_proxy::backend::<crate::state::AppState>))
            .put(erase(cctui_server_extras::plugin_proxy::backend::<crate::state::AppState>))
            .patch(erase(cctui_server_extras::plugin_proxy::backend::<crate::state::AppState>))
            .delete(erase(cctui_server_extras::plugin_proxy::backend::<crate::state::AppState>))
            .layer(DefaultBodyLimit::disable()),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/plugins/rescan",
        post(cctui_server_extras::routes::plugins::rescan::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET, Method::POST],
        "/admin/plugins",
        get(cctui_server_extras::routes::plugins_admin::list::<crate::state::AppState>)
            .post(erase(cctui_server_extras::routes::plugins_admin::install::<crate::state::AppState>))
            .layer(DefaultBodyLimit::max(INSTALL_BODY_LIMIT)),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET],
        "/admin/plugins/catalog",
        get(cctui_server_extras::routes::plugins_admin::catalog::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/admin/plugins/{id}",
        patch(cctui_server_extras::routes::plugins_admin::set_enabled::<crate::state::AppState>).delete(erase(cctui_server_extras::routes::plugins_admin::uninstall::<crate::state::AppState>)),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET, Method::PUT],
        "/admin/plugins/{id}/settings",
        get(cctui_server_extras::routes::plugins_admin::get_settings::<crate::state::AppState>).put(erase(cctui_server_extras::routes::plugins_admin::put_settings::<crate::state::AppState>)),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::POST],
        "/admin/plugins/{id}/proxy-secret",
        post(cctui_server_extras::routes::plugins_admin::rotate_proxy_secret::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
}
