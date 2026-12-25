//! Account provider, usage and limit routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanWrite};
use cctui_server_kernel::routing::{erase, get, patch, post};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Provider credentials under an account identity: owner-scoped
        // in the handlers like the other account routes.
        .add(
            &[Method::POST],
            "/accounts/{id}/providers",
            post(cctui_server_accounts::routes::accounts::add_provider::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::PATCH, Method::DELETE],
            "/accounts/{id}/providers/{provider_id}",
            patch(
                cctui_server_accounts::routes::accounts::update_provider::<crate::state::AppState>,
            )
            .delete(erase(
                cctui_server_accounts::routes::accounts::delete_provider::<crate::state::AppState>,
            )),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[Method::POST],
            "/accounts/{id}/providers/{provider_id}/move",
            post(cctui_server_accounts::routes::accounts::move_provider::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
        .add(
            &[GET],
            "/accounts/usage",
            get(cctui_server_accounts::routes::accounts::all_accounts_usage::<
                crate::state::AppState,
            >),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/accounts/{id}/usage",
            get(cctui_server_accounts::routes::accounts::account_usage::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/accounts/{id}/usage/history",
            get(cctui_server_accounts::routes::usage_history::account_usage_history::<
                crate::state::AppState,
            >),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/accounts/{id}/usage/closes",
            get(cctui_server_accounts::routes::usage_history::account_usage_closes::<
                crate::state::AppState,
            >),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/accounts/usage/closes",
            get(cctui_server_accounts::routes::usage_history::all_usage_closes::<
                crate::state::AppState,
            >),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/accounts/usage/ledger",
            get(cctui_server_accounts::routes::usage_ledger::account_usage_ledger::<
                crate::state::AppState,
            >),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST],
            "/accounts/{id}/limit-reset",
            post(cctui_server_accounts::routes::limit_reset::limit_reset::<crate::state::AppState>),
            Authn::Bearer,
            HumanWrite,
        )
}
