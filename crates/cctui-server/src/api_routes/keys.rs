//! Stored key routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Write};
use cctui_server_kernel::routing::{delete, get, post};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Provider keys: owner_filter() filter in the handler.
        .add(&[GET],"/keys",get(cctui_server_accounts::routes::credentials::list_api_keys::<crate::state::AppState>),Authn::Bearer,Authenticated,)
.add(&[Method::POST],"/keys",post(cctui_server_accounts::routes::credentials::create_api_key::<crate::state::AppState>),Authn::Bearer,Write,)
        .add(&[Method::DELETE],"/keys/{id}",delete(cctui_server_accounts::routes::credentials::delete_api_key::<crate::state::AppState>),Authn::Bearer,Write,)
}
