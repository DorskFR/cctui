//! Daemon manifest and binary download routes.

use super::GET;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Authenticated;
use cctui_server_kernel::routing::get;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/manifest/daemon",
        get(cctui_server_dispatch::targets::manifest::daemon_manifest::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/daemon/binary/{target}",
        get(cctui_server_dispatch::targets::manifest::download_daemon_binary::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        Authenticated,
    )
}
