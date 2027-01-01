//! Caller identity, settings, capabilities and enrolment routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authz::{self, Authenticated, Scope as ScopeAz};
use cctui_server_kernel::authz::{Action, Authn, IdFrom, ResourceKind};
use cctui_server_kernel::routing::{delete, get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    let r = register_settings(register_hidden_owners(r));
    r.add(
        &[GET],
        "/me",
        get(cctui_server_accounts::identity::me::me::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::DELETE],
        "/me/key",
        delete(cctui_server_accounts::identity::me::revoke_current_key::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/capabilities",
        get(cctui_server_sessions::routes::capabilities::capabilities::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add_step_up(
        &[Method::POST],
        "/enroll",
        post(cctui_server_dispatch::targets::enrollment::enroll::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Enroll),
    )
    .add(
        &[GET],
        "/machines/resources",
        get(cctui_server_dispatch::machine_resources::list::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/machines/{machine_id}/status",
        get(cctui_server_dispatch::routes::enroll::machine_status::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[Method::POST],
        "/deenroll",
        post(cctui_server_dispatch::targets::enrollment::deenroll::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: requires a machine token (machine_id present).
        Authenticated,
    )
}

fn register_hidden_owners(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/me/hidden-owners",
        get(cctui_server_sessions::routes::hidden_owners::list::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::PUT],
        "/me/hidden-owners/{kind}/{target_id}",
        put(cctui_server_sessions::routes::hidden_owners::hide::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::DELETE],
        "/me/hidden-owners/{kind}/{target_id}",
        delete(cctui_server_sessions::routes::hidden_owners::unhide::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
}

fn register_settings(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/settings",
        get(cctui_server_sessions::routes::settings::get_settings::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT],
        "/settings",
        put(cctui_server_sessions::routes::settings::put_settings::<crate::state::AppState>),
        Authn::Bearer,
        super::SETTINGS_WRITE,
    )
    .add(
        &[GET],
        "/settings/history",
        get(cctui_server_sessions::routes::settings_history::list::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Human,
    )
    .add(
        &[Method::POST],
        "/settings/history/{id}/restore",
        post(cctui_server_sessions::routes::settings_history::restore::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Write,
    )
    .add(
        &[Method::POST],
        "/settings/rescrub",
        post(cctui_server_sessions::routes::privacy_scan::start::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Write,
    )
    .add(
        &[GET],
        "/settings/rescrub",
        get(cctui_server_sessions::routes::privacy_scan::latest::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/settings/rescrub/cancel",
        post(cctui_server_sessions::routes::privacy_scan::cancel::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Write,
    )
}
