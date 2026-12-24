//! Account, OAuth and redirect routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Human};
use cctui_server_kernel::routing::{erase, get, post};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Accounts: `Human` route policy + owner_filter()/resolve_owner in handler.
        .add(
            &[GET],
            "/accounts/settings-catalog",
            get(cctui_server_accounts::routes::accounts::settings_catalog),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[GET, Method::POST],
            "/accounts",
            get(cctui_server_accounts::routes::accounts::list_accounts::<crate::state::AppState>)
                .post(erase(cctui_server_accounts::routes::accounts::create_account::<crate::state::AppState>)),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST],
            "/accounts/oauth/start",
            post(cctui_server_accounts::routes::accounts::oauth_start::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::POST],
            "/accounts/oauth/finish",
            post(cctui_server_accounts::routes::accounts::oauth_finish::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET, Method::PATCH, Method::DELETE],
            "/accounts/{id}",
            get(cctui_server_accounts::routes::accounts::get_account::<crate::state::AppState>)
                .patch(erase(cctui_server_accounts::routes::accounts::update_account::<crate::state::AppState>))
                .delete(erase(cctui_server_accounts::routes::accounts::delete_account::<crate::state::AppState>)),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::PUT],
            "/accounts/{id}/redirect",
            cctui_server_kernel::routing::put(cctui_server_accounts::routes::account_redirects::put_redirect::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET, Method::PUT],
            "/accounts/{id}/tool-policy",
            get(cctui_server_accounts::routes::tool_policy::get_tool_policy::<crate::state::AppState>)
                .put(erase(cctui_server_accounts::routes::tool_policy::put_tool_policy::<crate::state::AppState>)),
            Authn::Bearer,
            Human,
        )
        .add_step_up(
            &[GET, Method::POST],
            "/accounts/{id}/service-tokens",
            get(cctui_server_accounts::routes::service_tokens::list_service_tokens::<crate::state::AppState>)
                .post(erase(cctui_server_accounts::routes::service_tokens::mint_service_token::<crate::state::AppState>)),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::DELETE],
            "/accounts/{id}/service-tokens/{token_id}",
            cctui_server_kernel::routing::delete(
                cctui_server_accounts::routes::service_tokens::revoke_service_token::<crate::state::AppState>,
            ),
            Authn::Bearer,
            Human,
        )
        .add(
            &[GET],
            "/redirects",
            get(cctui_server_accounts::routes::account_redirects::list_redirects::<crate::state::AppState>),
            Authn::Bearer,
            Human,
        )
        .add(
            &[Method::DELETE],
            "/redirects/{id}",
            cctui_server_kernel::routing::delete(
                cctui_server_accounts::routes::account_redirects::delete_redirect::<crate::state::AppState>,
            ),
            Authn::Bearer,
            Human,
        )
}
