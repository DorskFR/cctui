//! Admin user and machine management routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authz::Scope as ScopeAz;
use cctui_server_kernel::authz::{Authn, Authz};
use cctui_server_kernel::routing::{delete, erase, get, patch, post};

pub(super) fn register(r: Routes) -> Routes {
    let r = r.add(
        &[Method::DELETE],
        "/admin/users/{id}",
        delete(cctui_server_accounts::identity::admin::revoke_user::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    // `can_dispatch` can add a scope to the user's ceiling.
    .add_step_up(
        &[Method::PATCH],
        "/admin/users/{id}",
        patch(cctui_server_accounts::identity::admin::update_user::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::DELETE],
        "/admin/users/{id}/purge",
        delete(cctui_server_accounts::identity::admin::purge_user::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add_step_up(
        &[Method::POST],
        "/admin/users/{id}/rotate",
        post(cctui_server_accounts::identity::admin::rotate_user::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET],
        "/admin/users/{id}/machines",
        get(cctui_server_accounts::identity::admin::list_user_machines::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET],
        "/admin/users/{id}/tokens",
        get(cctui_server_accounts::identity::admin::list_user_tokens::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::PATCH],
        "/admin/users/{id}/tokens/{token_id}",
        patch(cctui_server_accounts::identity::admin::relabel_user_token::<crate::state::AppState>),
        Authn::Bearer,
        // In-handler: its owner or an admin, a person's credential holding every
        // scope of the token.
        Authz::Human,
    )
    .add(
        &[Method::DELETE],
        "/admin/users/{id}/tokens/{token_id}",
        delete(cctui_server_accounts::identity::admin::revoke_user_token::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::DELETE],
        "/admin/users/{id}/tokens/{token_id}/purge",
        delete(cctui_server_accounts::identity::admin::delete_user_token::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET],
        "/admin/users/{id}/passkeys",
        get(cctui_server_accounts::routes::passkeys::admin_list::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add_step_up(
        &[Method::DELETE],
        "/admin/users/{id}/passkeys/{passkey}",
        delete(cctui_server_accounts::routes::passkeys::admin_revoke::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET, Method::PUT, Method::DELETE],
        "/admin/users/{id}/dispatch-policy",
        get(cctui_server_dispatch::routes::dispatch_policy::get_policy::<crate::state::AppState>)
            .put(erase(cctui_server_dispatch::routes::dispatch_policy::set_policy::<crate::state::AppState>))
            .delete(erase(cctui_server_dispatch::routes::dispatch_policy::delete_policy::<crate::state::AppState>)),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    );
    machines(r)
}

fn machines(r: Routes) -> Routes {
    r.add(
        &[Method::DELETE, Method::PATCH],
        "/admin/machines/{id}",
        delete(cctui_server_accounts::identity::admin::revoke_machine::<crate::state::AppState>)
            .patch(erase(
                cctui_server_accounts::identity::admin::rename_machine::<crate::state::AppState>,
            )),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add_step_up(
        &[Method::POST],
        "/admin/machines/{id}/rotate",
        post(cctui_server_accounts::identity::admin::rotate_machine::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::DELETE],
        "/admin/machines/{id}/purge",
        delete(cctui_server_accounts::identity::admin::delete_machine::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
}
