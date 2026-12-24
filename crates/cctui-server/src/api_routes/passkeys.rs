//! Version info and passkey routes.

use super::GET;
use crate::authz::Routes;
use crate::routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Public, Scope as ScopeAz};
use cctui_server_kernel::routing::{delete, get, patch, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(&[GET], "/version", get(routes::web::version), Authn::None, Public)
        .add(
            &[GET],
            "/passkeys",
            get(cctui_server_accounts::routes::passkeys::list::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::POST],
            "/passkeys/register/start",
            post(cctui_server_accounts::routes::passkeys::register_start::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::POST],
            "/passkeys/register/finish",
            post(
                cctui_server_accounts::routes::passkeys::register_finish::<crate::state::AppState>,
            ),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::POST],
            "/passkeys/test/start",
            post(cctui_server_accounts::routes::passkeys::test_start::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::POST],
            "/passkeys/test/finish",
            post(cctui_server_accounts::routes::passkeys::test_finish::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::PATCH],
            "/passkeys/{id}",
            patch(cctui_server_accounts::routes::passkeys::relabel::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add_step_up(
            &[Method::DELETE],
            "/passkeys/{id}",
            delete(cctui_server_accounts::routes::passkeys::revoke::<crate::state::AppState>),
            Authn::Bearer,
            Authenticated,
        )
        .add(
            &[Method::PUT],
            "/admin/passkeys/auto-prompt",
            put(cctui_server_accounts::routes::passkeys::set_auto_prompt::<crate::state::AppState>),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
}
