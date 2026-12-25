//! Resource sharing routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanWrite};
use cctui_server_kernel::routing::{delete, get, post};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Account sharing management: owner-scoped in the handler
        // (require_account_owner) just like the other account routes.
        .add(
            &[GET],
            "/accounts/{id}/shares",
            get(cctui_server_accounts::routes::accounts::list_shares::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST],
            "/accounts/{id}/shares",
            post(cctui_server_accounts::routes::accounts::grant_share::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::DELETE],
            "/accounts/{id}/shares/{user_id}",
            delete(cctui_server_accounts::routes::accounts::revoke_share::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        // Generic resource-sharing CRUD: owner-scoped in the handler
        // (require_owner) for any shareable kind. The account routes above are
        // static-path back-compat aliases; these serve machine/dispatcher/etc.
        .add(
            &[GET],
            "/{resource_type}/{id}/shares",
            get(cctui_server_sessions::routes::shares::list_shares::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST],
            "/{resource_type}/{id}/shares",
            post(cctui_server_sessions::routes::shares::grant_share::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::DELETE],
            "/{resource_type}/{id}/shares/{user_id}",
            delete(cctui_server_sessions::routes::shares::revoke_share::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
}
