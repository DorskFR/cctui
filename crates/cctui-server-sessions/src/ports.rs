//! Calls the sessions code makes into other domains.
//!
//! The host implements each trait by forwarding to the owner's function, whose
//! leading state or pool argument is `&self`.
use std::collections::BTreeMap;
use std::future::Future;

use axum::Json;
use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterEvent, RateLimitWindow, SessionSpec};
use cctui_proto::api::capabilities::LangfuseCapability;
use cctui_proto::api::outcome::{DeclareOutcomeRequest, SessionOutcome};
use cctui_proto::api::uploads::UploadCaps;
use cctui_proto::api::{
    AddUserActionRequest, ApiError, ArchiveChildResponse, DispatchRequest, MessageChildRequest,
    SessionPlugin, SpawnCapability, SpawnChildRequest, SpawnChildResponse, SpawnRequest,
    UserAction, UserActionResolver, UserActionResult, UserActionStatus,
};
use cctui_proto::harness::HarnessReport;
use cctui_proto::hook_policy::SessionHookPolicy;
use cctui_proto::ids::{SessionId, SpawnKey};
use cctui_proto::models::MachineLiveness;
use cctui_proto::resources::MachineResources;
use cctui_proto::ws::DaemonFrameUp;
use cctui_server_kernel::accounts_types::{Account, PolicyError, SessionBinding};
use cctui_server_kernel::auth::AuthContext;
use cctui_server_kernel::blobs_types::StoredBlob;
use cctui_server_kernel::bus::BusError;
use cctui_server_kernel::dispatch_types::{
    AccountTarget, BoundAccount, DispatchResult, Forwarded, Launch, LaunchError, LimitsQuery,
    MachineSpawn, Parent, SessionLimits,
};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::extras_types::Kind;
use cctui_server_kernel::notify_types::{NewNotification, Ticked};
use cctui_server_kernel::search_types::Chunked;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Accounts: credentials, gateway env, hook policy and usage.
pub trait SessionsAccounts: Send + Sync + 'static {
    fn resume_env_for_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = BTreeMap<String, String>> + Send;
    fn resolve_session_accounts(&self, session_id: &str) -> impl Future<Output = Vec<Uuid>> + Send;
    fn usage_for_soft_limit(&self, account_id: Uuid) -> impl Future<Output = Option<Value>> + Send;
    fn current_access_token(
        &self,
        acct: &Account,
    ) -> impl Future<Output = Result<String, StatusCode>> + Send;
    fn reload_account(&self, id: Uuid) -> impl Future<Output = Option<Account>> + Send;
    fn acting_user(
        &self,
        session_id: &str,
        known: Option<Uuid>,
    ) -> impl Future<Output = Option<Uuid>> + Send;
    fn clear_orphan_block_for_session(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn clear_soft_limit_block(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn fork_env_for_session(
        &self,
        parent: &str,
        child: &str,
    ) -> impl Future<Output = Result<BTreeMap<String, String>, AppError>> + Send;
    fn resolve_session_settings(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Option<Value>> + Send;
    fn revoke_session_tokens(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn revoke_grantee_session_tokens(
        &self,
        account_id: Uuid,
        grantee: Uuid,
    ) -> impl Future<Output = ()> + Send;
    fn resolve_session_binding(
        &self,
        session_id: &str,
    ) -> impl Future<Output = SessionBinding> + Send;
    fn mint_binding_env(
        &self,
        session_id: &str,
        binding: &SessionBinding,
    ) -> impl Future<Output = Result<BTreeMap<String, String>, sqlx::Error>> + Send;
    fn binding_settings(
        &self,
        session_id: &str,
        binding: &SessionBinding,
    ) -> impl Future<Output = Option<Value>> + Send;
    fn rebind_spawn_key(
        &self,
        spawn_key: SpawnKey,
        session_id: SessionId,
    ) -> impl Future<Output = ()> + Send;
    fn record_agent_limits(
        &self,
        session_id: String,
        windows: &[RateLimitWindow],
        observed_at: Option<i64>,
    );
    fn on_token_usage(&self, event: AdapterEvent) -> impl Future<Output = sqlx::Result<()>> + Send;
    fn inherit_for_launch(
        &self,
        parent_session_id: &str,
        child_key: &str,
        spec: &mut SessionSpec,
    ) -> impl Future<Output = Result<SessionHookPolicy, PolicyError>> + Send;
    fn adopt_hook_policy(
        &self,
        launch_key: &str,
        session_id: &str,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    fn hook_policy_for_session(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<SessionHookPolicy, sqlx::Error>> + Send;
}

/// Blobs: image externalization and attachment storage.
pub trait SessionsBlobs: Send + Sync + 'static {
    fn store_blob_in(
        conn: &mut PgConnection,
        bytes: &[u8],
        media_type: Option<&str>,
    ) -> impl Future<Output = Result<StoredBlob, sqlx::Error>> + Send;
    #[allow(clippy::type_complexity)]
    fn fetch_session_blob(
        pool: &PgPool,
        session_id: &str,
        hash: &str,
    ) -> impl Future<Output = Result<Option<(Option<String>, Vec<u8>)>, sqlx::Error>> + Send;
    fn externalize(
        &self,
        session_id: &str,
        event_type: &str,
        payload: &mut Value,
    ) -> impl Future<Output = bool> + Send;
    fn externalize_event(&self, event: &mut AdapterEvent) -> impl Future<Output = ()> + Send;
    fn inline_client_rows(
        &self,
        session_id: &str,
        rows: &mut [Value],
        budget: usize,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
}

/// Dispatch: launches, children, machine policy and liveness.
pub trait SessionsDispatch: Send + Sync + 'static {
    fn capability_for(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Option<SpawnCapability>> + Send;
    fn child_spawner(&self, parent: &Parent) -> impl Future<Output = Uuid> + Send;
    fn load_parent(
        &self,
        session_id: &str,
        caller: Uuid,
    ) -> impl Future<Output = Result<Parent, AppError>> + Send;
    fn spawn_child(
        &self,
        caller: Uuid,
        session_id: &str,
        req: &SpawnChildRequest,
    ) -> impl Future<Output = Result<SpawnChildResponse, AppError>> + Send;
    /// Holds a slot and a budget, as for a child, for the session that `key`
    /// will start for the person. The limits it starts with.
    fn reserve_start(
        &self,
        caller: Uuid,
        session_id: &str,
        req: &SpawnChildRequest,
        key: Uuid,
    ) -> impl Future<Output = Result<SpawnCapability, AppError>> + Send;
    fn message_child(
        &self,
        caller: Uuid,
        session_id: &str,
        req: &MessageChildRequest,
    ) -> impl Future<Output = Result<bool, AppError>> + Send;
    fn deliver_completion(
        &self,
        caller: Uuid,
        child_id: &str,
        text: &str,
    ) -> impl Future<Output = Result<String, AppError>> + Send;
    fn archive_descendant(
        &self,
        caller: Uuid,
        session_id: &str,
        target: &str,
    ) -> impl Future<Output = Result<ArchiveChildResponse, AppError>> + Send;
    fn pending_child_count(
        &self,
        parent_id: &str,
    ) -> impl Future<Output = Result<u32, sqlx::Error>> + Send;
    fn session_limits_inspect(
        &self,
        caller: Uuid,
        session_id: &str,
        q: &LimitsQuery,
    ) -> impl Future<Output = Result<SessionLimits, AppError>> + Send;
    fn launch_durable(
        &self,
        actor: Uuid,
        spawn: MachineSpawn,
    ) -> impl Future<Output = Result<(), LaunchError>> + Send;
    fn no_daemon_detail(&self, machine: Uuid) -> impl Future<Output = &'static str> + Send;
    fn delivery_detail(
        &self,
        machine: Uuid,
        error: &BusError,
    ) -> impl Future<Output = &'static str> + Send;
    fn resolve_spawn_account(
        &self,
        target: &AccountTarget,
        req: &SpawnRequest,
    ) -> impl Future<Output = Result<BoundAccount, (StatusCode, Json<ApiError>)>> + Send;
    fn resolve_spawn_machine(
        &self,
        ctx: &AuthContext,
        machine_id: &str,
    ) -> impl Future<Output = Result<(Uuid, Uuid), (StatusCode, Json<ApiError>)>> + Send;
    fn spawn_adapter_on(
        &self,
        machine_uuid: Uuid,
        requested: Option<&str>,
        working_dir: &str,
    ) -> impl Future<Output = Result<String, (StatusCode, Json<ApiError>)>> + Send;
    fn persist_spawn_capability(
        &self,
        machine_uuid: Uuid,
        req: &SpawnRequest,
        permission_mode: Option<cctui_proto::adapter::PermissionMode>,
        token_session_id: &str,
    ) -> impl Future<Output = ()> + Send;
    fn authorize_launch(
        &self,
        ctx: &AuthContext,
        machine_uuid: Uuid,
    ) -> impl Future<Output = Result<(), AppError>> + Send;
    fn resolve_owned_machine(
        &self,
        ctx: &AuthContext,
        machine_id: &str,
    ) -> impl Future<Output = Result<(Uuid, Uuid), (StatusCode, Json<ApiError>)>> + Send;
    fn claim_spawner(
        &self,
        session_id: &str,
        spawn_key: Option<&str>,
    ) -> impl Future<Output = ()> + Send;
    fn fill_spawner(&self, session_id: &str, user_id: Uuid) -> impl Future<Output = ()> + Send;
    fn remember_spawner(
        &self,
        spawn_key: &str,
        user_id: Uuid,
        name: Option<&str>,
    ) -> impl Future<Output = ()> + Send;
    fn validate_env(&self, req: &SpawnRequest) -> Result<(), (StatusCode, Json<ApiError>)>;
    fn gateway_env_allowed(
        &self,
        user_id: Uuid,
        machine_id: Uuid,
        session_id: &str,
    ) -> impl Future<Output = Result<bool, sqlx::Error>> + Send;
    fn spawn_capability_for(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Option<SpawnCapability>> + Send;
    fn token_valid(
        &self,
        user_id: Uuid,
        session_id: &str,
        hash: &str,
    ) -> impl Future<Output = Result<Option<bool>, sqlx::Error>> + Send;
    fn queue_outcome(
        &self,
        session_id: &str,
        outcome: &DeclareOutcomeRequest,
    ) -> impl Future<Output = sqlx::Result<bool>> + Send;
    fn machine_liveness_record_and_broadcast(
        &self,
        machine_id: Uuid,
        tier: MachineLiveness,
    ) -> bool;
    fn machine_resources_record_and_broadcast(
        &self,
        machine_id: Uuid,
        resources: MachineResources,
    ) -> impl Future<Output = ()> + Send;
    fn on_heartbeat(
        &self,
        machine_id: Uuid,
        report: &HarnessReport,
    ) -> impl Future<Output = ()> + Send;
    fn cancel_dispatched_workload(&self, session_id: &str) -> impl Future<Output = bool> + Send;
    fn machine_launches_find(
        &self,
        identity: &str,
        actor: Option<Uuid>,
    ) -> impl Future<Output = Result<Option<Launch>, sqlx::Error>> + Send;
    fn machine_launches_verdict(
        &self,
        command: Uuid,
        machine: Uuid,
        owner: Uuid,
        ok: bool,
        detail: Option<&str>,
    ) -> impl Future<Output = Result<Option<Launch>, sqlx::Error>> + Send;
    fn machine_launches_registered(
        &self,
        key: &str,
        session: &str,
        machine: Uuid,
        owner: Uuid,
    ) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
    /// `dispatch::execute_dispatch` for a preset run of `ctx.user_id`, issued by
    /// the server within `ctx`'s scopes.
    fn execute_preset_dispatch(
        &self,
        ctx: &AuthContext,
        req: DispatchRequest,
    ) -> impl Future<Output = DispatchResult<Forwarded>> + Send;
    fn dispatch_archive_clamp(&self, data: &mut Value);
}

/// Extras: presence, previews, plugins, the cctuiverse and Langfuse.
pub trait SessionsExtras: Send + Sync + 'static {
    fn join_room_at_start(
        &self,
        session_id: &str,
        room: Uuid,
    ) -> impl Future<Output = Result<(), AppError>> + Send;
    fn register_conn(
        &self,
        kind: Kind,
        entity_id: Uuid,
        conn: Uuid,
    ) -> impl Future<Output = ()> + Send;
    fn unregister_conn(
        &self,
        kind: Kind,
        entity_id: Uuid,
        conn: Uuid,
    ) -> impl Future<Output = ()> + Send;
    fn hand_off_conn(&self, kind: Kind, entity_id: Uuid, from: Uuid, to: Uuid);
    /// This pod's presence id.
    fn presence_pod(&self) -> &str;
    fn preview_detach_session(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    /// End the preview downloads that ran over a closed daemon connection.
    fn preview_drop_streams_of(&self, conn: Uuid);
    fn preview_detach_machine(&self, machine_id: Uuid) -> impl Future<Output = ()> + Send;
    fn preview_on_frame(
        &self,
        machine_id: Uuid,
        daemon_user: Uuid,
        frame: DaemonFrameUp,
    ) -> impl Future<Output = ()> + Send;
    fn preview_close_session(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn turn_ended(&self, session_id: &str);
    /// What `GET /capabilities` reports about the Langfuse client.
    fn langfuse_capability(&self) -> impl Future<Output = LangfuseCapability> + Send;
    /// The setting keys an installed plugin declares; `None` when it is not installed.
    fn plugin_setting_keys(&self, id: &str) -> Option<Vec<String>>;
    fn plugin_host_token_reconcile(
        &self,
        user_id: Uuid,
        prev: Option<&Value>,
        next: &mut Value,
    ) -> impl Future<Output = sqlx::Result<()>> + Send;
    fn plugin_host_token_strip(&self, data: &mut Value);
    fn session_plugins(&self, settings: Option<&Value>) -> Vec<SessionPlugin>;
    fn sync_or_warn(&self) -> impl Future<Output = ()> + Send;
    /// The apps that can be lent: their plugins are installed and on for everybody.
    fn lendable(&self) -> Vec<crate::lending::Lendable>;
    /// The plugins that run code as the person; none while no app can be lent here.
    fn page_code(&self) -> Vec<String>;
}

/// Host-owned instance settings.
pub trait SessionsHost: Send + Sync + 'static {
    fn cached_upload_caps(&self) -> UploadCaps;
    fn record_hook_flag(&self, machine: Uuid, has_hook: bool) -> impl Future<Output = ()> + Send;
}

/// Notify: notifications and the user-action list.
pub trait SessionsNotify: Send + Sync + 'static {
    fn emit_detached<F>(&self, owner: Option<Uuid>, build: F)
    where
        F: FnOnce(Uuid) -> NewNotification + Send + 'static;
    /// `notify::emit_now`, on its own task.
    fn alert(&self, notice: NewNotification);
    fn on_outcome(&self, outcome: &SessionOutcome) -> impl Future<Output = ()> + Send;
    fn prompts_changed(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn held_settled(&self, holds: &[Uuid]) -> impl Future<Output = ()> + Send;
    /// `notify::producers::approval_over`, for a message of the user.
    fn approval_answered(&self, session_id: &str) -> impl Future<Output = ()> + Send;
    fn session_archived(&self, session_ids: &[String]) -> impl Future<Output = ()> + Send;
    fn migrate_sound(&self, data: &mut Value);
    fn clamp_settings(
        &self,
        conn: &mut PgConnection,
        data: &mut Value,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn user_actions_list(
        &self,
        session_id: &str,
    ) -> impl Future<Output = Result<Vec<UserAction>, AppError>> + Send;
    fn user_actions_add(
        &self,
        session_id: &str,
        req: &AddUserActionRequest,
    ) -> impl Future<Output = Result<UserActionResult, AppError>> + Send;
    fn user_actions_tick(
        &self,
        session_id: &str,
        id: Uuid,
        status: UserActionStatus,
        note: Option<&str>,
        by: UserActionResolver,
    ) -> impl Future<Output = Result<Ticked, AppError>> + Send;
}

/// Search: transcript indexing.
pub trait SessionsSearch: Send + Sync + 'static {
    fn chunk_event(&self, adapter_id: &str, event_type: &str, payload: Value) -> Vec<String>;
    fn index_new(&self, rows: Vec<Chunked>);
    fn reindex(&self, ids: &[i64]) -> impl Future<Output = Result<(), sqlx::Error>> + Send;
}
