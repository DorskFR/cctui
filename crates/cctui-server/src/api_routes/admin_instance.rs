//! Admin instance and harness auto-update routes.

use super::GET;
use crate::authz::Routes;
use crate::routes;
use axum::http::Method;
use cctui_server_kernel::auth;
use cctui_server_kernel::authz::Authn;
use cctui_server_kernel::authz::Authz::Scope as ScopeAz;
use cctui_server_kernel::routing::{erase, get, post, put};

pub(super) fn register(r: Routes) -> Routes {
    storage_and_harness(instance(r))
}

fn instance(r: Routes) -> Routes {
    r
        // Admin surface: every route is `forbid_or` (Scope::Admin).
        .add_minting(
            &[Method::POST, GET],
            "/admin/users",
            "List all users, or create a user (admin).",
            post(cctui_server_accounts::identity::admin::create_user::<crate::state::AppState>)
                .get(erase(cctui_server_accounts::identity::admin::list_users::<crate::state::AppState>)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[Method::PUT],
            "/admin/instance",
            "Set or clear the server-wide deployment name shown in the webui header (admin).",
            put(routes::instance::update),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/self-update",
            "Read or set the machine + directory the self-update agent runs on (admin).",
            get(routes::instance::get_self_update_target)
                .put(erase(routes::instance::update_self_update_target)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/spawn-defaults",
            "Read or set the default CctuiAgent limits for sessions that declare none (admin).",
            get(routes::server_settings::get_spawn_defaults)
                .put(erase(routes::server_settings::update_spawn_defaults)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/upstream-hosts",
            "Read or set the hosts per-account upstreams may reach despite the SSRF guard (admin).",
            get(routes::server_settings::get_upstream_hosts)
                .put(erase(routes::server_settings::update_upstream_hosts)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/speech",
            "Read or set the speech service (URL, encrypted API key, models, voice) (admin).",
            get(routes::server_settings::get_speech).put(erase(routes::server_settings::update_speech)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET],
            "/admin/instance/speech/catalog",
            "List the speech service's models and the voices of `?tts_model=`, default the saved one (admin).",
            get(routes::server_settings::speech_catalog),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[Method::POST],
            "/admin/instance/speech/test",
            "Check the speech service and return a short synthesized sample (admin).",
            post(routes::server_settings::test_speech),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/event-retention",
            "Read or set how many days of events are kept (admin).",
            get(routes::server_settings::get_event_retention)
                .put(erase(routes::server_settings::update_event_retention)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/room-limit",
            "Read or set how many sessions a room may hold (admin).",
            get(routes::server_settings::get_room_limit)
                .put(erase(routes::server_settings::update_room_limit)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
        .add(
            &[GET, Method::PUT],
            "/admin/instance/upload-caps",
            "Read or set the per-upload file count and size caps (admin).",
            get(routes::server_settings::get_upload_caps)
                .put(erase(routes::server_settings::update_upload_caps)),
            Authn::Bearer,
            ScopeAz(auth::Scope::Admin),
        )
}

fn storage_and_harness(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/admin/storage",
        "Database, per-session and tool-output sizes, and the tool-output lifecycle (admin).",
        get(cctui_server_extras::routes::storage_admin::overview::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::PUT],
        "/admin/storage/lifecycle",
        "Set the tool-output lifecycle rules; none keeps everything (admin).",
        put(cctui_server_extras::routes::storage_admin::update_lifecycle::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::POST],
        "/admin/storage/lifecycle/preview",
        "Estimate the rows and bytes a tool-output lifecycle rule set would free (admin).",
        post(cctui_server_extras::routes::storage_admin::preview_lifecycle::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[GET, Method::PUT],
        "/admin/harness-autoupdate",
        "Read the harness auto-update settings of every machine, or set the instance default (admin).",
        get(cctui_server_dispatch::routes::harness_update::read::<crate::state::AppState>).put(erase(cctui_server_dispatch::routes::harness_update::set_instance::<crate::state::AppState>)),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::PUT],
        "/admin/harness-autoupdate/{machine_id}",
        "Set or clear one machine's harness auto-update override (admin).",
        put(cctui_server_dispatch::routes::harness_update::set_machine::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
    .add(
        &[Method::POST],
        "/admin/harness-autoupdate/{machine_id}/restart",
        "Restart one harness's long-lived process on a machine once it is idle (admin).",
        post(cctui_server_dispatch::routes::harness_update::restart_harness::<crate::state::AppState>),
        Authn::Bearer,
        ScopeAz(auth::Scope::Admin),
    )
}
