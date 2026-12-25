//! cctuiverse link management. Session routes ride the session guard and also
//! refuse machine keys in the handler; the rest are `Human` and scope every
//! query to the caller.

use super::{GET, sess_read, sess_write};
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_extras::routes::cctuiverse as h;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::{Authenticated, Human, HumanWrite};
use cctui_server_kernel::routing::{get, patch, post};

const POST: Method = Method::POST;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/cctuiverse/config",
        get(h::config::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[POST],
        "/cctuiverse/join",
        post(h::join::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[Method::PATCH],
        "/cctuiverse/links/{id}",
        patch(h::update::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[POST],
        "/cctuiverse/links/{id}/close",
        post(h::close::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[GET],
        "/cctuiverse/links/{id}/messages",
        get(h::messages::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[POST],
        "/cctuiverse/links/{id}/messages/{msg}/approve",
        post(h::approve::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[POST],
        "/cctuiverse/links/{id}/messages/{msg}/drop",
        post(h::drop_message::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[POST],
        "/cctuiverse/links/{id}/messages/{msg}/release",
        post(h::release::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[POST],
        "/rooms/{id}/cctuiverse/invites",
        post(h::invite_room::<crate::state::AppState>),
        Authn::Bearer,
        HumanWrite,
    )
    .add(
        &[GET],
        "/rooms/{id}/cctuiverse/links",
        get(h::room_links::<crate::state::AppState>),
        Authn::Bearer,
        Human,
    )
    .add(
        &[POST],
        "/sessions/{id}/cctuiverse/invites",
        post(h::invite_session::<crate::state::AppState>),
        Authn::Bearer,
        sess_write(),
    )
    .add(
        &[GET],
        "/sessions/{id}/cctuiverse/links",
        get(h::session_links::<crate::state::AppState>),
        Authn::Bearer,
        sess_read(),
    )
}
