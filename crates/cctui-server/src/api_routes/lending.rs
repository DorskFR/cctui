//! An app of a person's computer, lent to one session.

use super::{GET, SPEAKS};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Human, HumanOrClient};
use cctui_server_kernel::routing::{erase, get, put};
use cctui_server_sessions::lending::{lend, orders, places, take_back};

use crate::state::AppState;

pub(super) fn register(r: Routes) -> Routes {
    r.add(&[GET], "/lending", get(places::<AppState>), Authn::Bearer, Human)
        .add(&[GET], "/lending/orders", get(orders::<AppState>), Authn::Bearer, HumanOrClient)
        .add(
            &[Method::PUT, Method::DELETE],
            "/sessions/{id}/lending/{app}",
            put(lend::<AppState>).delete(erase(take_back::<AppState>)),
            Authn::Bearer,
            SPEAKS,
        )
}
