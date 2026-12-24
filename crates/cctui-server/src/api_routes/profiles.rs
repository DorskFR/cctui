//! Profile, account-pool and rebind routes.

use super::{GET, sess_read};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Human;
use cctui_server_kernel::routing::{erase, get, patch};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET, Method::POST],
        "/profiles",
        get(cctui_server_sessions::routes::profiles::list_profiles::<crate::state::AppState>).post(
            erase(
                cctui_server_sessions::routes::profiles::create_profile::<crate::state::AppState>,
            ),
        ),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::PUT],
        "/profiles/order",
        cctui_server_kernel::routing::put(
            cctui_server_sessions::routes::profiles::reorder_profiles::<crate::state::AppState>,
        ),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/profiles/{id}",
        patch(cctui_server_sessions::routes::profiles::update_profile::<crate::state::AppState>)
            .delete(erase(
                cctui_server_sessions::routes::profiles::delete_profile::<crate::state::AppState>,
            )),
        Authn::Bearer,
        Human,
    )
    // Account pools: the durable "these accounts are interchangeable"
    // statement that bounds both auto-binding and mid-session failover.
    .add(
        &[GET, Method::POST],
        "/account-pools",
        get(cctui_server_accounts::routes::account_pools::list_pools::<crate::state::AppState>)
            .post(erase(
                cctui_server_accounts::routes::account_pools::create_pool::<crate::state::AppState>,
            )),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/account-pools/usage",
        get(cctui_server_accounts::routes::account_pools::pools_usage::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/account-pools/{id}",
        patch(cctui_server_accounts::routes::account_pools::update_pool::<crate::state::AppState>)
            .delete(erase(
                cctui_server_accounts::routes::account_pools::delete_pool::<crate::state::AppState>,
            )),
        Authn::Bearer,
        Human,
    )
    .add(
        &[GET],
        "/sessions/{id}/rebinds",
        get(cctui_server_accounts::routes::account_pools::list_session_rebinds::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        sess_read(),
    )
}
