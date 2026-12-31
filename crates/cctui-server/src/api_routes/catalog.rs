//! Domain catalogs: the server-owned tables both clients derive their pickers
//! from.

use super::GET;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, HumanOrClient};
use cctui_server_kernel::routing::get;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/meta/usage-probes",
        get(cctui_server_accounts::routes::usage_probes::get_usage_probes),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/harnesses",
        get(cctui_server_sessions::routes::harnesses::list_harnesses),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/models/{harness}",
        get(cctui_server_sessions::routes::harness_models::get_harness_models::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/client/models",
        get(cctui_server_sessions::routes::spawn::client::models::<crate::state::AppState>),
        Authn::Bearer,
        HumanOrClient,
    )
}
