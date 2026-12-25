use cctui_server_kernel::routing::get;

use super::GET;
use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Human;

pub(super) fn register(r: Routes) -> Routes {
    r.add(&[GET], "/activity", get(crate::routes::activity::list_activity), Authn::Bearer, Human)
}
