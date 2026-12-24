use cctui_server_kernel::routing::get;

use super::GET;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Human;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/activity",
        "Inbox deliveries, dispatches, events and notifications merged newest first, filtered and keyset-paginated.",
        get(crate::routes::activity::list_activity),
        Authn::Bearer,
        Human,
    )
}
