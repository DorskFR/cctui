//! Per-machine command, filesystem and model routes.

use super::GET;
use crate::authz::Routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authz::{self, Authenticated, HumanWrite, Scope as ScopeAz};
use cctui_server_kernel::authz::{Action, Authn, IdFrom, ResourceKind};
use cctui_server_kernel::routing::{delete, get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    r.add(
        &[Method::DELETE],
        "/machines/{machine_id}",
        delete(
            cctui_server_accounts::identity::admin::revoke_own_machine::<crate::state::AppState>,
        ),
        Authn::Bearer,
        // In-handler: the caller's own machine only, a `404` for any other, also
        // to an admin, and a key holding every scope of the machine's.
        HumanWrite,
    )
    .add(
        &[GET],
        "/machines/{machine_id}/commands/pending",
        get(cctui_server_sessions::routes::spawn::get_machine_commands::<crate::state::AppState>),
        Authn::Bearer,
        Authenticated,
    )
    .add(
        &[GET],
        "/machines/{machine_id}/events",
        get(cctui_server_sessions::routes::events::machine_events::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[GET],
        "/machines/{machine_id}/fs/dirs",
        get(cctui_server_sessions::routes::fs::list_dirs::<crate::state::AppState>),
        Authn::Bearer,
        // Machine-owner guard: `machines.user_id`, id from the
        // `{machine_id}` path param.
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[GET],
        "/machines/{machine_id}/fs/gitinfo",
        get(cctui_server_sessions::routes::fs::git_info::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[GET],
        "/machines/{machine_id}/fs/file",
        get(cctui_server_sessions::routes::fs::read_file::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[GET],
        "/machines/{machine_id}/codex-models",
        get(
            cctui_server_sessions::routes::codex_models::get_codex_models::<crate::state::AppState>,
        ),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[Method::POST],
        "/machines/{machine_id}/codex-models/refresh",
        post(
            cctui_server_sessions::routes::codex_models::refresh_codex_models::<
                crate::state::AppState,
            >,
        ),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[GET],
        "/machines/{machine_id}/adapters",
        get(cctui_server_dispatch::machine_adapters::configuration::list::<crate::state::AppState>),
        Authn::Bearer,
        Authz::Resource(ResourceKind::Machine, Action::Read, IdFrom::Path("machine_id")),
    )
    .add(
        &[Method::PUT],
        "/machines/{machine_id}/adapters/{adapter}",
        put(cctui_server_dispatch::machine_adapters::configuration::set::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::DELETE],
        "/machines/{machine_id}/adapters/{adapter}",
        delete(
            cctui_server_dispatch::machine_adapters::configuration::reset::<crate::state::AppState>,
        ),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET],
        "/models/codex/catalog",
        get(cctui_server_sessions::routes::codex_models::get_merged_codex_models::<
            crate::state::AppState,
        >),
        Authn::Bearer,
        Authenticated,
    )
}
