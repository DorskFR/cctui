//! The `/api/v1` route table, shared by the server, the TUI and the webui.
//!
//! The server asserts its router against [`ROUTES`] (every registered route is
//! in the table and every table entry is registered), so a renamed path cannot
//! strand a client. The same table is emitted to TypeScript as `routes.ts`.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

pub use crate::features::Feature;

/// Prefix every [`Route::path`] hangs under.
pub const API_PREFIX: &str = "/api/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export, rename = "ApiMethod"))]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    /// `None` for a method the API does not use.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "GET" => Some(Self::Get),
            "POST" => Some(Self::Post),
            "PUT" => Some(Self::Put),
            "PATCH" => Some(Self::Patch),
            "DELETE" => Some(Self::Delete),
            _ => None,
        }
    }
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `/api/v1` endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(TS), ts(export, rename = "ApiRoute"))]
pub struct Route {
    /// Stable identifier, `{method}_{path}` slugged. What a client names.
    pub id: &'static str,
    pub method: Method,
    /// Path template under [`API_PREFIX`], with `{param}` placeholders.
    pub path: &'static str,
    pub summary: &'static str,
    /// Exported TS name of the JSON request body, when the route reads one.
    pub request: Option<&'static str>,
    /// Exported TS name of the JSON response body.
    pub response: Option<&'static str>,
    /// The switchable feature this route belongs to; `None` is core, mounted
    /// on every server. Unmounted (404) when its feature is off.
    pub feature: Option<Feature>,
}

impl Route {
    /// [`Self::path`] with `{param}` placeholders substituted from `params`,
    /// without [`API_PREFIX`]. An unknown placeholder is left in place rather
    /// than silently dropped, so a wrong call is visible in the request log
    /// instead of hitting the wrong route.
    #[must_use]
    pub fn path_with(&self, params: &[(&str, &str)]) -> String {
        let mut out = String::with_capacity(self.path.len());
        let mut rest = self.path;
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}').map(|i| open + i) else { break };
            out.push_str(&rest[..open]);
            let name = &rest[open + 1..close];
            match params.iter().find(|(k, _)| *k == name) {
                Some((_, v)) => out.push_str(v),
                None => out.push_str(&rest[open..=close]),
            }
            rest = &rest[close + 1..];
        }
        out.push_str(rest);
        out
    }

    /// [`Self::path_with`] under [`API_PREFIX`]: what a client requests.
    #[must_use]
    pub fn url(&self, params: &[(&str, &str)]) -> String {
        format!("{API_PREFIX}{}", self.path_with(params))
    }

    /// Placeholder names in the order they appear.
    #[must_use]
    pub fn params(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        let mut rest = self.path;
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}').map(|i| open + i) else { break };
            out.push(&rest[open + 1..close]);
            rest = &rest[close + 1..];
        }
        out
    }
}

/// The route with this id.
#[must_use]
pub fn by_id(id: &str) -> Option<&'static Route> {
    ROUTES.iter().find(|r| r.id == id)
}

/// The route registered for this exact method and path template.
#[must_use]
pub fn find(method: Method, path: &str) -> Option<&'static Route> {
    ROUTES.iter().find(|r| r.method == method && r.path == path)
}

macro_rules! some {
    () => {
        None
    };
    ($value:expr) => {
        Some($value)
    };
}

/// `"id": Method "path" [takes "Request"] [gives "Response"] [in Feature], "summary";`
macro_rules! routes {
    ($($id:literal: $method:ident $path:literal $(takes $request:literal)?
        $(gives $response:literal)? $(in $feature:ident)?, $summary:literal;)*) => {
        &[$(Route {
            id: $id,
            method: Method::$method,
            path: $path,
            summary: $summary,
            request: some!($($request)?),
            response: some!($($response)?),
            feature: some!($(Feature::$feature)?),
        }),*]
    };
}

/// Every `/api/v1` route, as the server registers them.
pub const ROUTES: &[Route] = routes! {
    "post_accounts_by_id_providers": Post "/accounts/{id}/providers",
        "Attach a provider credential to an account.";
    "patch_accounts_by_id_providers_by_provider": Patch "/accounts/{id}/providers/{provider_id}",
        "Edit or remove one of an account's provider credentials.";
    "delete_accounts_by_id_providers_by_provider": Delete "/accounts/{id}/providers/{provider_id}",
        "Edit or remove one of an account's provider credentials.";
    "post_accounts_by_id_providers_by_provider_move": Post "/accounts/{id}/providers/{provider_id}/move",
        "Move a provider credential to another account of the same owner.";
    "get_accounts_usage": Get "/accounts/usage" gives "AccountUsageEntry[]",
        "Usage windows of every provider credential the caller owns, in one call.";
    "get_accounts_by_id_usage": Get "/accounts/{id}/usage",
        "Get an account's usage/limits.";
    "get_accounts_by_id_usage_history": Get "/accounts/{id}/usage/history",
        "Sampled usage of one provider credential over time.";
    "get_accounts_by_id_usage_closes": Get "/accounts/{id}/usage/closes",
        "Closed usage windows of one provider credential, with unused share.";
    "get_accounts_usage_closes": Get "/accounts/usage/closes",
        "Closed usage windows of every owned credential, with unused share.";
    "get_accounts_usage_ledger": Get "/accounts/usage/ledger" gives "AccountUsageLedger",
        "Every reset of every visible credential's windows, with what went unused.";
    "post_accounts_by_id_limit_reset": Post "/accounts/{id}/limit-reset",
        "Claim a usage-limit reset on a provider credential.";
    "get_accounts_settings_catalog": Get "/accounts/settings-catalog" gives "SettingsCatalogResponse",
        "The per-account settings catalog (exposable keys, env allowlist, preset).";
    "get_accounts": Get "/accounts" gives "OAuthAccount[]",
        "List your accounts (identities + provider credentials), or create one.";
    "post_accounts": Post "/accounts" takes "CreateAccount" gives "OAuthAccount",
        "List your accounts (identities + provider credentials), or create one.";
    "post_accounts_oauth_start": Post "/accounts/oauth/start",
        "Begin an OAuth account authorization flow.";
    "post_accounts_oauth_finish": Post "/accounts/oauth/finish",
        "Complete an OAuth account authorization flow.";
    "get_accounts_by_id": Get "/accounts/{id}" gives "OAuthAccount",
        "Get, rename/re-env, or delete an account identity.";
    "patch_accounts_by_id": Patch "/accounts/{id}" takes "UpdateAccount" gives "OAuthAccount",
        "Get, rename/re-env, or delete an account identity.";
    "delete_accounts_by_id": Delete "/accounts/{id}",
        "Get, rename/re-env, or delete an account identity.";
    "put_accounts_by_id_redirect": Put "/accounts/{id}/redirect",
        "Create/overwrite a launch-time redirect rule for this account.";
    "get_accounts_by_id_tool_policy": Get "/accounts/{id}/tool-policy",
        "Get or replace the account's gateway tool-call policy.";
    "put_accounts_by_id_tool_policy": Put "/accounts/{id}/tool-policy",
        "Get or replace the account's gateway tool-call policy.";
    "get_accounts_by_id_service_tokens": Get "/accounts/{id}/service-tokens" gives "ServiceTokenRow[]" in ServiceTokens,
        "List or mint the account's service tokens.";
    "post_accounts_by_id_service_tokens": Post "/accounts/{id}/service-tokens" takes "MintServiceTokenRequest" gives "MintServiceTokenResponse" in ServiceTokens,
        "List or mint the account's service tokens.";
    "delete_accounts_by_id_service_tokens_by_token": Delete "/accounts/{id}/service-tokens/{token_id}" in ServiceTokens,
        "Revoke a service token.";
    "get_redirects": Get "/redirects",
        "The caller's live account/model redirect rules.";
    "delete_redirects_by_id": Delete "/redirects/{id}",
        "Delete a redirect rule.";
    "post_admin_users": Post "/admin/users",
        "List all users, or create a user (admin).";
    "get_admin_users": Get "/admin/users",
        "List all users, or create a user (admin).";
    "put_admin_instance": Put "/admin/instance",
        "Set or clear the server-wide deployment name shown in the webui header (admin).";
    "get_admin_instance_self_update": Get "/admin/instance/self-update" in SelfUpdate,
        "Read or set the machine + directory the self-update agent runs on (admin).";
    "put_admin_instance_self_update": Put "/admin/instance/self-update" in SelfUpdate,
        "Read or set the machine + directory the self-update agent runs on (admin).";
    "get_admin_instance_spawn_defaults": Get "/admin/instance/spawn-defaults" in ChildSessions,
        "Read or set the default CctuiAgent limits for sessions that declare none (admin).";
    "put_admin_instance_spawn_defaults": Put "/admin/instance/spawn-defaults" in ChildSessions,
        "Read or set the default CctuiAgent limits for sessions that declare none (admin).";
    "get_admin_instance_upstream_hosts": Get "/admin/instance/upstream-hosts",
        "Read or set the hosts per-account upstreams may reach despite the SSRF guard (admin).";
    "put_admin_instance_upstream_hosts": Put "/admin/instance/upstream-hosts",
        "Read or set the hosts per-account upstreams may reach despite the SSRF guard (admin).";
    "get_admin_instance_speech": Get "/admin/instance/speech" in Voice,
        "Read or set the speech service (URL, encrypted API key, models, voice) (admin).";
    "put_admin_instance_speech": Put "/admin/instance/speech" in Voice,
        "Read or set the speech service (URL, encrypted API key, models, voice) (admin).";
    "get_admin_instance_speech_catalog": Get "/admin/instance/speech/catalog" in Voice,
        "List the speech service's models and the voices of `?tts_model=`, default the saved one (admin).";
    "post_admin_instance_speech_test": Post "/admin/instance/speech/test" in Voice,
        "Check the speech service and return a short synthesized sample (admin).";
    "get_voice_config": Get "/voice/config" in Voice,
        "Whether speech is enabled and its effective models and voice.";
    "get_voice_voices": Get "/voice/voices" in Voice,
        "The voices of the instance text-to-speech model.";
    "get_voice_calls": Get "/voice/calls" gives "VoiceCalls" in Voice,
        "The caller's running call and, with `?session=`, those others hold with that session.";
    "post_voice_calls_end": Post "/voice/calls/end" takes "VoiceCallEnd" in Voice,
        "End a running call on whatever device it runs.";
    "post_voice_transcribe": Post "/voice/transcribe" in Voice,
        "Transcribe a multipart `file` audio part (size-capped) to text.";
    "post_voice_speak": Post "/voice/speak" in Voice,
        "Synthesize text to audio with the instance speech service.";
    "get_admin_instance_event_retention": Get "/admin/instance/event-retention" gives "EventRetentionInfo",
        "Read or set how many days of events are kept (admin).";
    "put_admin_instance_event_retention": Put "/admin/instance/event-retention" takes "EventRetentionRequest" gives "EventRetentionInfo",
        "Read or set how many days of events are kept (admin).";
    "get_admin_instance_room_limit": Get "/admin/instance/room-limit" gives "RoomLimitInfo" in Rooms,
        "Read or set how many sessions a room may hold (admin).";
    "put_admin_instance_room_limit": Put "/admin/instance/room-limit" takes "RoomLimitRequest" gives "RoomLimitInfo" in Rooms,
        "Read or set how many sessions a room may hold (admin).";
    "get_admin_instance_upload_caps": Get "/admin/instance/upload-caps" in Uploads,
        "Read or set the per-upload file count and size caps (admin).";
    "put_admin_instance_upload_caps": Put "/admin/instance/upload-caps" in Uploads,
        "Read or set the per-upload file count and size caps (admin).";
    "get_admin_storage": Get "/admin/storage" gives "StorageOverview",
        "Database, per-session and tool-output sizes, and the tool-output lifecycle (admin).";
    "put_admin_storage_lifecycle": Put "/admin/storage/lifecycle" takes "StorageLifecycleRules" gives "StorageLifecycleInfo",
        "Set the tool-output lifecycle rules; none keeps everything (admin).";
    "post_admin_storage_lifecycle_preview": Post "/admin/storage/lifecycle/preview" takes "StorageLifecycleRules" gives "StorageLifecyclePreview",
        "Estimate the rows and bytes a tool-output lifecycle rule set would free (admin).";
    "get_admin_harness_autoupdate": Get "/admin/harness-autoupdate" in SelfUpdate,
        "Read the harness auto-update settings of every machine, or set the instance default (admin).";
    "put_admin_harness_autoupdate": Put "/admin/harness-autoupdate" in SelfUpdate,
        "Read the harness auto-update settings of every machine, or set the instance default (admin).";
    "put_admin_harness_autoupdate_by_machine": Put "/admin/harness-autoupdate/{machine_id}" in SelfUpdate,
        "Set or clear one machine's harness auto-update override (admin).";
    "post_admin_harness_autoupdate_by_machine_restart": Post "/admin/harness-autoupdate/{machine_id}/restart" in SelfUpdate,
        "Restart one harness's long-lived process on a machine once it is idle (admin).";
    "delete_admin_users_by_id": Delete "/admin/users/{id}",
        "Revoke or update a user (admin).";
    "patch_admin_users_by_id": Patch "/admin/users/{id}",
        "Revoke or update a user (admin).";
    "delete_admin_users_by_id_purge": Delete "/admin/users/{id}/purge",
        "Hard-delete a user and all their data (admin).";
    "post_admin_users_by_id_rotate": Post "/admin/users/{id}/rotate",
        "Rotate a user's tokens (admin).";
    "get_admin_users_by_id_machines": Get "/admin/users/{id}/machines" in MachineSpawn,
        "List a user's machines (admin).";
    "get_admin_users_by_id_tokens": Get "/admin/users/{id}/tokens",
        "List a user's tokens (admin).";
    "patch_admin_users_by_id_tokens_by_token": Patch "/admin/users/{id}/tokens/{token_id}",
        "Relabel a user's token (owner or admin).";
    "delete_admin_users_by_id_tokens_by_token": Delete "/admin/users/{id}/tokens/{token_id}",
        "Revoke a user's token (admin).";
    "delete_admin_users_by_id_tokens_by_token_purge": Delete "/admin/users/{id}/tokens/{token_id}/purge",
        "Hard-delete a user's token (admin).";
    "get_admin_users_by_id_dispatch_policy": Get "/admin/users/{id}/dispatch-policy" gives "DispatchPolicy",
        "Get, replace or remove a user's dispatch policy (admin).";
    "put_admin_users_by_id_dispatch_policy": Put "/admin/users/{id}/dispatch-policy" takes "DispatchPolicyRules" gives "DispatchPolicy",
        "Get, replace or remove a user's dispatch policy (admin).";
    "delete_admin_users_by_id_dispatch_policy": Delete "/admin/users/{id}/dispatch-policy",
        "Get, replace or remove a user's dispatch policy (admin).";
    "delete_admin_machines_by_id": Delete "/admin/machines/{id}" in MachineSpawn,
        "Revoke or rename a machine (admin).";
    "patch_admin_machines_by_id": Patch "/admin/machines/{id}" in MachineSpawn,
        "Revoke or rename a machine (admin).";
    "post_admin_machines_by_id_rotate": Post "/admin/machines/{id}/rotate" in MachineSpawn,
        "Rotate a machine's key (admin).";
    "delete_admin_machines_by_id_purge": Delete "/admin/machines/{id}/purge" in MachineSpawn,
        "Hard-delete a machine (admin).";
    "get_context": Get "/context" gives "ContextItem[]" in Context,
        "List the caller's context items, create one, or edit the match of many at once.";
    "post_context": Post "/context" takes "ContextItemSpec" gives "SavedContextItem" in Context,
        "List the caller's context items, create one, or edit the match of many at once.";
    "patch_context": Patch "/context" takes "BulkContextUpdate" gives "BulkContextResponse" in Context,
        "List the caller's context items, create one, or edit the match of many at once.";
    "get_context_resolve": Get "/context/resolve" gives "ResolvedContextResponse" in Context,
        "The rules and memories a spawn into these coordinates would carry.";
    "patch_context_by_id": Patch "/context/{id}" takes "UpdateContextItemRequest" gives "SavedContextItem" in Context,
        "Edit or delete a context item.";
    "delete_context_by_id": Delete "/context/{id}" in Context,
        "Edit or delete a context item.";
    "get_context_by_id_revisions": Get "/context/{id}/revisions" gives "ContextRevision[]" in Context,
        "The saved versions of a context item, newest first.";
    "get_context_groups": Get "/context/groups" gives "MachineGroup[]" in Context,
        "List the caller's machine groups, or create one.";
    "post_context_groups": Post "/context/groups" takes "MachineGroupSpec" gives "MachineGroup" in Context,
        "List the caller's machine groups, or create one.";
    "patch_context_groups_by_id": Patch "/context/groups/{id}" takes "MachineGroupSpec" gives "MachineGroup" in Context,
        "Rename a machine group, change its members, or delete it.";
    "delete_context_groups_by_id": Delete "/context/groups/{id}" in Context,
        "Rename a machine group, change its members, or delete it.";
    "post_context_by_id_pending_approve": Post "/context/{id}/pending/approve" takes "SettlePendingRequest" gives "SavedContextItem" in Context,
        "Make an agent's proposed change to a context item live.";
    "post_context_by_id_pending_reject": Post "/context/{id}/pending/reject" takes "SettlePendingRequest" gives "SavedContextItem" in Context,
        "Drop an agent's proposed change to a context item.";
    "get_manifest_daemon": Get "/manifest/daemon" in SelfUpdate,
        "Daemon update manifest (latest version + download URLs).";
    "get_daemon_binary_by_target": Get "/daemon/binary/{target}" in SelfUpdate,
        "Download a daemon binary for a target (self-update proxy).";
    "post_sessions_dispatch": Post "/sessions/dispatch",
        "Dispatch a session to an enrolled executor (remote runner).";
    "get_sessions_dispatchers": Get "/sessions/dispatchers",
        "List dispatch targets available for a spawn.";
    "get_dispatch_records_failed": Get "/dispatch-records/failed" gives "FailedDispatch[]",
        "Dispatches the dispatcher refused or whose worker never ran to a session.";
    "get_dispatch_records_worker_jobs": Get "/dispatch-records/worker-jobs" gives "WorkerJobs",
        "Worker jobs that were lost and need the user, and those waiting for room on a node.";
    "post_dispatch_records_by_id_redispatch": Post "/dispatch-records/{id}/redispatch" gives "DispatchResponse",
        "Send a recorded dispatch again as a new dispatch.";
    "post_dispatch_records_by_id_dismiss": Post "/dispatch-records/{id}/dismiss",
        "Hide a failed dispatch from the caller's list.";
    "post_dispatch_records_dismiss_all": Post "/dispatch-records/dismiss-all" gives "DismissedDispatches",
        "Hide every failed dispatch the caller's list shows.";
    "get_dispatchers": Get "/dispatchers",
        "List enrolled dispatchers with liveness.";
    "patch_dispatchers_by_id": Patch "/dispatchers/{id}",
        "Rename or remove an enrolled dispatcher.";
    "delete_dispatchers_by_id": Delete "/dispatchers/{id}",
        "Rename or remove an enrolled dispatcher.";
    "post_dispatcher_enroll": Post "/dispatcher/enroll",
        "Enroll a new dispatcher (executor) and mint its key.";
    "get_keys": Get "/keys",
        "List your provider API keys, or store a new one.";
    "post_keys": Post "/keys",
        "List your provider API keys, or store a new one.";
    "delete_keys_by_id": Delete "/keys/{id}",
        "Delete a stored provider API key.";
    "get_labels": Get "/labels" in Organising,
        "List label definitions, or create one.";
    "post_labels": Post "/labels" in Organising,
        "List label definitions, or create one.";
    "patch_labels_by_id": Patch "/labels/{id}" in Organising,
        "Rename or delete a label definition.";
    "delete_labels_by_id": Delete "/labels/{id}" in Organising,
        "Rename or delete a label definition.";
    "post_sessions_by_id_labels": Post "/sessions/{id}/labels" in Organising,
        "Attach a label to a session.";
    "delete_sessions_by_id_labels_by_label": Delete "/sessions/{id}/labels/{label_id}" in Organising,
        "Detach a label from a session.";
    "get_machines_by_machine_commands_pending": Get "/machines/{machine_id}/commands/pending" in MachineSpawn,
        "Poll a machine's pending spawn/control commands.";
    "get_machines_by_machine_events": Get "/machines/{machine_id}/events" gives "EventPage" in MachineSpawn,
        "One machine's lifecycle events, newest first.";
    "get_machines_by_machine_fs_dirs": Get "/machines/{machine_id}/fs/dirs" in Files,
        "List directories on a machine (spawn dir picker).";
    "get_machines_by_machine_fs_gitinfo": Get "/machines/{machine_id}/fs/gitinfo" in Files,
        "Git branch / detached HEAD of a directory on a machine (spawn dir badge).";
    "get_machines_by_machine_fs_file": Get "/machines/{machine_id}/fs/file" in Files,
        "Read one file on a machine (agent-linked path): inline or blob redirect.";
    "get_machines_by_machine_adapters": Get "/machines/{machine_id}/adapters" gives "MachineAdapterInfo[]" in MachineSpawn,
        "Which harnesses a machine runs: table rows with the machine's enable/config pins.";
    "put_machines_by_machine_adapters_by_adapter": Put "/machines/{machine_id}/adapters/{adapter}" takes "SetMachineAdapterRequest" gives "MachineAdapterInfo[]" in MachineSpawn,
        "Enable, disable or configure one harness on a machine (admin).";
    "delete_machines_by_machine_adapters_by_adapter": Delete "/machines/{machine_id}/adapters/{adapter}" gives "MachineAdapterInfo[]" in MachineSpawn,
        "Drop a machine's pin for one harness, back to the table default (admin).";
    "get_machines_by_machine_codex_models": Get "/machines/{machine_id}/codex-models",
        "Machine/account-scoped codex model catalog.";
    "post_machines_by_machine_codex_models_refresh": Post "/machines/{machine_id}/codex-models/refresh",
        "Re-read every OpenAI account's codex model catalog from upstream.";
    "get_models_codex_catalog": Get "/models/codex/catalog",
        "Codex model catalog merged across every machine (newest report wins).";
    "get_events": Get "/events" gives "EventPage",
        "Lifecycle event log (sessions, machines, system), keyset-paginated newest first.";
    "get_activity": Get "/activity" gives "ActivityPage",
        "Inbox deliveries, dispatches, events and notifications merged newest first, filtered and keyset-paginated.";
    "get_harnesses": Get "/harnesses" gives "HarnessDescriptor[]",
        "The harness table: ids, families, capabilities and permission modes.";
    "get_models_by_harness": Get "/models/{harness}" gives "HarnessModels",
        "Model and effort options for a harness picker (optional machine_id).";
    "get_client_models": Get "/client/models" gives "ClientModels",
        "For a program's own key: the models it may name when it starts a session.";
    "get_meta_usage_probes": Get "/meta/usage-probes" gives "UsageProbeInfo[]",
        "The quota-probe registry, for the account usage-probe picker.";
    "get_me": Get "/me" gives "MeResponse",
        "Get the current principal (user, scopes, machine).";
    "delete_me_key": Delete "/me/key",
        "Revoke the credential this request authenticated with.";
    "get_me_hidden_owners": Get "/me/hidden-owners" gives "HiddenOwners",
        "Your hidden users and machines: their sessions stay out of your lists (admin).";
    "put_me_hidden_owners_by_kind_by_target": Put "/me/hidden-owners/{kind}/{target_id}",
        "Hide a user's or machine's sessions from your own lists (admin).";
    "delete_me_hidden_owners_by_kind_by_target": Delete "/me/hidden-owners/{kind}/{target_id}",
        "Show a hidden user's or machine's sessions in your lists again (admin).";
    "get_auth_device_by_user_code": Get "/auth/device/{user_code}" gives "DeviceAuthRequestInfo" in DeviceLogin,
        "What a pending device login is asking for.";
    "post_auth_device_by_user_code_decision": Post "/auth/device/{user_code}/decision" takes "DeviceAuthDecision" in DeviceLogin,
        "Approve or deny a device login, granting it your scopes.";
    "get_settings": Get "/settings" gives "SettingsPayload",
        "Get your user settings.";
    "put_settings": Put "/settings" takes "SettingsPayload" gives "SettingsPayload",
        "Replace your user settings.";
    "get_settings_history": Get "/settings/history" gives "SettingsHistory",
        "Your earlier settings, newest first.";
    "post_settings_history_by_id_restore": Post "/settings/history/{id}/restore" gives "SettingsPayload",
        "Put an earlier version of your settings back.";
    "post_settings_rescrub": Post "/settings/rescrub",
        "Start a privacy scan over your stored events; returns its job.";
    "get_settings_rescrub": Get "/settings/rescrub",
        "Your most recent privacy scan job, running or finished.";
    "post_settings_rescrub_cancel": Post "/settings/rescrub/cancel",
        "Cancel your running privacy scan.";
    "get_capabilities": Get "/capabilities" gives "CapabilitiesResponse",
        "List server capabilities/feature flags.";
    "post_enroll": Post "/enroll" in MachineSpawn,
        "Enroll this machine and mint its machine key.";
    "get_machines_resources": Get "/machines/resources" in MachineSpawn,
        "The caller's daemon machines with their last host CPU/memory/disk snapshot.";
    "delete_machines_by_machine": Delete "/machines/{machine_id}" in MachineSpawn,
        "Revoke one of your own machines: its key stops working.";
    "get_machines_by_machine_status": Get "/machines/{machine_id}/status" in MachineSpawn,
        "Machine connectivity/liveness snapshot (remote-enroll verification).";
    "post_deenroll": Post "/deenroll" in MachineSpawn,
        "Deenroll the current machine.";
    "get_version": Get "/version" gives "VersionInfo",
        "Server version and build info. Public; deployment fields need a token.";
    "get_passkeys": Get "/passkeys" in Passkeys,
        "List the passkeys enrolled on your account.";
    "post_passkeys_register_start": Post "/passkeys/register/start" in Passkeys,
        "Begin enrolling a passkey on your account.";
    "post_passkeys_register_finish": Post "/passkeys/register/finish" in Passkeys,
        "Finish enrolling a passkey and store the credential.";
    "post_passkeys_test_start": Post "/passkeys/test/start" in Passkeys,
        "Begin a test of an enrolled passkey without signing out.";
    "post_passkeys_test_finish": Post "/passkeys/test/finish" in Passkeys,
        "Finish a passkey test and report which key answered.";
    "patch_passkeys_by_id": Patch "/passkeys/{id}" in Passkeys,
        "Rename or revoke one of your passkeys.";
    "delete_passkeys_by_id": Delete "/passkeys/{id}" in Passkeys,
        "Rename or revoke one of your passkeys.";
    "get_admin_users_by_id_passkeys": Get "/admin/users/{id}/passkeys" gives "PasskeyListResponse" in Passkeys,
        "List a user's passkeys (admin).";
    "delete_admin_users_by_id_passkeys_by_passkey": Delete "/admin/users/{id}/passkeys/{passkey}" in Passkeys,
        "Revoke a user's passkey and end the sessions it opened (admin).";
    "put_admin_passkeys_auto_prompt": Put "/admin/passkeys/auto-prompt" in Passkeys,
        "Server-wide: try the passkey as soon as the login screen opens (admin).";
    "get_plugins": Get "/plugins" in Plugins,
        "List installed plugins with the caller's enabled flags.";
    "get_plugins_by_id_backend_by_*path": Get "/plugins/{id}/backend/{*path}" in Plugins,
        "Proxy a request to the plugin's own backend, authenticated as the caller with signed identity headers; the plugin must be instance-enabled and enabled by the caller.";
    "post_plugins_by_id_backend_by_*path": Post "/plugins/{id}/backend/{*path}" in Plugins,
        "Proxy a request to the plugin's own backend, authenticated as the caller with signed identity headers; the plugin must be instance-enabled and enabled by the caller.";
    "put_plugins_by_id_backend_by_*path": Put "/plugins/{id}/backend/{*path}" in Plugins,
        "Proxy a request to the plugin's own backend, authenticated as the caller with signed identity headers; the plugin must be instance-enabled and enabled by the caller.";
    "patch_plugins_by_id_backend_by_*path": Patch "/plugins/{id}/backend/{*path}" in Plugins,
        "Proxy a request to the plugin's own backend, authenticated as the caller with signed identity headers; the plugin must be instance-enabled and enabled by the caller.";
    "delete_plugins_by_id_backend_by_*path": Delete "/plugins/{id}/backend/{*path}" in Plugins,
        "Proxy a request to the plugin's own backend, authenticated as the caller with signed identity headers; the plugin must be instance-enabled and enabled by the caller.";
    "post_plugins_rescan": Post "/plugins/rescan" in Plugins,
        "Re-read the plugins directory (admin).";
    "get_admin_plugins": Get "/admin/plugins" in Plugins,
        "List every plugin with its source and instance toggle, or install one from a published catalog id (JSON `{catalog}`), an https URL (JSON `{url}`) or a multipart `file` upload (admin).";
    "post_admin_plugins": Post "/admin/plugins" in Plugins,
        "List every plugin with its source and instance toggle, or install one from a published catalog id (JSON `{catalog}`), an https URL (JSON `{url}`) or a multipart `file` upload (admin).";
    "get_admin_plugins_catalog": Get "/admin/plugins/catalog" in Plugins,
        "List the published plugin catalog, annotated with what this instance has installed (admin).";
    "patch_admin_plugins_by_id": Patch "/admin/plugins/{id}" in Plugins,
        "Enable or disable an installed plugin instance-wide, or uninstall it (admin).";
    "delete_admin_plugins_by_id": Delete "/admin/plugins/{id}" in Plugins,
        "Enable or disable an installed plugin instance-wide, or uninstall it (admin).";
    "get_admin_plugins_by_id_settings": Get "/admin/plugins/{id}/settings" in Plugins,
        "Read or write a plugin's instance-level settings; secret values are never returned, only whether each is set (admin).";
    "put_admin_plugins_by_id_settings": Put "/admin/plugins/{id}/settings" in Plugins,
        "Read or write a plugin's instance-level settings; secret values are never returned, only whether each is set (admin).";
    "post_admin_plugins_by_id_proxy_secret": Post "/admin/plugins/{id}/proxy-secret" in Plugins,
        "Rotate the plugin's backend-proxy signing secret and return the new value once (admin).";
    "get_sessions_by_id_previews": Get "/sessions/{id}/previews" in Previews,
        "Dev-server previews open on a session (owner only).";
    "post_sessions_by_id_previews_by_pid_ticket": Post "/sessions/{id}/previews/{pid}/ticket" in Previews,
        "Mint a 60 s single-use ticket that signs the owner into a preview host.";
    "get_profiles": Get "/profiles" gives "SessionProfile[]" in Profiles,
        "List the caller's spawn profiles, or create one.";
    "post_profiles": Post "/profiles" takes "CreateProfileRequest" gives "SessionProfile" in Profiles,
        "List the caller's spawn profiles, or create one.";
    "put_profiles_order": Put "/profiles/order" takes "ReorderProfilesRequest" gives "SessionProfile[]" in Profiles,
        "Persist the caller's profile order.";
    "patch_profiles_by_id": Patch "/profiles/{id}" takes "UpdateProfileRequest" gives "SessionProfile" in Profiles,
        "Rename, adjust or delete a spawn profile.";
    "delete_profiles_by_id": Delete "/profiles/{id}" in Profiles,
        "Rename, adjust or delete a spawn profile.";
    "get_account_pools": Get "/account-pools" gives "AccountPoolView[]" in AccountSharing,
        "List the caller's account pools, or create one.";
    "post_account_pools": Post "/account-pools" takes "CreatePoolRequest" gives "AccountPoolView" in AccountSharing,
        "List the caller's account pools, or create one.";
    "get_account_pools_usage": Get "/account-pools/usage" gives "PoolUsageView[]" in AccountSharing,
        "Every pool's quota windows aggregated per provider family: level, pace, projection.";
    "patch_account_pools_by_id": Patch "/account-pools/{id}" takes "UpdatePoolRequest" gives "AccountPoolView" in AccountSharing,
        "Edit a pool (name, strategy, failover, membership) or delete it.";
    "delete_account_pools_by_id": Delete "/account-pools/{id}" in AccountSharing,
        "Edit a pool (name, strategy, failover, membership) or delete it.";
    "get_sessions_by_id_rebinds": Get "/sessions/{id}/rebinds",
        "Every mid-run account move this session made, newest first.";
    "get_bookmarks": Get "/bookmarks" gives "Bookmark[]" in Organising,
        "List your saved messages, or save one.";
    "post_bookmarks": Post "/bookmarks" takes "CreateBookmark" gives "Bookmark" in Organising,
        "List your saved messages, or save one.";
    "patch_bookmarks_by_id": Patch "/bookmarks/{id}" takes "UpdateBookmark" gives "Bookmark" in Organising,
        "Edit a bookmark's title/note, or delete it.";
    "delete_bookmarks_by_id": Delete "/bookmarks/{id}" in Organising,
        "Edit a bookmark's title/note, or delete it.";
    "get_prompts": Get "/prompts" gives "Prompt[]" in Library,
        "List your saved prompts, or create one.";
    "post_prompts": Post "/prompts" in Library,
        "List your saved prompts, or create one.";
    "get_prompts_resolve": Get "/prompts/resolve" in Library,
        "Resolve a prompt by name/reference.";
    "get_prompts_by_id": Get "/prompts/{id}" in Library,
        "Get or delete a saved prompt.";
    "delete_prompts_by_id": Delete "/prompts/{id}" in Library,
        "Get or delete a saved prompt.";
    "get_provider_status": Get "/provider-status",
        "What each upstream provider family reports on its status page.";
    "get_rooms": Get "/rooms" in Rooms,
        "List rooms, for the picker.";
    "patch_rooms_by_id": Patch "/rooms/{id}" in Rooms,
        "Rename/archive, or delete a room.";
    "delete_rooms_by_id": Delete "/rooms/{id}" in Rooms,
        "Rename/archive, or delete a room.";
    "put_sessions_by_id_room": Put "/sessions/{id}/room" in Rooms,
        "Put this session in a room (by id or name), or take it out of one.";
    "delete_sessions_by_id_room": Delete "/sessions/{id}/room" in Rooms,
        "Put this session in a room (by id or name), or take it out of one.";
    "get_cctuiverse_config": Get "/cctuiverse/config" in Federation,
        "Whether cctuiverse links are enabled on this server.";
    "post_cctuiverse_join": Post "/cctuiverse/join" in Federation,
        "Join a cctuiverse invite with one of your sessions.";
    "patch_cctuiverse_links_by_id": Patch "/cctuiverse/links/{id}" in Federation,
        "Change a cctuiverse link's settings.";
    "post_cctuiverse_links_by_id_close": Post "/cctuiverse/links/{id}/close" in Federation,
        "Close a cctuiverse link, or revoke a pending invite.";
    "get_cctuiverse_links_by_id_messages": Get "/cctuiverse/links/{id}/messages" in Federation,
        "Held inbound and review-pending outbound messages of a link.";
    "post_cctuiverse_links_by_id_messages_by_msg_approve": Post "/cctuiverse/links/{id}/messages/{msg}/approve" in Federation,
        "Send a review-pending outbound message.";
    "post_cctuiverse_links_by_id_messages_by_msg_drop": Post "/cctuiverse/links/{id}/messages/{msg}/drop" in Federation,
        "Discard a held or review-pending message.";
    "post_cctuiverse_links_by_id_messages_by_msg_release": Post "/cctuiverse/links/{id}/messages/{msg}/release" in Federation,
        "Deliver a held inbound message now.";
    "post_rooms_by_id_cctuiverse_invites": Post "/rooms/{id}/cctuiverse/invites" in Federation,
        "Invite a session on another cctui into this room.";
    "get_rooms_by_id_cctuiverse_links": Get "/rooms/{id}/cctuiverse/links" in Federation,
        "This room's cctuiverse links, pending invites included.";
    "post_sessions_by_id_cctuiverse_invites": Post "/sessions/{id}/cctuiverse/invites" in Federation,
        "Invite a session on another cctui to link with this one.";
    "get_sessions_by_id_cctuiverse_links": Get "/sessions/{id}/cctuiverse/links" in Federation,
        "This session's cctuiverse links, pending invites included.";
    "post_sessions_archive": Post "/sessions/archive" gives "BatchArchiveResponse",
        "Archive a batch of sessions by id.";
    "post_sessions_unarchive": Post "/sessions/unarchive",
        "Unarchive a batch of sessions by id.";
    "post_sessions_pin": Post "/sessions/pin" in Organising,
        "Pin a batch of sessions by id.";
    "post_sessions_unpin": Post "/sessions/unpin" in Organising,
        "Unpin a batch of sessions by id.";
    "post_sessions_by_id_launch": Post "/sessions/{id}/launch" in Drafts,
        "Launch a draft session into a live spawn.";
    "post_sessions_by_id_discard": Post "/sessions/{id}/discard" in Drafts,
        "Discard a draft session.";
    "post_sessions_by_id_schedule_launch": Post "/sessions/{id}/schedule-launch" in Scheduling,
        "Queue a draft session to launch later.";
    "post_sessions_by_id_schedule_repeat": Post "/sessions/{id}/schedule-repeat" takes "RepeatDraftRequest" gives "LaunchPreset" in Automation,
        "Turn a draft session into a repeating schedule.";
    "post_sessions_by_id_cancel_launch": Post "/sessions/{id}/cancel-launch" in Scheduling,
        "Cancel a draft session's queued launch.";
    "put_sessions_by_id_draft": Put "/sessions/{id}/draft" in Drafts,
        "Replace a draft session's stored spawn payload in place.";
    "put_sessions_by_id_draft_attachments": Put "/sessions/{id}/draft-attachments" in Drafts,
        "Replace a draft session's stored attachments.";
    "post_sessions_by_id_interrupt": Post "/sessions/{id}/interrupt",
        "Interrupt a session's current turn.";
    "get_sessions_by_id_guard": Get "/sessions/{id}/guard",
        "The session's mirrored workflow-guard step, if the pod reported one.";
    "post_sessions_by_id_guard_transition": Post "/sessions/{id}/guard/transition" takes "GuardTransitionRequest" gives "SpawnResponse",
        "Ask the session's workflow guard to move to a step.";
    "post_sessions_by_id_resume": Post "/sessions/{id}/resume" gives "SpawnResponse" in MachineSpawn,
        "Resume an exited session.";
    "post_sessions_by_id_set_model": Post "/sessions/{id}/set-model",
        "Change a session's model.";
    "post_sessions_by_id_switch_account": Post "/sessions/{id}/switch-account",
        "Switch the account backing a session.";
    "get_sessions_by_id_bindings": Get "/sessions/{id}/bindings",
        "List a session's per-family account bindings.";
    "post_sessions_register": Post "/sessions/register" in MachineSpawn,
        "Register a session the daemon just launched.";
    "post_sessions_by_id_deregister": Post "/sessions/{id}/deregister" in MachineSpawn,
        "Deregister a session (mark it gone).";
    "post_sessions_spawn": Post "/sessions/spawn" in MachineSpawn,
        "Spawn a new session on a machine, with optional file uploads.";
    "post_uploads": Post "/uploads" takes "UploadRequest" gives "UploadState" in Uploads,
        "Begin the upload of one file in parts.";
    "get_uploads_by_id": Get "/uploads/{id}" gives "UploadState" in Uploads,
        "Which parts of an upload have arrived, to resume it.";
    "delete_uploads_by_id": Delete "/uploads/{id}" in Uploads,
        "Cancel an upload and remove what arrived of it.";
    "put_uploads_by_id_parts_by_part": Put "/uploads/{id}/parts/{part}" in Uploads,
        "Send one part of an upload as the raw request body.";
    "post_uploads_by_id_finish": Post "/uploads/{id}/finish" gives "UploadedFile" in Uploads,
        "Make a file of the parts, to name it in a later request.";
    "post_sessions_by_id_files": Post "/sessions/{id}/files" in Uploads,
        "Attach files to a live session mid-conversation.";
    "get_sessions": Get "/sessions",
        "List your sessions (admin: all).";
    "get_sessions_stats": Get "/sessions/stats",
        "Aggregate session counts/status stats.";
    "get_sessions_stats_tokens": Get "/sessions/stats/tokens",
        "Token-usage stats across sessions.";
    "get_sessions_stats_usage": Get "/sessions/stats/usage",
        "Overview usage analytics: tokens over time, per-model, heatmap.";
    "get_sessions_stats_cache_busts": Get "/sessions/stats/cache-busts",
        "Dollars lost to prompt-cache busts per day, by reason.";
    "get_sessions_search": Get "/sessions/search",
        "Full-text search across your sessions.";
    "get_sessions_search_values": Get "/sessions/search/values" in TranscriptSearch,
        "Autocomplete values for a search field.";
    "get_sessions_recent_dirs": Get "/sessions/recent-dirs" in MachineSpawn,
        "List recently used working directories.";
    "post_sessions_by_id_message": Post "/sessions/{id}/message",
        "Send a message to a live session.";
    "get_sessions_by_id_messages_scheduled": Get "/sessions/{id}/messages/scheduled" in Scheduling,
        "List a session's scheduled messages.";
    "patch_sessions_by_id_messages_scheduled_by_queue": Patch "/sessions/{id}/messages/scheduled/{queue_id}" in Scheduling,
        "Edit/reschedule or cancel a scheduled message.";
    "delete_sessions_by_id_messages_scheduled_by_queue": Delete "/sessions/{id}/messages/scheduled/{queue_id}" in Scheduling,
        "Edit/reschedule or cancel a scheduled message.";
    "post_sessions_by_id_messages_scheduled_by_queue_send_now": Post "/sessions/{id}/messages/scheduled/{queue_id}/send-now" in Scheduling,
        "Deliver a scheduled message immediately.";
    "post_sessions_by_id_kill": Post "/sessions/{id}/kill",
        "Kill a session's underlying process.";
    "get_sessions_by_id_pins": Get "/sessions/{id}/pins" in Organising,
        "List the caller's pinned messages in a session.";
    "post_sessions_by_id_pins": Post "/sessions/{id}/pins" in Organising,
        "Pin a message (by stream seq) in a session.";
    "delete_sessions_by_id_pins_by_seq": Delete "/sessions/{id}/pins/{seq}" in Organising,
        "Unpin a message in a session.";
    "post_sessions_by_id_seen": Post "/sessions/{id}/seen",
        "Mark this session's messages seen for the caller.";
    "get_sessions_by_id_brief": Get "/sessions/{id}/brief",
        "Render a session's user/assistant transcript as a capped markdown brief.";
    "get_sessions_by_id_thread": Get "/sessions/{id}/thread" gives "SessionThreadResponse" in Automation,
        "List the follow-up thread a session belongs to, oldest first.";
    "post_sessions_by_id_followup": Post "/sessions/{id}/followup" takes "FollowupRequest" gives "FollowupResponse" in Automation,
        "Continue a session in a new one and swap it in once it registers.";
    "put_sessions_by_id_auto_followup": Put "/sessions/{id}/auto-followup" takes "AutoFollowupOverride" gives "SessionListItem" in Automation,
        "Set or clear a session's auto follow-up override.";
    "put_sessions_by_id_voice": Put "/sessions/{id}/voice" takes "VoiceOverride" gives "SessionListItem" in Voice,
        "Set or clear the voice and speed a session speaks with.";
    "post_sessions_by_id_fork": Post "/sessions/{id}/fork" in MachineSpawn,
        "Fork a session into a new one.";
    "put_sessions_by_id_agent_answers": Put "/sessions/{id}/agent-answers" takes "AgentAnswersRequest" in ChildSessions,
        "Let a session answer its children's permission prompts, or stop that.";
    "post_sessions_by_id_detach": Post "/sessions/{id}/detach" in ChildSessions,
        "Detach a child session from its parent.";
    "post_sessions_by_id_auto_approve": Post "/sessions/{id}/auto-approve" in AutoApprove,
        "Toggle auto-approval of tool-use for a session.";
    "post_sessions_by_id_archive": Post "/sessions/{id}/archive",
        "Archive a single session.";
    "post_sessions_by_id_unarchive": Post "/sessions/{id}/unarchive",
        "Unarchive a single session.";
    "post_sessions_by_id_pin": Post "/sessions/{id}/pin" in Organising,
        "Pin a single session.";
    "post_sessions_by_id_unpin": Post "/sessions/{id}/unpin" in Organising,
        "Unpin a single session.";
    "post_sessions_by_id_keepalive": Post "/sessions/{id}/keepalive" in Automation,
        "Set or clear the session's prompt-cache keep-alive schedule.";
    "get_sessions_by_id_hook_policy": Get "/sessions/{id}/hook-policy" gives "SessionHookPolicy",
        "Read the hook rules the session was launched with.";
    "get_sessions_by_id_settings": Get "/sessions/{id}/settings" gives "SessionSettings",
        "Read or change the settings one session has differently.";
    "put_sessions_by_id_settings": Put "/sessions/{id}/settings" takes "SessionSettingsRequest" gives "SessionSettings",
        "Read or change the settings one session has differently.";
    "get_sessions_by_id_tool_guard": Get "/sessions/{id}/tool-guard" gives "ToolGuardState",
        "Read or toggle the session's gateway tool-guard bypass.";
    "put_sessions_by_id_tool_guard": Put "/sessions/{id}/tool-guard" takes "ToolGuardRequest" gives "ToolGuardState",
        "Read or toggle the session's gateway tool-guard bypass.";
    "patch_sessions_by_id_plugins_by_plugin": Patch "/sessions/{id}/plugins/{plugin_id}" in Plugins,
        "Set or clear a session's per-plugin data slot.";
    "get_sessions_by_id": Get "/sessions/{id}",
        "Get one session's details.";
    "patch_sessions_by_id": Patch "/sessions/{id}",
        "Rename a session.";
    "get_sessions_by_id_conversation": Get "/sessions/{id}/conversation",
        "Fetch a session's normalized conversation transcript.";
    "get_sessions_by_id_text": Get "/sessions/{id}/text",
        "Follow a session's reply text as newline-delimited JSON, with a client key only.";
    "get_sessions_by_id_result": Get "/sessions/{id}/result" gives "SessionResult",
        "Completion state and final assistant text of a session.";
    "get_sessions_by_id_search": Get "/sessions/{id}/search" in TranscriptSearch,
        "Find-in-conversation hit list for one session's transcript.";
    "get_sessions_by_id_images_by_image": Get "/sessions/{id}/images/{image_id}",
        "Fetch an agent-posted image blob.";
    "get_sessions_by_id_blobs_by_hash": Get "/sessions/{id}/blobs/{hash}",
        "Resolve a content-addressed embedded-attachment blob.";
    "get_sessions_by_id_attachments": Get "/sessions/{id}/attachments" in Uploads,
        "List the files the user uploaded into a session (served via blobs).";
    "get_sessions_by_id_linked_file": Get "/sessions/{id}/linked-file" in Files,
        "Read a path linked in this session or the one that linked it, on its machine.";
    "get_sessions_by_id_linked_file_owner": Get "/sessions/{id}/linked-file-owner" in Files,
        "Which session and machine linked a path, when this session did not.";
    "get_sessions_by_id_diagnose": Get "/sessions/{id}/diagnose",
        "Snapshot everything the daemon knows about a session, dated.";
    "get_sessions_by_id_langfuse": Get "/sessions/{id}/langfuse" in Observability,
        "Langfuse cost/usage rollup for a session.";
    "get_sessions_by_id_events": Get "/sessions/{id}/events" gives "EventPage",
        "One session's lifecycle events, newest first.";
    "get_sessions_by_id_voice_notes_by_note": Get "/sessions/{id}/voice-notes/{note_id}" in Voice,
        "Fetch an agent voice note's audio.";
    "get_accounts_by_id_shares": Get "/accounts/{id}/shares" in AccountSharing,
        "List or grant shares of an account to other users.";
    "post_accounts_by_id_shares": Post "/accounts/{id}/shares" in AccountSharing,
        "List or grant shares of an account to other users.";
    "delete_accounts_by_id_shares_by_user": Delete "/accounts/{id}/shares/{user_id}" in AccountSharing,
        "Revoke a user's share of an account.";
    "get_by_resource_type_by_id_shares": Get "/{resource_type}/{id}/shares" in AccountSharing,
        "List or grant shares of a resource to other users.";
    "post_by_resource_type_by_id_shares": Post "/{resource_type}/{id}/shares" in AccountSharing,
        "List or grant shares of a resource to other users.";
    "delete_by_resource_type_by_id_shares_by_user": Delete "/{resource_type}/{id}/shares/{user_id}" in AccountSharing,
        "Revoke a user's share of a resource.";
    "get_permissions_pending": Get "/permissions/pending",
        "List pending tool-use permission requests.";
    "get_waiting": Get "/waiting" gives "WaitingList",
        "Everything that waits for an answer from you, across sessions.";
    "get_skills_index": Get "/skills/index" in Library,
        "List available skills.";
    "put_skills_by_name": Put "/skills/{name}" in Library,
        "Upload or fetch a skill bundle by name.";
    "get_skills_by_name": Get "/skills/{name}" in Library,
        "Upload or fetch a skill bundle by name.";
    "get_sessions_by_id_context": Get "/sessions/{id}/context" gives "SessionContextResponse" in Context,
        "The rules and memories a session was given.";
    "post_sessions_by_id_context": Post "/sessions/{id}/context" takes "AttachContextRequest" gives "AttachContextResponse" in Context,
        "Attach memories to a live session (owner only).";
    "get_sessions_by_id_user_actions": Get "/sessions/{id}/user-actions",
        "What the agent is waiting on from the user.";
    "post_sessions_by_id_user_actions_by_aid_tick": Post "/sessions/{id}/user-actions/{aid}/tick",
        "Resolve one user action as the user (done or dropped).";
    "post_sessions_by_id_user_actions_by_aid_answer": Post "/sessions/{id}/user-actions/{aid}/answer" takes "AnswerUserActionRequest" gives "UserActionAnswered",
        "Answer one user action with its options or own words; the agent gets it as a message.";
    "delete_sessions_by_id_user_actions_by_aid_answer": Delete "/sessions/{id}/user-actions/{aid}/answer" gives "UserActionAnswered",
        "Take an answer back, as long as it has not gone to the agent.";
    "get_presets": Get "/presets" gives "LaunchPreset" in Automation,
        "List your launch presets, or save one.";
    "post_presets": Post "/presets" takes "LaunchPresetRequest" gives "LaunchPreset" in Automation,
        "List your launch presets, or save one.";
    "get_presets_by_id": Get "/presets/{id}" gives "LaunchPreset" in Automation,
        "Read, replace or delete one launch preset.";
    "put_presets_by_id": Put "/presets/{id}" takes "LaunchPresetRequest" gives "LaunchPreset" in Automation,
        "Read, replace or delete one launch preset.";
    "delete_presets_by_id": Delete "/presets/{id}" in Automation,
        "Read, replace or delete one launch preset.";
    "put_presets_by_id_attachments": Put "/presets/{id}/attachments" gives "LaunchPreset" in Automation,
        "Replace the files every run of a launch preset gets.";
    "post_presets_by_id_run": Post "/presets/{id}/run" gives "PresetRun" in Automation,
        "Run a launch preset now, whatever its schedule.";
    "post_hooks_by_id": Post "/hooks/{id}" gives "WebhookReceipt" in Automation,
        "Deliver a signed webhook: its HMAC is the only credential.";
    "get_webhooks": Get "/webhooks" gives "Webhook[]" in Automation,
        "List your inbound webhooks, or create one and read its secret once.";
    "post_webhooks": Post "/webhooks" takes "WebhookRequest" gives "WebhookSecret" in Automation,
        "List your inbound webhooks, or create one and read its secret once.";
    "get_webhooks_by_id": Get "/webhooks/{id}" gives "Webhook" in Automation,
        "Read, replace or delete one inbound webhook.";
    "put_webhooks_by_id": Put "/webhooks/{id}" takes "WebhookRequest" gives "Webhook" in Automation,
        "Read, replace or delete one inbound webhook.";
    "delete_webhooks_by_id": Delete "/webhooks/{id}" in Automation,
        "Read, replace or delete one inbound webhook.";
    "post_webhooks_by_id_secret": Post "/webhooks/{id}/secret" gives "WebhookSecret" in Automation,
        "Replace a webhook's signing secret and read the new one once.";
    "get_webhooks_by_id_deliveries": Get "/webhooks/{id}/deliveries" gives "WebhookDelivery[]" in Automation,
        "A webhook's delivery log: dispatched, duplicate, rejected, rate limited.";
    "post_inbox_lanes_by_id_pause": Post "/inbox/lanes/{id}/pause" in Automation,
        "Pause an inbox lane: its events wait until it is resumed.";
    "post_inbox_lanes_by_id_resume": Post "/inbox/lanes/{id}/resume" in Automation,
        "Resume a paused inbox lane and deliver what waited.";
    "post_inbox_events": Post "/inbox/events" in Automation,
        "Queue an event into a session's inbox lane, deduplicated by source id.";
    "get_inbox_events": Get "/inbox/events" in Automation,
        "List your inbox events, by lane and status.";
    "get_inbox_events_by_id": Get "/inbox/events/{id}" in Automation,
        "Read one inbox event, or cancel it while pending or dead.";
    "delete_inbox_events_by_id": Delete "/inbox/events/{id}" in Automation,
        "Read one inbox event, or cancel it while pending or dead.";
    "post_inbox_events_by_id_retry": Post "/inbox/events/{id}/retry" in Automation,
        "Return a dead inbox event to pending with its attempts reset.";
    "get_notifications": Get "/notifications" gives "NotificationList",
        "List your notifications, open or all, with the unread count.";
    "get_notifications_endpoints": Get "/notifications/endpoints",
        "List where your notifications reach you, or add a place.";
    "post_notifications_endpoints": Post "/notifications/endpoints" takes "CreateNotificationEndpoint" gives "NotificationEndpoint",
        "List where your notifications reach you, or add a place.";
    "delete_notifications_endpoints_by_id": Delete "/notifications/endpoints/{id}",
        "Remove one of your notification endpoints.";
    "post_notifications_endpoints_by_id_test": Post "/notifications/endpoints/{id}/test" gives "NotificationTestSent",
        "Send a test notification to one endpoint only.";
    "get_notifications_settings": Get "/notifications/settings" gives "NotificationSettings",
        "Your notification settings with every default filled in.";
    "get_notifications_vapid_key": Get "/notifications/vapid-key" gives "VapidKey",
        "The public VAPID key a browser subscribes to Web Push with.";
    "post_notifications_read_all": Post "/notifications/read-all" gives "NotificationReadAll",
        "Mark every unread notification read.";
    "post_notifications_clear_all": Post "/notifications/clear-all" gives "NotificationClearAll",
        "Clear every notification from the list; ones a run waits on need confirm=true and expire.";
    "post_notifications_by_id_read": Post "/notifications/{id}/read" gives "NotificationTransition",
        "Mark one notification read.";
    "post_notifications_by_id_act": Post "/notifications/{id}/act" takes "NotificationActRequest" gives "NotificationTransition",
        "Answer a notification with one of its actions; the first answer wins.";
    "post_notifications_by_id_dismiss": Post "/notifications/{id}/dismiss" gives "NotificationTransition",
        "Dismiss a notification; one a run waits on needs confirm=true and expires.";
    "get_drafts": Get "/drafts" gives "DraftList" in Drafts,
        "List your unsent drafts.";
    "get_drafts_by_*key": Get "/drafts/{*key}" gives "Draft" in Drafts,
        "Read, save or discard one draft.";
    "put_drafts_by_*key": Put "/drafts/{*key}" takes "PutDraftRequest" in Drafts,
        "Read, save or discard one draft.";
    "delete_drafts_by_*key": Delete "/drafts/{*key}" in Drafts,
        "Read, save or discard one draft.";
    "get_spawn_memory": Get "/spawn-memory" gives "SpawnMemoryPayload" in MachineSpawn,
        "Get or replace your remembered spawn configuration per target.";
    "put_spawn_memory": Put "/spawn-memory" takes "SpawnMemoryPayload" gives "SpawnMemoryPayload" in MachineSpawn,
        "Get or replace your remembered spawn configuration per target.";
    "post_users_by_id_tokens": Post "/users/{id}/tokens",
        "Mint a token for a user (self or admin).";
    "get_users_by_id_acls": Get "/users/{id}/acls",
        "Get a user's scope ceiling (self or admin).";
    "patch_users_by_id_acls": Patch "/users/{id}/acls",
        "Set a user's scope ceiling (admin).";
    "get_users_by_id_keys": Get "/users/{id}/keys",
        "List or mint a user's API keys (self or admin).";
    "post_users_by_id_keys": Post "/users/{id}/keys",
        "List or mint a user's API keys (self or admin).";
    "delete_users_by_id_keys_by_kid": Delete "/users/{id}/keys/{kid}",
        "Revoke a user's API key (admin).";
    "patch_users_by_id_keys_by_kid_acls": Patch "/users/{id}/keys/{kid}/acls",
        "Set a key's scope grant (admin).";
    "get_users_by_id_keys_by_kid_purge": Get "/users/{id}/keys/{kid}/purge" gives "ClientKeyPurge" in MachineSpawn,
        "Dry run: which sessions of a client key would be deleted now, and which stay and why (self or admin, a person).";
    "put_users_by_id_keys_by_kid_purge": Put "/users/{id}/keys/{kid}/purge" takes "ClientKeyPurgeRequest" in MachineSpawn,
        "Set after how many quiet hours the sessions of a client key are deleted for good; has to be confirmed (self or admin, a person).";
    "post_users_by_id_keys_by_kid_purge_confirm": Post "/users/{id}/keys/{kid}/purge/confirm" takes "ClientKeyPurgeRequest" in MachineSpawn,
        "Confirm that deletion for exactly these hours; nothing is deleted before (self or admin, a person).";
    "post_version_refresh": Post "/version/refresh" in SelfUpdate,
        "Probe upstream for a newer release now instead of waiting out the background interval.";
    "get_version_changelog": Get "/version/changelog" gives "ChangelogResponse" in SelfUpdate,
        "Release notes of every upstream release newer than this server.";
    "post_version_self_update": Post "/version/self-update" in SelfUpdate,
        "Deploy the newer release: the machine's own update hook when it has one, a YOLO agent otherwise (admin).";
    "get_version_self_update": Get "/version/self-update" in SelfUpdate,
        "The most recent update-hook run and where it got to.";
    "post_otlp_v1_traces": Post "/otlp/v1/traces" in Observability,
        "Forward the webui's OTLP trace export to this server's collector.";
    "get_lending": Get "/lending" gives "LentApp[]" in Plugins,
        "The caller's apps that can be lent, whether each runs, and the session that has it.";
    "get_lending_orders": Get "/lending/orders" in Plugins,
        "For such an app itself: who has it, and what its owner said to that session.";
    "put_sessions_by_id_lending_by_app": Put "/sessions/{id}/lending/{app}" in Plugins,
        "Lend an app to this session.";
    "delete_sessions_by_id_lending_by_app": Delete "/sessions/{id}/lending/{app}" in Plugins,
        "Take a lent app back from this session.";
    "post_page_errors": Post "/page-errors" in Observability,
        "Write an error of the web page to the server's log, without what was on the page.";
    "post_users_by_id_keys_revoke": Post "/users/{id}/keys/revoke" takes "RevokeKeysRequest" gives "RevokeKeysResponse",
        "Revoke several of a user's API keys at once, with one outcome per key (self or admin).";
    "put_sessions_by_id_auto_archive": Put "/sessions/{id}/auto-archive" takes "AutoArchiveRequest",
        "Archive a session once its current turn ends, or cancel that.";
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique() {
        let mut seen: Vec<&str> = ROUTES.iter().map(|r| r.id).collect();
        seen.sort_unstable();
        let before = seen.len();
        seen.dedup();
        assert_eq!(before, seen.len(), "duplicate route id");
    }

    #[test]
    fn method_and_path_pairs_are_unique() {
        let mut seen: Vec<(Method, &str)> = ROUTES.iter().map(|r| (r.method, r.path)).collect();
        seen.sort_unstable_by_key(|(m, p)| (m.as_str(), *p));
        let before = seen.len();
        seen.dedup();
        assert_eq!(before, seen.len(), "duplicate method+path");
    }

    #[test]
    fn paths_are_rooted_and_templated() {
        for r in ROUTES {
            assert!(r.path.starts_with('/'), "{}: path must start with /", r.id);
            assert!(!r.path.contains(API_PREFIX), "{}: path must not repeat the prefix", r.id);
            assert!(!r.summary.is_empty(), "{}: every route documents itself", r.id);
            assert_eq!(
                r.path.matches('{').count(),
                r.path.matches('}').count(),
                "{}: unbalanced placeholder",
                r.id
            );
        }
    }

    #[test]
    fn url_substitutes_named_params() {
        let r = find(Method::Patch, "/profiles/{id}").expect("route");
        assert_eq!(r.path_with(&[("id", "abc")]), "/profiles/abc");
        assert_eq!(r.url(&[("id", "abc")]), "/api/v1/profiles/abc");
        assert_eq!(r.params(), vec!["id"]);
        assert_eq!(r.url(&[]), "/api/v1/profiles/{id}");
        let get = find(Method::Get, "/me").expect("route");
        assert_eq!(get.url(&[]), "/api/v1/me");
        assert_eq!(get.path_with(&[]), "/me");
        assert!(get.params().is_empty());
        let two = find(Method::Delete, "/sessions/{id}/labels/{label_id}").expect("route");
        assert_eq!(two.params(), vec!["id", "label_id"]);
        assert_eq!(two.url(&[("id", "s1"), ("label_id", "l2")]), "/api/v1/sessions/s1/labels/l2");
    }

    #[test]
    fn every_method_of_a_path_shares_one_feature() {
        for r in ROUTES {
            for other in ROUTES.iter().filter(|o| o.path == r.path) {
                assert_eq!(
                    r.feature, other.feature,
                    "{} and {} share a path but not a feature: the server mounts a path whole",
                    r.id, other.id
                );
            }
        }
    }

    #[test]
    fn route_feature_serializes_by_name() {
        let r = find(Method::Post, "/voice/speak").expect("route");
        assert_eq!(serde_json::to_value(r).unwrap()["feature"], "voice");
        let core = find(Method::Get, "/me").expect("route");
        assert!(serde_json::to_value(core).unwrap()["feature"].is_null());
    }

    #[test]
    fn lookup_by_id_round_trips() {
        for r in ROUTES {
            assert_eq!(by_id(r.id).map(|f| (f.method, f.path)), Some((r.method, r.path)));
        }
    }
}

/// The TypeScript form of [`ROUTES`], emitted next to the ts-rs bindings so
/// the webui endpoint helpers read the same table the server is asserted
/// against.
#[cfg(test)]
#[must_use]
pub fn typescript() -> String {
    use std::fmt::Write as _;

    let quote = |v: Option<&str>| v.map_or_else(|| "null".to_owned(), |s| format!("\"{s}\""));
    let mut out = String::new();
    out.push_str(
        "// AUTO-GENERATED by cctui-proto (api::routes::typescript) — do not edit.\n\
         import type { ApiMethod } from './ApiMethod';\n\
         import type { ApiRoute } from './ApiRoute';\n\n\
         export type { ApiMethod, ApiRoute };\n\n",
    );
    let _ = writeln!(out, "export const API_PREFIX = \"{API_PREFIX}\";\n");
    out.push_str("export const ROUTES = [\n");
    for r in ROUTES {
        let _ = writeln!(
            out,
            "  {{ id: \"{}\", method: \"{}\", path: \"{}\", summary: {}, request: {}, \
             response: {}, feature: {} }},",
            r.id,
            r.method,
            r.path,
            serde_json::to_string(r.summary).unwrap_or_else(|_| "\"\"".to_owned()),
            quote(r.request),
            quote(r.response),
            quote(r.feature.map(Feature::name)),
        );
    }
    out.push_str("] as const satisfies readonly ApiRoute[];\n\n");
    out.push_str(
        "export type RouteId = (typeof ROUTES)[number]['id'];\n\n\
         const BY_ID = new Map(ROUTES.map((r) => [r.id, r]));\n\n\
         /** The route with this id. Throws on an unknown id: the table is the contract. */\n\
         export function route(id: RouteId): ApiRoute {\n\
         \tconst r = BY_ID.get(id);\n\
         \tif (!r) throw new Error(`unknown route id: ${id}`);\n\
         \treturn r;\n\
         }\n\n\
         /** Route path with `{param}` placeholders substituted, WITHOUT the api prefix. */\n\
         export function path(id: RouteId, params: Record<string, string | number> = {}): string {\n\
         \treturn route(id).path.replace(/\\{(\\w+)\\}/g, (whole, name: string) =>\n\
         \t\tname in params ? encodeURIComponent(String(params[name])) : whole,\n\
         \t);\n\
         }\n\n\
         /** `path()` under the api prefix: an absolute URL path. */\n\
         export function url(id: RouteId, params: Record<string, string | number> = {}): string {\n\
         \treturn `${API_PREFIX}${path(id, params)}`;\n\
         }\n",
    );
    out
}

#[cfg(test)]
mod ts_export {
    /// Named to match the `export_bindings` filter `webui/scripts/gen-bindings.sh`
    /// runs, so the table lands beside the ts-rs output.
    #[test]
    fn export_bindings_routes() {
        let dir = std::env::var("TS_RS_EXPORT_DIR").unwrap_or_else(|_| "./bindings".to_owned());
        std::fs::create_dir_all(&dir).expect("bindings dir");
        std::fs::write(format!("{dir}/routes.ts"), super::typescript()).expect("write routes.ts");
    }
}
