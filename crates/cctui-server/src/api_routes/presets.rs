use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use cctui_server_kernel::routing::{erase, get, post, put};

use crate::authz::Routes;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Authenticated;

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::GET, Method::POST],
        "/presets",
        "List your launch presets, or save one.",
        get(cctui_server_sessions::routes::presets::list::<crate::state::AppState>)
            .post(erase(cctui_server_sessions::routes::presets::create::<crate::state::AppState>)),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::GET, Method::PUT, Method::DELETE],
        "/presets/{id}",
        "Read, replace or delete one launch preset.",
        get(cctui_server_sessions::routes::presets::get_one::<crate::state::AppState>)
            .put(erase(cctui_server_sessions::routes::presets::update::<crate::state::AppState>))
            .delete(erase(
                cctui_server_sessions::routes::presets::delete::<crate::state::AppState>,
            )),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::PUT],
        "/presets/{id}/attachments",
        "Replace the files every run of a launch preset gets.",
        put(cctui_server_sessions::routes::presets::put_attachments::<crate::state::AppState>)
            .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[Method::POST],
        "/presets/{id}/run",
        "Run a launch preset now, whatever its schedule.",
        post(cctui_server_sessions::routes::presets::run::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
}
