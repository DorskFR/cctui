//! Dispatch and dispatcher-enrolment routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Scope as ScopeAz, Write};
use cctui_server_kernel::routing::{erase, get, patch, post};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::POST],
        "/sessions/dispatch",
        post(cctui_server_dispatch::routes::dispatch::dispatch::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
    .add(
        &[GET],
        "/sessions/dispatchers",
        get(cctui_server_dispatch::routes::dispatch::list_dispatchers::<crate::state::AppState>),
        Authn::Bearer,
        // owner_filter() SQL filter in the handler.
        Authenticated,
    )
    .add(
        &[GET],
        "/dispatch-records/failed",
        get(cctui_server_dispatch::routes::dispatch::list_failed_dispatches::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        // owner_filter() SQL filter in the handler.
        Authenticated,
    )
    .add(
        &[GET],
        "/dispatch-records/worker-jobs",
        get(cctui_server_dispatch::routes::dispatch::list_worker_jobs::<crate::state::AppState>),
        Authn::Bearer,
        // owner_filter() SQL filter in the handler.
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/dispatch-records/{id}/redispatch",
        post(cctui_server_dispatch::routes::dispatch::redispatch::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Dispatch),
    )
    .add(
        &[Method::POST],
        "/dispatch-records/{id}/dismiss",
        post(
            cctui_server_dispatch::routes::dispatch::dismiss_failed_dispatch::<
                crate::state::AppState,
            >,
        ),
        Authn::Bearer,
        // owner_filter() SQL filter in the handler.
        Write,
    )
    .add(
        &[Method::POST],
        "/dispatch-records/dismiss-all",
        post(
            cctui_server_dispatch::routes::dispatch::dismiss_all_failed_dispatches::<
                crate::state::AppState,
            >,
        ),
        Authn::Bearer,
        // owner_filter() SQL filter in the handler.
        Write,
    )
    // Enrolled-dispatcher management: list with liveness, rename,
    // remove. Enrollment itself is `POST /dispatcher/enroll` below.
    .add(
        &[GET],
        "/dispatchers",
        get(cctui_server_dispatch::targets::dispatcher_management::list_dispatchers::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        // owner_filter() filter.
        Authenticated,
    )
    .add(
        &[Method::PATCH, Method::DELETE],
        "/dispatchers/{id}",
        patch(
            cctui_server_dispatch::targets::dispatcher_management::update_dispatcher::<
                crate::state::AppState,
            >,
        )
        .delete(erase(
            cctui_server_dispatch::targets::dispatcher_management::delete_dispatcher::<
                crate::state::AppState,
            >,
        )),
        Authn::Bearer,
        ScopeAz(auth::Scope::Enroll),
    )
    .add_step_up(
        &[Method::POST],
        "/dispatcher/enroll",
        post(cctui_server_dispatch::targets::dispatcher::enroll::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Enroll),
    )
}
