//! Per-session read routes: detail, conversation and attachments.

use super::{GET, sess_read, sess_write};
use crate::authz::Routes;
use crate::routes;
use axum::http::Method;
use cctui_server_kernel::authz::{Action, Authn, Authz, IdFrom, ResourceKind};
use cctui_server_kernel::routing::{get, patch};
use cctui_server_sessions::routes::{attachments, diagnose, fs, sessions, text_stream};

pub(super) fn register(r: Routes) -> Routes {
    r
        // Per-session routes — ownership enforced by the `Resource(Session)`
        // guard. The `enforce_route` resolves `machine_uuid ->
        // machines.user_id` and applies `admin || owner == caller` before the
        // handler (404 unknown / 403 cross-user). Reads → `Action::Read`,
        // mutations/control → `Action::Write` (the action is recorded for
        // RBAC; the owner rule is identical for both today).
        .add(
            &[GET],
            "/sessions/{id}",
            get(sessions::get_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[Method::PATCH],
            "/sessions/{id}",
            patch(sessions::rename_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_write(),
        )
        .add(
            &[GET],
            "/sessions/{id}/text",
            get(text_stream::session_text::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/conversation",
            get(sessions::get_conversation::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/search",
            get(sessions::search_conversation::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/images/{image_id}",
            get(cctui_server_sessions::routes::images::get_session_image::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/blobs/{hash}",
            get(cctui_server_blobs::routes::get_blob::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/attachments",
            get(attachments::get_session_attachments::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/linked-file",
            get(fs::read_linked_file::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/linked-file-owner",
            get(fs::linked_file_owner::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/diagnose",
            get(diagnose::diagnose_session::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/langfuse",
            get(cctui_server_extras::routes::langfuse::session_langfuse::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
        .add(
            &[GET],
            "/sessions/{id}/events",
            get(cctui_server_sessions::routes::events::session_events::<crate::state::AppState>),
            Authn::Bearer,
            sess_read(),
        )
}

pub(super) fn register_result(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/sessions/{id}/result",
        get(sessions::get_result::<crate::state::AppState>),
        Authn::Bearer,
        // A dispatch has a result before, or without, a session row.
        Authz::Resource(ResourceKind::SessionResult, Action::Read, IdFrom::Path("id")),
    )
}

pub(super) fn register_voice_notes(r: Routes) -> Routes {
    r.add(
        &[GET],
        "/sessions/{id}/voice-notes/{note_id}",
        get(routes::voice_notes::get_voice_note),
        Authn::Bearer,
        sess_read(),
    )
}
