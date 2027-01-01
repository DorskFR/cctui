//! The host's implementation of the dispatch context and hooks.
use std::sync::Arc;

use cctui_server_dispatch::dispatchers::Registry;
use cctui_server_dispatch::hooks::DispatchNotify;
use cctui_server_extras::presence;
use cctui_server_kernel::bus::Bus;
use cctui_server_notify::notify::producers;
use cctui_server_sessions::routes::context;
use cctui_server_sessions::spawn_labels;
use uuid::Uuid;

use cctui_proto::api::DispatchRequest;
use cctui_proto::features::Feature;
use cctui_server_dispatch::dispatch::{DispatchContext, DispatchEvent, DispatchNotification};
use cctui_server_dispatch::routes::dispatch::payload_adapter;
use cctui_server_kernel::auth::AuthContext;

use crate::state::AppState;
use cctui_server_notify::notify::{NewNotification, kind};

crate::impl_dispatch_account_resolution!(AppState);
crate::impl_dispatch_mint!(AppState);
crate::impl_dispatch_usage!(AppState);
crate::impl_dispatch_account_store!(AppState, pool);

impl cctui_server_dispatch::targets::dispatcher::DispatcherContext for AppState {
    async fn register_dispatcher_presence(&self, id: Uuid) {
        presence::register(self, cctui_server_extras::presence::Kind::Dispatcher, id).await;
    }
    async fn unregister_dispatcher_presence(&self, id: Uuid) {
        presence::unregister(self, cctui_server_extras::presence::Kind::Dispatcher, id).await;
    }
    async fn dispatch_reconciled(&self, notice: DispatchNotification) {
        let owner = match notice.owner {
            Some(owner) => Some(owner),
            None => cctui_server_notify::notify::instance_owner(&self.pool).await,
        };
        let session_id = notice.session_id.clone();
        DispatchContext::notify(self, notice);
        if let Some(owner) = owner {
            DispatchNotify::resolve_notices(self, owner, &[session_id]).await;
        }
    }
}

impl cctui_server_dispatch::targets::manifest::DistributionContext for AppState {
    fn distribution_url(&self) -> &str {
        &self.config.external_url
    }
    fn github_token(&self) -> Option<Arc<str>> {
        self.config.github_token.as_ref().map(cctui_secrets::Secret::get)
    }
}

impl cctui_server_dispatch::hooks::DispatchPresence for AppState {
    fn presence_pod(&self) -> &str {
        &self.presence.pod
    }
}

impl cctui_server_dispatch::hooks::DispatchSessionArchive for AppState {
    async fn archive_one(
        &self,
        session_id: &str,
        force: bool,
        initiator: cctui_proto::adapter::RemoveInitiator,
        actor: cctui_server_kernel::events::Actor,
    ) -> Result<cctui_server_kernel::sessions_types::ArchiveOutcome, sqlx::Error> {
        cctui_server_sessions::routes::sessions::archive_one(
            self, session_id, force, initiator, actor,
        )
        .await
    }
    async fn any_viewed(&self, sessions: &[String]) -> Result<bool, sqlx::Error> {
        cctui_server_sessions::session_viewers::any_viewed(&self.pool, sessions).await
    }
    async fn prompting(&self, tree: &[String]) -> bool {
        let prompts = self.permission_store.read().await;
        tree.iter().any(|s| prompts.pending_ask(s).is_some() || prompts.pending_plan(s).is_some())
            || prompts.list_pending().iter().any(|p| tree.contains(&p.session_id))
    }
}

/// Received and forwarded are `dispatch_info`, off by default.
const fn notice_kind(event: DispatchEvent) -> &'static str {
    match event {
        DispatchEvent::Received | DispatchEvent::Forwarded => kind::DISPATCH_INFO,
        DispatchEvent::Failed | DispatchEvent::CallbackLost | DispatchEvent::CallbackRefused => {
            kind::DISPATCH_FAILED
        }
    }
}

/// A registered session opens itself; otherwise the subject names the failure record.
pub fn dispatch_notice(owner: uuid::Uuid, notice: DispatchNotification) -> NewNotification {
    let (severity, tags, collapse) = match notice.event {
        DispatchEvent::Received => ("info", "inbox_tray", "dispatch"),
        DispatchEvent::Forwarded => ("info", "white_check_mark", "dispatch"),
        DispatchEvent::Failed => ("critical", "rotating_light", kind::DISPATCH_FAILED),
        // Beside the notice of the failed run, not in its place.
        DispatchEvent::CallbackLost => ("high", "warning", "dispatch_callback"),
        DispatchEvent::CallbackRefused => ("high", "warning", "dispatch_callback_refused"),
    };
    // The same for every dispatch to one address: one notice that counts them.
    let about = match notice.event {
        DispatchEvent::CallbackRefused => &notice.title,
        _ => &notice.session_id,
    };
    NewNotification {
        severity,
        tags: Some(tags.to_owned()),
        collapse_key: Some(format!("{collapse}:{about}")),
        session_id: notice.registered.then(|| notice.session_id.clone()),
        subject_kind: Some(producers::DISPATCH_SUBJECT.to_owned()),
        subject_id: Some(notice.session_id),
        body: Some(notice.message),
        ..NewNotification::new(owner, notice_kind(notice.event), notice.title)
    }
}

impl DispatchContext for AppState {
    fn dispatch_bus(&self) -> &Bus {
        &self.bus
    }
    fn dispatchers(&self) -> &Registry {
        &self.dispatchers
    }
    fn notify(&self, notice: DispatchNotification) {
        if !cctui_server_notify::notify::is_recorded(notice_kind(notice.event)) {
            return;
        }
        let owner = notice.owner;
        cctui_server_notify::notify::emit_detached_on(
            self.pool.clone(),
            &self.config,
            owner,
            move |owner| dispatch_notice(owner, notice),
        );
    }
    fn cache_spawn_capability(&self, session: &str, cap: cctui_proto::api::SpawnCapability) {
        self.spawn_capabilities.insert(session.to_owned(), cap);
    }
    async fn spawn_default_capability(&self) -> cctui_proto::api::SpawnCapability {
        crate::routes::server_settings::spawn_default_capability(self).await
    }
    async fn register_completion_webhook(
        &self,
        ctx: &AuthContext,
        req: &DispatchRequest,
        session: &str,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        register_completion_webhook(self, ctx, req, session).await
    }
    async fn remember_dispatch_context(
        &self,
        ctx: &AuthContext,
        req: &DispatchRequest,
        session: &str,
    ) {
        let uid = ctx.user_id;
        if uid.is_nil() {
            return;
        }
        if !context_record_is_callers(&self.pool, session, uid).await {
            tracing::warn!(
                %session,
                "dispatch names another user's session; its context set is left alone"
            );
            return;
        }
        let features = self.config.features;
        let mut scope = dispatch_context_scope(uid, &req.dispatcher, &req.payload);
        if features.contains(Feature::Organising) {
            let visible_to = ctx.owner_filter();
            let labels = spawn_labels::for_spawn(&self.pool, &req.label_ids, visible_to, uid).await;
            spawn_labels::remember_intent(&self.pool, session, &labels).await;
            scope.coords.label_ids = labels;
        }
        if features.contains(Feature::Context) {
            context::remember_intent(&self.pool, session, &[], &scope).await;
        } else {
            context::ownership::record(&self.pool, session, &scope).await;
        }
    }
}

/// Register a server-emitted completion webhook on `notify_url`, or failing
/// that on `reply_url` for death verdicts only. The server fires it once the
/// dispatched session dies without reaching the worker's `REPLY_URL` exit trap.
/// Scoped to a real owning user, admins included (the env admin token carries no
/// owner, so its dispatches keep the `REPLY_URL` trap only). Best-effort: a
/// registration failure never blocks the dispatch. The `task_id` echoed back is
/// the dispatch payload's `task_id` if present, else the session id.
async fn register_completion_webhook(
    state: &AppState,
    ctx: &AuthContext,
    req: &DispatchRequest,
    session_id: &str,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let target = completion_target(req)?;
    if cctui_server_dispatch::dispatch::dispatching_user(ctx).is_none() {
        tracing::warn!(session = %session_id, "no completion callback for the env admin token");
        return None;
    }
    let task_id =
        req.payload.get("task_id").and_then(serde_json::Value::as_str).unwrap_or(session_id);
    cctui_server_dispatch::webhook::register(
        state,
        session_id,
        ctx,
        target.url,
        target.secret,
        task_id,
        target.death_only,
    )
    .await
}

#[derive(Debug, PartialEq, Eq)]
struct CompletionTarget<'a> {
    url: &'a str,
    secret: Option<&'a str>,
    death_only: bool,
}

fn completion_target(req: &DispatchRequest) -> Option<CompletionTarget<'_>> {
    fn set(v: Option<&String>) -> Option<&str> {
        v.map(String::as_str).filter(|s| !s.trim().is_empty())
    }
    if let Some(url) = set(req.notify_url.as_ref()) {
        let secret = set(req.notify_secret.as_ref());
        return Some(CompletionTarget { url, secret, death_only: false });
    }
    set(req.reply_url.as_ref()).map(|url| CompletionTarget { url, secret: None, death_only: true })
}

impl DispatchNotify for AppState {
    async fn resolve_notices(&self, user_id: uuid::Uuid, session_ids: &[String]) {
        let closed = producers::dispatch_dismissed(&self.pool, user_id, session_ids).await;
        if let Err(e) = closed {
            tracing::warn!(?session_ids, "failed dispatch notices not resolved: {e}");
        }
    }
}

/// A dispatch may name an existing session id as its retry target, so the
/// context set it records must not overwrite one that belongs to someone else:
/// neither a set already keyed by that id, nor a registered session, may be
/// another user's. A lookup failure keeps the set untouched.
pub async fn context_record_is_callers(
    pool: &sqlx::PgPool,
    session_id: &str,
    uid: uuid::Uuid,
) -> bool {
    let foreign: Result<bool, sqlx::Error> = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM session_context \
                        WHERE spawn_key = $1 AND scope->>'user_id' <> $2) \
            OR EXISTS (SELECT 1 FROM sessions \
                        WHERE id = $1 AND user_id IS NOT NULL AND user_id <> $3)",
    )
    .bind(session_id)
    .bind(uid.to_string())
    .bind(uid)
    .fetch_one(pool)
    .await;
    match foreign {
        Ok(foreign) => !foreign,
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "context ownership lookup failed");
            false
        }
    }
}

/// The coordinates a dispatched worker's rules resolve against: only the
/// items its owner opted in to dispatches reach it. No human watches a worker,
/// so everything it saves through `CctuiContext` waits for approval.
pub fn dispatch_context_scope(
    uid: uuid::Uuid,
    dispatcher: &str,
    payload: &serde_json::Value,
) -> cctui_server_sessions::routes::context::StoredScope {
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    cctui_server_sessions::routes::context::StoredScope {
        user_id: uid,
        coords: cctui_server_sessions::routes::context::SpawnScope {
            machine_id: None,
            working_dir: text("working_dir").or_else(|| text("cwd")),
            label_ids: Vec::new(),
            adapter: Some(payload_adapter(payload).unwrap_or("claude-code").to_owned()),
            machine_owner: None,
            dispatch: Some(cctui_server_sessions::routes::context::DispatchCoords {
                owner: uid,
                dispatcher: Some(dispatcher.trim().to_owned()).filter(|d| !d.is_empty()),
                profile: text("profile"),
            }),
        },
        dispatched: true,
    }
}

#[cfg(test)]
mod completion_target_tests {
    use super::{CompletionTarget, completion_target};
    use cctui_proto::api::DispatchRequest;

    fn request(reply: Option<&str>, notify: Option<&str>) -> DispatchRequest {
        serde_json::from_value(serde_json::json!({
            "dispatcher": "k8s",
            "reply_url": reply,
            "notify_url": notify,
            "notify_secret": "s3",
            "payload": {},
        }))
        .unwrap()
    }

    #[test]
    fn a_dispatch_with_only_a_reply_url_arms_a_death_only_webhook_on_it() {
        assert_eq!(
            completion_target(&request(Some("https://n8n.example.test/resume/1"), None)),
            Some(CompletionTarget {
                url: "https://n8n.example.test/resume/1",
                secret: None,
                death_only: true,
            })
        );
    }

    #[test]
    fn notify_url_wins_over_reply_url() {
        assert_eq!(
            completion_target(&request(
                Some("https://r.example.test"),
                Some("https://n.example.test")
            )),
            Some(CompletionTarget {
                url: "https://n.example.test",
                secret: Some("s3"),
                death_only: false
            })
        );
        assert_eq!(completion_target(&request(None, None)), None);
        assert_eq!(completion_target(&request(Some(" "), Some(""))), None);
    }
}
