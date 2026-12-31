//! Daemon ↔ server adapter wire types. The async `Adapter` trait lives in
//! `cctui-daemon` so this crate stays free of tokio.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

/// Adapter implementation id, e.g. `claude-code`, `codex`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(transparent)]
pub struct AdapterId(pub String);

/// What a harness can do, as the clients gate their controls on it.
// Public wire shape mirrored to TS bindings; the bools are independent gates
// the clients read by name, so an enum set would churn the API for nothing.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct HarnessCapabilities {
    pub fork: bool,
    pub rename: bool,
    pub resume: bool,
    pub set_model: bool,
    pub live_view: bool,
    pub attach: bool,
    pub mid_chat_files: bool,
    pub child_spawn: bool,
}

/// One answer an agent offers on a permission prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct PermissionChoice {
    pub option_id: String,
    pub name: String,
    /// `allow_once` / `allow_always` / `reject_once` / `reject_always`.
    pub kind: String,
}

/// Where a harness's model picker gets its entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ModelsSource {
    /// A fixed list shipped with the clients.
    Static,
    /// A live catalog the daemon reports.
    Catalog,
    /// Only the harness default.
    None,
}

/// One harness as served by `GET /api/v1/harnesses`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct HarnessDescriptor {
    pub id: String,
    pub label: String,
    pub family: crate::provider::ProviderFamily,
    pub capabilities: HarnessCapabilities,
    /// Runs on every machine without an `adapters_enabled` row.
    pub default_enabled: bool,
    pub models_source: ModelsSource,
    /// The postures the harness can express, in picker order.
    pub permission_modes: Vec<PermissionMode>,
}

#[allow(clippy::struct_excessive_bools)]
struct HarnessRow {
    id: &'static str,
    label: &'static str,
    family: crate::provider::ProviderFamily,
    capabilities: HarnessCapabilities,
    default_enabled: bool,
    models_source: ModelsSource,
    permission_modes: &'static [PermissionMode],
    /// A launch needs a resolved model: the harness has no default of its own
    /// for the provider it is bound to.
    needs_model: bool,
    /// The gateway meters the harness's usage from the responses it proxies,
    /// so what the agent reports itself would double count.
    gateway_metered: bool,
    /// The binary's name, as a shell would start it.
    program: &'static str,
    /// Its npm package.
    package: Option<&'static str>,
    /// The daemon's adapter converts a hook policy into native hooks.
    takes_hooks: bool,
}

impl HarnessRow {
    fn descriptor(&self) -> HarnessDescriptor {
        HarnessDescriptor {
            id: self.id.to_owned(),
            label: self.label.to_owned(),
            family: self.family,
            capabilities: self.capabilities,
            default_enabled: self.default_enabled,
            models_source: self.models_source,
            permission_modes: self.permission_modes.to_vec(),
        }
    }
}

/// The harness table every hand-written adapter list derives from.
const HARNESS_ROWS: &[HarnessRow] = &[
    HarnessRow {
        id: "claude-code",
        label: "Claude Code",
        family: crate::provider::ProviderFamily::Anthropic,
        capabilities: HarnessCapabilities {
            fork: true,
            rename: true,
            resume: true,
            set_model: false,
            live_view: true,
            attach: true,
            mid_chat_files: true,
            child_spawn: true,
        },
        default_enabled: true,
        models_source: ModelsSource::Static,
        permission_modes: &PermissionMode::ALL,
        needs_model: false,
        gateway_metered: false,
        program: "claude",
        package: Some("@anthropic-ai/claude-code"),
        takes_hooks: true,
    },
    HarnessRow {
        id: "codex",
        label: "Codex",
        family: crate::provider::ProviderFamily::Openai,
        capabilities: HarnessCapabilities {
            fork: true,
            rename: true,
            resume: true,
            set_model: true,
            live_view: true,
            attach: false,
            mid_chat_files: true,
            child_spawn: true,
        },
        default_enabled: true,
        models_source: ModelsSource::Catalog,
        permission_modes: &PermissionMode::ALL,
        needs_model: false,
        gateway_metered: false,
        program: "codex",
        package: Some("@openai/codex"),
        takes_hooks: true,
    },
    HarnessRow {
        id: "opencode",
        label: "OpenCode",
        family: crate::provider::ProviderFamily::Fireworks,
        capabilities: HarnessCapabilities {
            fork: true,
            rename: true,
            resume: false,
            set_model: false,
            live_view: true,
            attach: false,
            mid_chat_files: true,
            child_spawn: false,
        },
        default_enabled: true,
        models_source: ModelsSource::None,
        permission_modes: &PermissionMode::ALL,
        needs_model: true,
        gateway_metered: true,
        program: "opencode",
        package: Some("opencode-ai"),
        takes_hooks: false,
    },
    HarnessRow {
        id: "gemini",
        label: "Gemini CLI",
        family: crate::provider::ProviderFamily::Google,
        capabilities: ACP_CAPABILITIES,
        default_enabled: false,
        models_source: ModelsSource::Catalog,
        permission_modes: ACP_PERMISSION_MODES,
        needs_model: false,
        gateway_metered: true,
        program: "gemini",
        package: Some("@google/gemini-cli"),
        takes_hooks: false,
    },
    HarnessRow {
        id: "qwen",
        label: "Qwen Code",
        family: crate::provider::ProviderFamily::Openai,
        capabilities: ACP_CAPABILITIES,
        default_enabled: false,
        models_source: ModelsSource::Catalog,
        permission_modes: ACP_PERMISSION_MODES,
        needs_model: true,
        gateway_metered: false,
        program: "qwen",
        package: Some("@qwen-code/qwen-code"),
        takes_hooks: false,
    },
    HarnessRow {
        id: "goose",
        label: "Goose",
        family: crate::provider::ProviderFamily::Openai,
        capabilities: ACP_CAPABILITIES,
        default_enabled: false,
        models_source: ModelsSource::Catalog,
        permission_modes: ACP_PERMISSION_MODES,
        needs_model: true,
        gateway_metered: false,
        program: "goose",
        package: None,
        takes_hooks: false,
    },
    HarnessRow {
        id: "antigravity",
        label: "Antigravity",
        family: crate::provider::ProviderFamily::Google,
        capabilities: ACP_CAPABILITIES,
        default_enabled: false,
        models_source: ModelsSource::Catalog,
        permission_modes: ACP_PERMISSION_MODES,
        needs_model: false,
        gateway_metered: true,
        program: "agy",
        package: None,
        takes_hooks: false,
    },
];

/// What every agent behind the ACP adapter can do: the adapter re-attaches
/// through `session/resume` or `session/load`, switches models through
/// config options, serves the traffic rings as its live view and relays
/// `CctuiAgent`. Fork waits on the spec, and ACP has no attach channel.
const ACP_CAPABILITIES: HarnessCapabilities = HarnessCapabilities {
    fork: false,
    rename: false,
    resume: true,
    set_model: true,
    live_view: true,
    attach: false,
    mid_chat_files: true,
    child_spawn: true,
};

/// Whip is yolo plus hooks an ACP agent cannot run.
const ACP_PERMISSION_MODES: &[PermissionMode] =
    &[PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Yolo];

const fn known_adapter_ids() -> [&'static str; HARNESS_ROWS.len()] {
    let mut out = [""; HARNESS_ROWS.len()];
    let mut i = 0;
    while i < HARNESS_ROWS.len() {
        out[i] = HARNESS_ROWS[i].id;
        i += 1;
    }
    out
}

/// Every adapter compiled into the daemon, in table order.
pub const KNOWN_ADAPTERS: [&str; HARNESS_ROWS.len()] = known_adapter_ids();

/// The whole table, in picker order.
#[must_use]
pub fn harnesses() -> Vec<HarnessDescriptor> {
    HARNESS_ROWS.iter().map(HarnessRow::descriptor).collect()
}

/// The adapters that run on a machine with no `adapters_enabled` row.
#[must_use]
pub fn default_enabled_adapters() -> Vec<&'static str> {
    HARNESS_ROWS.iter().filter(|r| r.default_enabled).map(|r| r.id).collect()
}

/// Whether `id` runs by default on a machine without an `adapters_enabled` row.
/// An unknown id never does.
#[must_use]
pub fn is_default_enabled(id: &str) -> bool {
    HARNESS_ROWS.iter().any(|r| r.id == id && r.default_enabled)
}

/// The descriptor whose id is exactly `id`.
#[must_use]
pub fn harness(id: &str) -> Option<HarnessDescriptor> {
    HARNESS_ROWS.iter().find(|r| r.id == id).map(HarnessRow::descriptor)
}

/// The descriptor an adapter id resolves to: the id itself, or a variant of it
/// (`codex-app-server`, `opencode-cli`). Fail-closed: anything else is `None`.
#[must_use]
pub fn harness_for_adapter(adapter_id: &str) -> Option<HarnessDescriptor> {
    row_for_adapter(adapter_id).map(HarnessRow::descriptor)
}

fn row_for_adapter(adapter_id: &str) -> Option<&'static HarnessRow> {
    let id = adapter_id.trim();
    HARNESS_ROWS
        .iter()
        .find(|r| id == r.id || id.strip_prefix(r.id).is_some_and(|rest| rest.starts_with('-')))
}

/// Whether a spawn on `adapter_id` must carry a resolved model: the harness
/// has no default for the provider it is bound to. An unknown id never does.
#[must_use]
pub fn needs_model(adapter_id: &str) -> bool {
    row_for_adapter(adapter_id).is_some_and(|r| r.needs_model)
}

/// The harness ids whose usage the gateway meters itself, in table order.
#[must_use]
pub fn gateway_metered_harness_ids() -> Vec<&'static str> {
    HARNESS_ROWS.iter().filter(|r| r.gateway_metered).map(|r| r.id).collect()
}

/// Whether `name` is the binary of a harness.
#[must_use]
pub fn is_harness_program(name: &str) -> bool {
    HARNESS_ROWS.iter().any(|r| r.program == name)
}

/// The harness binaries, in table order.
#[must_use]
pub fn harness_programs() -> Vec<&'static str> {
    HARNESS_ROWS.iter().map(|r| r.program).collect()
}

/// Whether `name` is the npm package of a harness.
#[must_use]
pub fn is_harness_package(name: &str) -> bool {
    HARNESS_ROWS.iter().any(|r| r.package == Some(name))
}

/// Whether the harness with exactly this id runs hook rules.
#[must_use]
pub fn takes_hooks(id: &str) -> bool {
    HARNESS_ROWS.iter().any(|r| r.id == id && r.takes_hooks)
}

/// The harness ids whose family is `family`, in table order.
#[must_use]
pub fn harness_ids_in_family(family: crate::provider::ProviderFamily) -> Vec<&'static str> {
    HARNESS_ROWS.iter().filter(|r| r.family == family).map(|r| r.id).collect()
}

/// The harness a provider credential runs: the first table row of the
/// provider's family.
#[must_use]
pub fn harness_for_provider(provider: &str) -> Option<&'static str> {
    let family = crate::provider::provider_family(provider);
    HARNESS_ROWS.iter().find(|r| r.family == family).map(|r| r.id)
}

/// The model id to record for a `SessionModel` observation, if `raw` is one.
///
/// Claude Code writes its own local assistant
/// messages (API errors such as "API Error: 502 ...") with the placeholder
/// model `<synthetic>`; persisting that would make a later `--model
/// <synthetic>` resume fail. Empty values and any `<...>` placeholder are
/// rejected; the rest is returned trimmed.
#[must_use]
pub fn observed_model_id(raw: &str) -> Option<&str> {
    let model = raw.trim();
    let placeholder = model.starts_with('<') && model.ends_with('>');
    (!model.is_empty() && !placeholder).then_some(model)
}

impl AdapterId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for AdapterId {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for AdapterId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

impl std::fmt::Display for AdapterId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Adapter-specific session metadata, stored as JSONB.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMeta {
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_local_id: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub extra: serde_json::Value,
}

impl Default for SessionMeta {
    fn default() -> Self {
        Self { working_dir: None, parent_local_id: None, extra: serde_json::Value::Null }
    }
}

/// 8-hex `claude daemon` worker shortcode, `^[0-9a-f]{8}$`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobShort(String);

impl JobShort {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        if s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            Some(Self(s.to_string()))
        } else {
            None
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for JobShort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EndReason {
    Completed,
    Killed,
    Crashed {
        detail: String,
    },
    /// The adapter could not revive an existing session (`thread/resume`).
    ResumeFailed {
        detail: String,
    },
    /// A fresh spawn never reached a running session.
    SpawnFailed {
        detail: String,
    },
    Other {
        detail: String,
    },
}

impl EndReason {
    #[must_use]
    pub const fn kind(&self) -> crate::models::SessionEndReason {
        match self {
            Self::Completed => crate::models::SessionEndReason::Completed,
            Self::Killed => crate::models::SessionEndReason::Killed,
            Self::Crashed { .. } => crate::models::SessionEndReason::Crashed,
            Self::ResumeFailed { .. } => crate::models::SessionEndReason::ResumeFailed,
            Self::SpawnFailed { .. } => crate::models::SessionEndReason::SpawnFailed,
            Self::Other { .. } => crate::models::SessionEndReason::Other,
        }
    }

    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Completed | Self::Killed => None,
            Self::Crashed { detail }
            | Self::ResumeFailed { detail }
            | Self::SpawnFailed { detail }
            | Self::Other { detail } => Some(detail),
        }
    }
}

/// Who chose a [`AdapterEvent::Title`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    /// Set at spawn or renamed by the user (`/rename`, the webui).
    User,
    /// Generated by the agent.
    Agent,
}

/// Adapter → server events. `local_id` is the adapter's own session id, resolved
/// server-side via `(machine_id, adapter_id, local_id)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AdapterEvent {
    SessionStarted {
        local_id: String,
        meta: SessionMeta,
    },
    Message {
        local_id: String,
        payload: serde_json::Value,
        /// Client-minted turn id. `None` for turns cctui did not originate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<Uuid>,
    },
    ToolUse {
        local_id: String,
        payload: serde_json::Value,
    },
    SessionEnded {
        local_id: String,
        reason: EndReason,
    },
    /// Runtime status snapshot; every field but `local_id` is optional.
    Status {
        local_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tempo: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Posture observed in the transcript.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<PermissionMode>,
        /// The mode the person chose on a card of cctui since the launch, never one the agent
        /// set itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chosen_mode: Option<PermissionMode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<SessionChild>,
    },
    /// A session title and who chose it: a user title pins the session name,
    /// an agent title only names a session the user has not named.
    Title {
        local_id: String,
        title: String,
        source: TitleSource,
    },
    /// Fallback PR children; applied only when the session has none.
    PrLink {
        local_id: String,
        children: Vec<SessionChild>,
    },
    /// Per-assistant-message usage, idempotent on `(session_id, message_id)`.
    /// Cache fields are `0` when unreported.
    TokenUsage {
        local_id: String,
        message_id: String,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cache_read_tokens: u64,
        #[serde(default)]
        cache_creation_tokens: u64,
    },
    /// Model observed on an assistant message. Emitters and the server only
    /// keep values that pass [`observed_model_id`].
    SessionModel {
        local_id: String,
        model: String,
    },
    /// Blocked on a tool-permission decision; answer with
    /// [`AdapterCommand::PermissionResponse`] echoing `request_id`.
    PermissionRequest {
        local_id: String,
        request_id: String,
        tool: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        input: serde_json::Value,
        /// The agent's own answers; empty for a plain allow/deny prompt.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<PermissionChoice>,
    },
    /// The permission prompt was answered or dismissed elsewhere.
    PermissionResolved {
        local_id: String,
        request_id: String,
    },
    /// The addressed request was already gone when the decision reached the daemon.
    PermissionNotPending {
        local_id: String,
        request_id: String,
    },
    /// The permission requests of this machine that hooks still wait on, said once after a connect
    /// and after the start of a session. A hook's card of the session that is not among them has
    /// nobody left to answer.
    HookAsks {
        local_id: String,
        request_ids: Vec<String>,
    },
    /// Pending `AskUserQuestion`, delivered by the `PreToolUse` hook because the
    /// transcript only shows it after the answer. Answer with [`AdapterCommand::Reply`].
    AskQuestion {
        local_id: String,
        question: String,
        /// Raw `tool_input.questions`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        questions: Option<serde_json::Value>,
        /// Assistant text preceding the tool call in the same turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preamble: Option<String>,
        /// Names this one question: an answer that picks an option carries it back.
        /// Given by the daemon, see [`AdapterCommand::Reply`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    AskResolved {
        local_id: String,
    },
    /// Pending `ExitPlanMode` approval, delivered by the `PreToolUse` hook.
    /// Answer with [`AdapterCommand::Reply`]: a digit 1–3 or free text.
    PlanRequest {
        local_id: String,
        plan: String,
        /// Assistant prose preceding the `ExitPlanMode` call in the same turn,
        /// read from the transcript by the `ask-hook` subcommand. `None` when
        /// the model called the tool with no preceding text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preamble: Option<String>,
        /// As that of a question.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    PlanResolved {
        local_id: String,
    },
    /// Outcome of a server-initiated command, correlated by `command_id`.
    CommandResult {
        command_id: Uuid,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Reply to [`AdapterCommand::Diagnose`], correlated by `request_id`.
    Diagnose {
        local_id: String,
        request_id: Uuid,
        report: Box<crate::diagnose::SessionDiagnose>,
    },
    /// Machine-scoped model catalog of one harness (codex `model/list`, an
    /// ACP agent's config options or legacy `models`). `codex_models` is the
    /// wire name a daemon from before the generalisation sends; it decodes as
    /// codex's catalog.
    #[serde(alias = "codex_models")]
    HarnessModels {
        #[serde(default = "codex_adapter_id")]
        adapter_id: String,
        catalog: crate::codex_catalog::CodexModelCatalog,
    },
    /// Base64 PTY bytes, sent only while [`AdapterCommand::WatchPty`] is on.
    /// Never persisted.
    PtyChunk {
        local_id: String,
        data: String,
    },
    /// An allow-listed sign-in URL printed in a watched terminal. Never
    /// persisted. Send only to a server that advertises
    /// [`crate::capability::SIGN_IN_LINKS`].
    SignInLink {
        local_id: String,
        url: String,
    },
    /// A slice of assistant text as the harness streams it, sent only while
    /// [`AdapterCommand::WatchText`] is on. The final `Message` stays the
    /// source of truth. Never persisted.
    TextDelta {
        local_id: String,
        item_id: String,
        delta: String,
    },
    /// The pod's workflow-guard step, relayed on registration and on every
    /// change. The guard in the pod stays authoritative; this is a mirror.
    GuardStepState {
        local_id: String,
        state: crate::guard_step::GuardStepState,
    },
    /// Transcript byte-offset high-water mark, returned as a resume mark on reconnect.
    TranscriptMark {
        local_id: String,
        offset: u64,
    },
    /// The harness itself reporting a turn over, ahead of any poll. Harness-
    /// neutral: claude-code sources it from the `Stop` hook, and any adapter
    /// that knows when a turn ends may send it. Send only to a server that
    /// advertises [`crate::capability::TURN_END`].
    TurnEnd {
        local_id: String,
        /// Unix seconds. `None` = now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<i64>,
    },
    /// The reply `command_id` is with the daemon and waits for its worker to take it, for as long
    /// as that needs; its [`Self::CommandResult`] follows. Send only to a server that advertises
    /// [`crate::capability::REPLY_HELD`].
    ReplyHeld {
        local_id: String,
        command_id: Uuid,
    },
    /// Rate-limit windows the agent reported for its bound credential.
    RateLimits {
        local_id: String,
        windows: Vec<RateLimitWindow>,
        /// Unix seconds. `None` = now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed_at: Option<i64>,
    },
    /// The session's whole task list, replacing the stored one.
    ///
    /// Send only to a server that advertises [`crate::capability::TODOS`].
    Todos {
        local_id: String,
        todos: Vec<crate::api::TodoEntry>,
    },
    /// What came of [`AdapterCommand::Purge`]. Sent only in answer to it.
    Purged {
        local_id: String,
        command_id: Uuid,
        outcome: PurgeOutcome,
    },
}

fn codex_adapter_id() -> String {
    "codex".to_owned()
}

/// [`AdapterEvent::PermissionRequest`] `tool` for a harness parked on its
/// folder-trust dialog, with `input` `{"cwd": …}`. Allowing accepts the
/// dialog; denying stops the session.
pub const WORKSPACE_TRUST_TOOL: &str = "WorkspaceTrust";

/// A permission card whose dialog can only be answered in the harness.
pub const TERMINAL_PERMISSION_TOOL: &str = "Answer in the terminal";

/// Why a daemon refuses the picks of a prompt that is no longer open. The webui compares
/// this text: `ANSWERED_ALREADY` in `webui/src/lib/ws/delivery.ts`.
pub const ANSWERED_ALREADY: &str = "this question was answered already";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RateLimitWindow {
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<i64>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// `primary` or `secondary`.
    pub slot: String,
}

/// Child reference, typically a linked PR.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionChild {
    pub id: String,
    pub href: String,
    pub kind: String,
}

/// Daemon → adapter commands.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdapterCommand {
    /// `local_id` → stored transcript byte offset; tail cursors clamp forward.
    ResumeMarks { marks: Vec<(String, u64)> },
    /// `local_id` → offset the server has durably stored; nothing behind it is
    /// ever re-sent again.
    AckMarks { marks: Vec<(String, u64)> },
    SendMessage {
        local_id: String,
        text: String,
        /// The daemon drops a repeat of a message it already took.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<Uuid>,
    },
    Kill {
        local_id: String,
        /// `None` = SIGTERM.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<i32>,
    },
    Spawn {
        spec: SessionSpec,
        /// Echoed in [`AdapterEvent::CommandResult`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
        /// Pre-minted id the gateway token is bound to. Adapters that mint their
        /// own session id launch under it and echo it as `spawn_key` on
        /// `SessionStarted`, so the server re-keys the token onto the real id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<Uuid>,
    },
    /// Fork into a new session; the parent is left intact and linked via
    /// [`SessionMeta::parent_local_id`].
    Fork {
        parent_local_id: String,
        spec: SessionSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
        /// Pre-minted child id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// `None` = full history. Claude only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extract: Option<ForkExtract>,
    },
    /// Inject `text` into the worker as a user turn.
    Reply {
        local_id: String,
        /// Repair gateway routing in a fresh worker before delivering this reply.
        /// Only sent to daemons supporting auth recovery; never a blind 401 retry.
        #[serde(default)]
        recover_auth: bool,
        text: String,
        /// 0-based option picks per question for a pending `AskUserQuestion`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask_picks: Option<Vec<Vec<usize>>>,
        /// The prompt `ask_picks` are for. The daemon refuses them with
        /// [`ANSWERED_ALREADY`] when another one is open by now, or none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
        /// Fresh gateway env, used only if the reply cold-resumes the worker.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        env: std::collections::BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
        /// Stamped onto every resulting [`AdapterEvent::Message`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<Uuid>,
    },
    /// Stop the in-flight turn; the session stays live.
    Interrupt {
        local_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
    },
    /// Revive an exited conversation without replying. `working_dir` covers a
    /// removed job `state.json`.
    Resume {
        local_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_dir: Option<String>,
        /// Fresh gateway env for the revived worker.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        env: std::collections::BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
    },
    PermissionResponse {
        local_id: String,
        request_id: String,
        allow: bool,
        /// A [`PermissionChoice::option_id`]; overrides `allow` when the
        /// adapter knows it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        option_id: Option<String>,
    },
    /// Persist the name to the adapter's own source of truth.
    Rename { local_id: String, name: String },
    /// Stop the worker and delete its job metadata (`claude rm`); the transcript
    /// stays resumable. Adapters without one treat it as a kill.
    Remove {
        local_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
        /// A claude job cctui did not start is removed only on [`RemoveInitiator::User`].
        #[serde(default)]
        initiator: RemoveInitiator,
    },
    /// Change model and/or effort in place. Claude rejects it; fork instead.
    SetModel {
        local_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
    },
    /// Read-only snapshot, answered by [`AdapterEvent::Diagnose`].
    Diagnose { local_id: String, request_id: Uuid },
    /// Start or stop relaying [`AdapterEvent::PtyChunk`]. Never injects input;
    /// ignored by adapters without a PTY.
    WatchPty { local_id: String, watch: bool },
    /// Start or stop relaying [`AdapterEvent::TextDelta`]. Adapters without
    /// partial text (claude `bg`) stay silent and the final blocks carry it.
    WatchText { local_id: String, watch: bool },
    /// Ask the pod's workflow guard to move to `step` (a number or `exit`).
    /// The guard decides; the outcome comes back as [`AdapterEvent::CommandResult`]
    /// and the new state as [`AdapterEvent::GuardStepState`].
    GuardTransition {
        local_id: String,
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<Uuid>,
    },
    /// Delete everything `local_id` left on the machine, for good: its worker,
    /// its job, its transcript, those of its subagents and its uploads.
    ///
    /// Answered by [`AdapterEvent::Purged`], never by a `CommandResult`, and a
    /// repeat gets the same answer. Send only to a daemon that reports
    /// `session_purge`.
    Purge {
        local_id: String,
        command_id: Uuid,
        /// Where the session was started; names the folder of its transcript.
        working_dir: String,
        /// Its files must have been left alone for this long.
        quiet_secs: u64,
        /// How much of its transcript the server has. More of a conversation
        /// than that and the session is kept.
        seen_bytes: u64,
        /// Not to be begun later: the session may have gone on.
        expires_at: chrono::DateTime<chrono::Utc>,
    },
}

/// The answer to [`AdapterCommand::Purge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PurgeOutcome {
    /// Nothing of the session is left on the machine.
    Done { files: u64, bytes: u64 },
    /// Nothing was deleted, or not everything: the server keeps the session.
    Kept { why: PurgeKept },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurgeKept {
    /// The harness has no such deletion.
    NotSupported,
    /// The command came too late to be begun.
    Late,
    /// The id or the folder is none that a path may be built from.
    BadId,
    /// No transcript where the session was started.
    NotFound,
    /// The harness goes on with the conversation under another id.
    OtherId,
    /// Its files were touched too recently.
    Busy,
    /// The transcript holds more than the server has.
    Unread,
    /// One of its paths is a link.
    Link,
    /// The job belongs to somebody else.
    ForeignJob,
    /// Its worker, its job or a file could not be removed.
    Failed,
    #[serde(other)]
    Unknown,
}

impl PurgeKept {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotSupported => "not_supported",
            Self::Late => "late",
            Self::BadId => "bad_id",
            Self::NotFound => "not_found",
            Self::OtherId => "other_id",
            Self::Busy => "busy",
            Self::Unread => "unread",
            Self::Link => "link",
            Self::ForeignJob => "foreign_job",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

impl AdapterCommand {
    /// `None` for adapter-wide commands.
    #[must_use]
    pub fn local_id(&self) -> Option<&str> {
        match self {
            Self::SendMessage { local_id, .. }
            | Self::Kill { local_id, .. }
            | Self::Reply { local_id, .. }
            | Self::Interrupt { local_id, .. }
            | Self::Resume { local_id, .. }
            | Self::PermissionResponse { local_id, .. }
            | Self::Rename { local_id, .. }
            | Self::Remove { local_id, .. }
            | Self::SetModel { local_id, .. }
            | Self::Diagnose { local_id, .. }
            | Self::WatchPty { local_id, .. }
            | Self::WatchText { local_id, .. }
            | Self::GuardTransition { local_id, .. }
            | Self::Purge { local_id, .. } => Some(local_id),
            Self::Fork { parent_local_id, .. } => Some(parent_local_id),
            Self::Spawn { spec, .. } => spec.parent_local_id.as_deref(),
            Self::ResumeMarks { .. } | Self::AckMarks { .. } => None,
        }
    }

    #[must_use]
    pub const fn command_id(&self) -> Option<Uuid> {
        match self {
            Self::Spawn { command_id, .. }
            | Self::Fork { command_id, .. }
            | Self::Reply { command_id, .. }
            | Self::Interrupt { command_id, .. }
            | Self::Resume { command_id, .. }
            | Self::Remove { command_id, .. }
            | Self::SetModel { command_id, .. }
            | Self::GuardTransition { command_id, .. } => *command_id,
            _ => None,
        }
    }

    /// The wire `kind` tag.
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::ResumeMarks { .. } => "resume_marks",
            Self::AckMarks { .. } => "ack_marks",
            Self::SendMessage { .. } => "send_message",
            Self::Kill { .. } => "kill",
            Self::Spawn { .. } => "spawn",
            Self::Fork { .. } => "fork",
            Self::Reply { .. } => "reply",
            Self::Interrupt { .. } => "interrupt",
            Self::Resume { .. } => "resume",
            Self::PermissionResponse { .. } => "permission_response",
            Self::Rename { .. } => "rename",
            Self::Remove { .. } => "remove",
            Self::SetModel { .. } => "set_model",
            Self::Diagnose { .. } => "diagnose",
            Self::WatchPty { .. } => "watch_pty",
            Self::WatchText { .. } => "watch_text",
            Self::GuardTransition { .. } => "guard_transition",
            Self::Purge { .. } => "purge",
        }
    }
}

/// Defaults to [`Self::Automatic`], the conservative reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoveInitiator {
    User,
    /// TTL sweep, spawn-intent auto-archive or reconcile purge.
    #[default]
    Automatic,
}

impl RemoveInitiator {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Automatic => "automatic",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "user" => Some(Self::User),
            "automatic" => Some(Self::Automatic),
            _ => None,
        }
    }
}

/// Subset-fork slice, anchored on assistant `message_id`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ForkMode {
    /// Up to and including the anchor.
    UpTo,
    /// Strictly after the anchor.
    After,
    /// Only turns containing the selected messages.
    Selected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ForkExtract {
    pub mode: ForkMode,
    /// For `up_to` / `after`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_message_id: Option<String>,
    /// For `selected`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected_message_ids: Vec<String>,
}

/// Per-spawn permission posture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "lowercase")]
pub enum PermissionMode {
    /// No prompts, no sandbox.
    Yolo,
    /// No prompts, sandboxed.
    Auto,
    /// Prompt on every action.
    Ask,
    /// Yolo, plus `AskUserQuestion` denied and a `Stop` hook against stalling.
    /// Codex treats it as yolo.
    Whip,
}

impl PermissionMode {
    /// Every mode, in the order the pickers list them (least permissive first).
    pub const ALL: [Self; 4] = [Self::Ask, Self::Auto, Self::Yolo, Self::Whip];

    /// ask < auto < yolo = whip.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Ask => 0,
            Self::Auto => 1,
            Self::Yolo | Self::Whip => 2,
        }
    }

    #[must_use]
    pub const fn within(self, ceiling: Self) -> bool {
        self.rank() <= ceiling.rank()
    }

    /// The less permissive of `a` and `b`, `a` on a tie.
    #[must_use]
    pub const fn stricter(a: Self, b: Self) -> Self {
        if b.rank() < a.rank() { b } else { a }
    }

    /// The mode a session gives on: the stricter of the one `chosen` for it and the one it
    /// `reported` last, the chosen name on a tie. An agent can change only the reported one.
    #[must_use]
    pub fn to_give(chosen: Option<&str>, reported: Option<&str>) -> Option<Self> {
        let of = |label: Option<&str>| label.and_then(Self::from_session_label);
        match (of(chosen), of(reported)) {
            (Some(chosen), Some(reported)) => Some(Self::stricter(chosen, reported)),
            (chosen, reported) => chosen.or(reported),
        }
    }

    /// Accepts serde names and claude `--permission-mode` values; `plan` is `ask`.
    #[must_use]
    pub fn from_session_label(s: &str) -> Option<Self> {
        match s.trim() {
            "ask" | "default" | "plan" => Some(Self::Ask),
            "auto" | "acceptEdits" => Some(Self::Auto),
            "yolo" | "bypassPermissions" => Some(Self::Yolo),
            "whip" => Some(Self::Whip),
            _ => None,
        }
    }

    /// Claude Code's `--permission-mode` value; `auto` is its classifier mode.
    ///
    /// `acceptEdits` stays an accepted alias of [`Self::Auto`] on the way in
    /// (see [`Self::from_session_label`]) but is never launched.
    #[must_use]
    pub const fn claude_flag(self) -> &'static str {
        match self {
            Self::Yolo | Self::Whip => "bypassPermissions",
            Self::Auto => "auto",
            Self::Ask => "default",
        }
    }

    /// `(sandbox_mode, approval_policy, workspace network access)`.
    ///
    /// `untrusted` is accepted ONLY as the native `approvalPolicy` param on
    /// `thread/{start,resume,fork}`; as a config value codex 0.158 rejects it
    /// (`approval_policy = "untrusted" is no longer supported`) and aborts the
    /// app-server. Both values therefore ride the native thread params.
    #[must_use]
    pub const fn codex_sandbox_approval(self) -> (&'static str, &'static str, bool) {
        match self {
            Self::Yolo | Self::Whip => ("danger-full-access", "never", true),
            Self::Auto => ("workspace-write", "on-request", false),
            Self::Ask => ("workspace-write", "untrusted", true),
        }
    }

    /// The mode a codex thread with this sandbox and approval policy runs in, if
    /// it is one of ours; whip runs as yolo there.
    #[must_use]
    pub fn from_codex(sandbox: &str, approval: &str) -> Option<Self> {
        [Self::Ask, Self::Auto, Self::Yolo].into_iter().find(|mode| {
            let (own_sandbox, own_approval, _) = mode.codex_sandbox_approval();
            own_sandbox == sandbox && own_approval == approval
        })
    }

    #[must_use]
    pub const fn is_whip(self) -> bool {
        matches!(self, Self::Whip)
    }

    /// `default` / `auto` / `yolo`, as shown in `<cctui-session-context>`.
    #[must_use]
    pub const fn normalized_label(self) -> &'static str {
        match self {
            Self::Ask => "default",
            Self::Auto => "auto",
            Self::Yolo | Self::Whip => "yolo",
        }
    }
}

/// Spawn parameters. `Debug` redacts `env` and `bootstrap`.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionSpec {
    pub adapter_id: AdapterId,
    pub working_dir: Option<String>,
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `None` = the daemon's per-host default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    /// `None` = adapter default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `None` = adapter default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Codex only, always concrete: `default` or `fast`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Never persisted or logged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
    /// [`BootstrapUploads`] JSON when present.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub bootstrap: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_local_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_policy: Option<crate::hook_policy::HookPolicy>,
}

impl std::fmt::Debug for SessionSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSpec")
            .field("adapter_id", &self.adapter_id)
            .field("working_dir", &self.working_dir)
            .field("prompt", &self.prompt)
            .field("name", &self.name)
            .field("permission_mode", &self.permission_mode)
            .field("effort", &self.effort)
            .field("model", &self.model)
            .field("service_tier", &self.service_tier)
            .field("env", &format_args!("<{} secret(s) redacted>", self.env.len()))
            .field("bootstrap", &format_args!("<redacted>"))
            .field("parent_local_id", &self.parent_local_id)
            .field("hook_policy", &self.hook_policy)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapUploads {
    pub uploads: Vec<BootstrapFile>,
}

/// `name` is a bare filename; `content_b64` is standard base64.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct BootstrapFile {
    pub name: String,
    #[serde(default)]
    pub content_b64: String,
    /// Where to fetch the content instead. Only for a daemon that reports
    /// `blob_fetch`: an older one would write an empty file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
}

/// A stored file the daemon fetches with its machine key from
/// `/api/v1/daemon/sessions/{session}/blobs/{hash}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// The session the file is stored under, which a launch may not know yet
    /// as its own.
    pub session: String,
    pub hash: String,
    pub size: u64,
}

impl std::fmt::Debug for BootstrapFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BootstrapFile")
            .field("name", &self.name)
            .field("content_b64", &format_args!("<{} b64 bytes>", self.content_b64.len()))
            .field("blob", &self.blob)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_model_id_rejects_placeholders() {
        assert_eq!(observed_model_id("claude-opus-4-8"), Some("claude-opus-4-8"));
        assert_eq!(observed_model_id("  deepseek-v4-flash \n"), Some("deepseek-v4-flash"));
        assert_eq!(observed_model_id("claude-opus-4-8[1m]"), Some("claude-opus-4-8[1m]"));
        for bad in ["", "   ", "<synthetic>", " <synthetic> ", "<none>", "<>"] {
            assert_eq!(observed_model_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn known_adapters_are_the_table_ids_in_order() {
        assert_eq!(
            KNOWN_ADAPTERS,
            ["claude-code", "codex", "opencode", "gemini", "qwen", "goose", "antigravity"]
        );
        let ids: Vec<String> = harnesses().into_iter().map(|h| h.id).collect();
        assert_eq!(ids, KNOWN_ADAPTERS);
    }

    #[test]
    fn harness_lookup_is_exact_and_variants_resolve_by_dash_prefix() {
        assert_eq!(harness("codex").map(|h| h.label), Some("Codex".to_owned()));
        assert_eq!(harness("codex-app-server"), None);
        assert_eq!(harness_for_adapter("codex-app-server").map(|h| h.id), Some("codex".to_owned()));
        assert_eq!(
            harness_for_adapter(" opencode-cli ").map(|h| h.id),
            Some("opencode".to_owned())
        );
        assert_eq!(harness_for_adapter("gemini-acp").map(|h| h.id), Some("gemini".to_owned()));
        for unknown in ["", "kilo", "codexx", "claude", "anthropic", "google"] {
            assert_eq!(harness_for_adapter(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn provider_to_harness_follows_the_family() {
        assert_eq!(harness_for_provider("anthropic"), Some("claude-code"));
        assert_eq!(harness_for_provider("anthropic-compatible"), Some("claude-code"));
        assert_eq!(harness_for_provider("openai-compatible"), Some("codex"));
        assert_eq!(harness_for_provider("fireworks"), Some("opencode"));
        assert_eq!(harness_for_provider("google"), Some("gemini"));
        assert_eq!(harness_ids_in_family(crate::provider::ProviderFamily::Fireworks), ["opencode"]);
        assert_eq!(
            harness_ids_in_family(crate::provider::ProviderFamily::Google),
            ["gemini", "antigravity"]
        );
        assert_eq!(
            harness_ids_in_family(crate::provider::ProviderFamily::Openai),
            ["codex", "qwen", "goose"]
        );
    }

    #[test]
    fn native_rows_are_enabled_by_default_and_acp_rows_are_opt_in() {
        assert_eq!(default_enabled_adapters(), ["claude-code", "codex", "opencode"]);
        assert!(is_default_enabled("opencode"));
        for (acp, family) in [
            ("gemini", crate::provider::ProviderFamily::Google),
            ("qwen", crate::provider::ProviderFamily::Openai),
            ("goose", crate::provider::ProviderFamily::Openai),
        ] {
            assert!(!is_default_enabled(acp), "{acp}");
            let row = harness(acp).expect(acp);
            assert_eq!(row.family, family, "{acp}");
            assert_eq!(row.models_source, ModelsSource::Catalog);
            assert_eq!(
                row.permission_modes,
                [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Yolo]
            );
            assert!(row.capabilities.resume && row.capabilities.set_model, "{acp}");
            assert!(!row.capabilities.fork && !row.capabilities.attach, "{acp}");
        }
        assert_eq!(harness("gemini").map(|h| h.label), Some("Gemini CLI".to_owned()));
    }

    #[test]
    fn antigravity_is_an_opt_in_google_row_with_acp_modes() {
        assert!(!is_default_enabled("antigravity"));
        let row = harness("antigravity").expect("listed");
        assert_eq!(row.label, "Antigravity");
        assert_eq!(row.family, crate::provider::ProviderFamily::Google);
        assert_eq!(row.permission_modes, ACP_PERMISSION_MODES);
        assert_eq!(row.capabilities, ACP_CAPABILITIES);
        assert!(!needs_model("antigravity"));
        assert_eq!(harness_for_provider("google"), Some("gemini"));
    }

    /// The agents with no default model for the bound provider get one
    /// resolved for them; the harnesses on a pay-per-token family (Fireworks,
    /// Google) are metered by the gateway.
    #[test]
    fn model_forcing_and_gateway_metering_are_row_flags() {
        for forced in ["opencode", "opencode-cli", "qwen", "goose", "goose-acp"] {
            assert!(needs_model(forced), "{forced}");
        }
        for own_default in ["claude-code", "codex", "codex-app-server", "gemini", "kilo", ""] {
            assert!(!needs_model(own_default), "{own_default:?}");
        }
        assert_eq!(gateway_metered_harness_ids(), ["opencode", "gemini", "antigravity"]);
    }

    #[test]
    fn every_permission_mode_maps_to_an_approval_policy_codex_accepts() {
        for mode in
            [PermissionMode::Yolo, PermissionMode::Whip, PermissionMode::Auto, PermissionMode::Ask]
        {
            let (sandbox, approval, _) = mode.codex_sandbox_approval();
            assert!(
                matches!(approval, "untrusted" | "on-request" | "never"),
                "{mode:?} → {approval}"
            );
            assert!(
                matches!(sandbox, "read-only" | "workspace-write" | "danger-full-access"),
                "{mode:?} → {sandbox}"
            );
        }
    }

    #[test]
    fn claude_flag_launches_auto_as_the_classifier_mode() {
        assert_eq!(PermissionMode::Auto.claude_flag(), "auto");
        assert_eq!(PermissionMode::Ask.claude_flag(), "default");
        for mode in [PermissionMode::Yolo, PermissionMode::Whip] {
            assert_eq!(mode.claude_flag(), "bypassPermissions");
        }
        for mode in PermissionMode::ALL {
            let back = PermissionMode::from_session_label(mode.claude_flag()).unwrap();
            assert_eq!(back.rank(), mode.rank(), "{mode:?}");
        }
        assert_eq!(PermissionMode::from_session_label("acceptEdits"), Some(PermissionMode::Auto));
    }

    #[test]
    fn a_codex_posture_reads_back_as_its_mode() {
        for mode in PermissionMode::ALL {
            let (sandbox, approval, _) = mode.codex_sandbox_approval();
            let back = PermissionMode::from_codex(sandbox, approval).unwrap();
            assert_eq!(back.rank(), mode.rank(), "{mode:?}");
        }
        assert_eq!(PermissionMode::from_codex("danger-full-access", "on-request"), None);
        assert_eq!(PermissionMode::from_codex("read-only", "never"), None);
    }

    #[test]
    fn codex_permission_modes_map_to_the_intended_posture() {
        assert_eq!(
            PermissionMode::Ask.codex_sandbox_approval(),
            ("workspace-write", "untrusted", true)
        );
        assert_eq!(
            PermissionMode::Auto.codex_sandbox_approval(),
            ("workspace-write", "on-request", false)
        );
        for mode in [PermissionMode::Yolo, PermissionMode::Whip] {
            assert_eq!(mode.codex_sandbox_approval(), ("danger-full-access", "never", true));
        }
    }

    #[test]
    fn network_access_is_only_claimed_for_a_sandbox_that_has_it() {
        for mode in
            [PermissionMode::Yolo, PermissionMode::Whip, PermissionMode::Auto, PermissionMode::Ask]
        {
            let (sandbox, _, net) = mode.codex_sandbox_approval();
            assert!(!net || sandbox != "read-only", "{mode:?}");
        }
    }

    #[test]
    fn remove_carries_its_correlation_id() {
        let id = Uuid::new_v4();
        let cmd = AdapterCommand::Remove {
            local_id: "sess-1".into(),
            command_id: Some(id),
            initiator: RemoveInitiator::User,
        };
        assert_eq!(cmd.command_id(), Some(id));
        assert_eq!(cmd.local_id(), Some("sess-1"));
        let back: AdapterCommand =
            serde_json::from_str(&serde_json::to_string(&cmd).unwrap()).unwrap();
        assert_eq!(back.command_id(), Some(id));
        assert!(matches!(back, AdapterCommand::Remove { initiator: RemoveInitiator::User, .. }));
    }

    #[test]
    fn remove_without_an_initiator_deserializes_as_automatic() {
        let cmd: AdapterCommand =
            serde_json::from_str(r#"{"kind":"remove","local_id":"sess-1"}"#).unwrap();
        assert!(matches!(
            cmd,
            AdapterCommand::Remove { initiator: RemoveInitiator::Automatic, .. }
        ));
    }

    fn spec(parent: Option<&str>) -> SessionSpec {
        SessionSpec {
            adapter_id: AdapterId::new("codex"),
            working_dir: Some("/workspace".into()),
            prompt: Some("review".into()),
            name: None,
            permission_mode: None,
            effort: None,
            model: None,
            service_tier: None,
            env: std::collections::BTreeMap::new(),
            bootstrap: serde_json::Value::Null,
            parent_local_id: parent.map(str::to_owned),
            hook_policy: None,
        }
    }

    #[test]
    fn a_spawn_without_hook_policy_omits_it_and_old_frames_still_parse() {
        let cmd = AdapterCommand::Spawn { spec: spec(None), command_id: None, session_id: None };
        let json = serde_json::to_value(&cmd).unwrap();
        assert!(json["spec"].get("hook_policy").is_none());
        let back: AdapterCommand = serde_json::from_value(json).unwrap();
        let AdapterCommand::Spawn { spec, .. } = back else { panic!("not a spawn") };
        assert_eq!(spec.hook_policy, None);
    }

    #[test]
    fn a_spawn_hook_policy_round_trips() {
        use crate::hook_policy::{HookEvent, HookPolicy, HookRule, ToolClass};
        let policy = HookPolicy {
            rules: vec![HookRule {
                event: HookEvent::PreToolUse,
                tool: ToolClass::Shell,
                command: "deny-rm".into(),
                timeout_secs: Some(5),
            }],
        };
        let cmd = AdapterCommand::Spawn {
            spec: SessionSpec { hook_policy: Some(policy.clone()), ..spec(None) },
            command_id: None,
            session_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        let AdapterCommand::Spawn { spec, .. } = back else { panic!("not a spawn") };
        assert_eq!(spec.hook_policy, Some(policy));
    }

    #[test]
    fn a_child_spawn_belongs_to_its_parent_session() {
        let cmd = AdapterCommand::Spawn {
            spec: spec(Some("parent-1")),
            command_id: None,
            session_id: Some(Uuid::new_v4()),
        };
        assert_eq!(cmd.local_id(), Some("parent-1"));
    }

    #[test]
    fn a_top_level_spawn_has_no_session() {
        let cmd = AdapterCommand::Spawn { spec: spec(None), command_id: None, session_id: None };
        assert_eq!(cmd.local_id(), None);
    }

    #[test]
    fn remove_from_older_peer_has_no_correlation_id() {
        let json = r#"{"kind":"remove","local_id":"sess-1"}"#;
        let cmd: AdapterCommand = serde_json::from_str(json).unwrap();
        assert_eq!(cmd.command_id(), None);
    }

    #[test]
    fn adapter_id_roundtrips() {
        let id = AdapterId::new("claude-code");
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, r#""claude-code""#);
        let back: AdapterId = serde_json::from_str(&json).unwrap();
        assert_eq!(back.as_str(), "claude-code");
    }

    fn sol_catalog() -> crate::codex_catalog::CodexModelCatalog {
        crate::codex_catalog::CodexModelCatalog {
            models: vec![crate::codex_catalog::CodexModel {
                id: "gpt-5.6-sol".into(),
                model: "gpt-5.6-sol".into(),
                display_name: "GPT-5.6 Sol".into(),
                description: String::new(),
                hidden: false,
                is_default: true,
                supported_efforts: vec!["low".into(), "high".into()],
                default_effort: "medium".into(),
                input_modalities: vec!["text".into()],
                upgrade: None,
                minimal_client_version: None,
            }],
            client_version: None,
        }
    }

    #[test]
    fn adapter_event_harness_models_roundtrips_with_its_adapter_id() {
        let evt =
            AdapterEvent::HarnessModels { adapter_id: "gemini".into(), catalog: sol_catalog() };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"harness_models""#), "{json}");
        assert!(json.contains(r#""adapter_id":"gemini""#), "{json}");
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        let AdapterEvent::HarnessModels { adapter_id, catalog } = back else {
            panic!("wrong variant")
        };
        assert_eq!(adapter_id, "gemini");
        assert_eq!(catalog.models[0].id, "gpt-5.6-sol");
    }

    /// A daemon from before the generalisation still sends `codex_models`
    /// with no adapter id; it is codex's catalog.
    #[test]
    fn legacy_codex_models_event_decodes_as_the_codex_catalog() {
        let legacy = serde_json::json!({
            "kind": "codex_models",
            "catalog": serde_json::to_value(sol_catalog()).unwrap(),
        });
        let back: AdapterEvent = serde_json::from_value(legacy).unwrap();
        let AdapterEvent::HarnessModels { adapter_id, catalog } = back else {
            panic!("wrong variant")
        };
        assert_eq!(adapter_id, "codex");
        assert_eq!(catalog.models[0].supported_efforts, ["low", "high"]);
    }

    #[test]
    fn adapter_event_codex_models_roundtrips() {
        let evt = AdapterEvent::HarnessModels {
            adapter_id: "codex".into(),
            catalog: crate::codex_catalog::CodexModelCatalog {
                models: vec![crate::codex_catalog::CodexModel {
                    id: "gpt-5.6-sol".into(),
                    model: "gpt-5.6-sol".into(),
                    display_name: "GPT-5.6 Sol".into(),
                    description: String::new(),
                    hidden: false,
                    is_default: true,
                    supported_efforts: vec!["low".into(), "high".into()],
                    default_effort: "medium".into(),
                    input_modalities: vec!["text".into()],
                    upgrade: None,
                    minimal_client_version: None,
                }],
                client_version: None,
            },
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"harness_models""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        let AdapterEvent::HarnessModels { adapter_id, catalog } = back else {
            panic!("wrong variant")
        };
        assert_eq!(adapter_id, "codex");
        assert_eq!(catalog.models[0].id, "gpt-5.6-sol");
        assert_eq!(catalog.models[0].supported_efforts, ["low", "high"]);
    }

    #[test]
    fn adapter_event_session_started_roundtrips() {
        let evt = AdapterEvent::SessionStarted {
            local_id: "abc".into(),
            meta: SessionMeta { working_dir: Some("/tmp".into()), ..SessionMeta::default() },
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"session_started""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterEvent::SessionStarted { .. }));
    }

    #[test]
    fn adapter_event_all_variants_roundtrip() {
        let cases = vec![
            AdapterEvent::SessionStarted { local_id: "s1".into(), meta: SessionMeta::default() },
            AdapterEvent::Message {
                local_id: "s1".into(),
                payload: serde_json::json!({"role": "assistant", "text": "hi"}),
                turn_id: None,
            },
            AdapterEvent::ToolUse {
                local_id: "s1".into(),
                payload: serde_json::json!({"tool": "Bash", "input": {}}),
            },
            AdapterEvent::SessionEnded { local_id: "s1".into(), reason: EndReason::Completed },
        ];
        for evt in cases {
            let json = serde_json::to_string(&evt).unwrap();
            let _back: AdapterEvent = serde_json::from_str(&json).expect(&json);
        }
    }

    #[test]
    fn message_turn_id_roundtrips_and_is_omitted_when_absent() {
        let bare = AdapterEvent::Message {
            local_id: "s1".into(),
            payload: serde_json::json!({"role": "user", "text": "hi"}),
            turn_id: None,
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert!(!json.contains("turn_id"), "{json}");
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterEvent::Message { turn_id: None, .. }));

        let id = Uuid::new_v4();
        let stamped = AdapterEvent::Message {
            local_id: "s1".into(),
            payload: serde_json::json!({"role": "user", "text": "hi"}),
            turn_id: Some(id),
        };
        let json = serde_json::to_string(&stamped).unwrap();
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        let AdapterEvent::Message { turn_id, .. } = back else { panic!("wrong variant") };
        assert_eq!(turn_id, Some(id));
    }

    #[test]
    fn message_from_daemon_predating_the_field_decodes() {
        let legacy = r#"{"kind":"message","local_id":"s1","payload":{"role":"user"}}"#;
        let back: AdapterEvent = serde_json::from_str(legacy).unwrap();
        assert!(matches!(back, AdapterEvent::Message { turn_id: None, .. }));
    }

    #[test]
    fn reply_command_carries_turn_id() {
        let id = Uuid::new_v4();
        let cmd = AdapterCommand::Reply {
            local_id: "s1".into(),
            recover_auth: false,
            text: "go on".into(),
            ask_picks: None,
            env: std::collections::BTreeMap::default(),
            command_id: None,
            turn_id: Some(id),
            prompt_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        let AdapterCommand::Reply { turn_id, .. } = back else { panic!("wrong variant") };
        assert_eq!(turn_id, Some(id));

        let legacy = r#"{"kind":"reply","local_id":"s1","text":"go on"}"#;
        let back: AdapterCommand = serde_json::from_str(legacy).unwrap();
        assert!(matches!(back, AdapterCommand::Reply { turn_id: None, .. }));
    }

    #[test]
    fn adapter_command_roundtrips() {
        let cmd = AdapterCommand::SendMessage {
            local_id: "s1".into(),
            text: "hello".into(),
            message_id: None,
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""kind":"send_message""#));
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterCommand::SendMessage { .. }));
    }

    #[test]
    fn end_reason_crashed_roundtrips() {
        let r = EndReason::Crashed { detail: "oom".into() };
        let json = serde_json::to_string(&r).unwrap();
        let back: EndReason = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn job_short_parses_and_rejects() {
        assert!(JobShort::parse("6e189420").is_some());
        assert!(JobShort::parse("6E189420").is_none(), "must be lowercase");
        assert!(JobShort::parse("6e18942").is_none(), "must be 8 chars");
        assert!(JobShort::parse("6e189420x").is_none(), "non-hex rejected");
        let s = JobShort::parse("6e189420").unwrap();
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#""6e189420""#);
        let back: JobShort = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn adapter_event_status_roundtrips() {
        let evt = AdapterEvent::Status {
            local_id: "s1".into(),
            tempo: Some("active".into()),
            state: Some("working".into()),
            detail: Some("running tests".into()),
            activity: None,
            name: Some("DEFI-1317".into()),
            intent: None,
            model: Some("opus[1m]".into()),
            effort: Some("low".into()),
            permission_mode: None,
            chosen_mode: None,
            children: vec![SessionChild {
                id: "1972".into(),
                href: "https://github.com/o/r/pull/1972".into(),
                kind: "pr".into(),
            }],
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"status""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterEvent::Status { .. }));
    }

    #[test]
    fn adapter_event_status_minimal_roundtrips() {
        let evt = AdapterEvent::Status {
            local_id: "s1".into(),
            tempo: None,
            state: None,
            detail: None,
            activity: None,
            name: None,
            intent: None,
            model: None,
            effort: None,
            permission_mode: None,
            chosen_mode: None,
            children: vec![],
        };
        let json = serde_json::to_string(&evt).unwrap();
        // Optional fields with `skip_serializing_if` drop out cleanly.
        assert!(!json.contains("tempo"));
        assert!(!json.contains("children"));
        let _back: AdapterEvent = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn adapter_event_title_roundtrips() {
        let evt = AdapterEvent::Title {
            local_id: "s1".into(),
            title: "SUPER ORCHESTRATOR".into(),
            source: TitleSource::User,
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"title""#));
        assert!(json.contains(r#""source":"user""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterEvent::Title { source: TitleSource::User, .. }));
    }

    #[test]
    fn adapter_event_permission_request_roundtrips() {
        let evt = AdapterEvent::PermissionRequest {
            local_id: "s1".into(),
            request_id: "req-123".into(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            options: Vec::new(),
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"permission_request""#));
        let _back: AdapterEvent = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn adapter_command_reply_kill_perm_roundtrip() {
        let cases = vec![
            AdapterCommand::Reply {
                local_id: "s1".into(),
                recover_auth: false,
                text: "go on".into(),
                ask_picks: None,
                env: std::collections::BTreeMap::default(),
                command_id: None,
                turn_id: None,
                prompt_id: None,
            },
            AdapterCommand::Kill { local_id: "s1".into(), signal: Some(15) },
            AdapterCommand::Kill { local_id: "s1".into(), signal: None },
            AdapterCommand::PermissionResponse {
                local_id: "s1".into(),
                request_id: "req-123".into(),
                allow: true,
                option_id: None,
            },
        ];
        for cmd in cases {
            let json = serde_json::to_string(&cmd).unwrap();
            assert!(json.contains(&format!(r#""kind":"{}""#, cmd.kind_name())), "{json}");
            let _back: AdapterCommand = serde_json::from_str(&json).expect(&json);
        }
    }

    #[test]
    fn permission_options_and_picks_are_optional_on_the_wire() {
        let old_cmd: AdapterCommand = serde_json::from_str(
            r#"{"kind":"permission_response","local_id":"s1","request_id":"r","allow":true}"#,
        )
        .unwrap();
        assert!(matches!(old_cmd, AdapterCommand::PermissionResponse { option_id: None, .. }));
        let old_evt: AdapterEvent = serde_json::from_str(
            r#"{"kind":"permission_request","local_id":"s1","request_id":"r","tool":"Bash"}"#,
        )
        .unwrap();
        assert!(
            matches!(old_evt, AdapterEvent::PermissionRequest { ref options, .. } if options.is_empty())
        );
        let evt = AdapterEvent::PermissionRequest {
            local_id: "s1".into(),
            request_id: "r".into(),
            tool: "read".into(),
            input: serde_json::Value::Null,
            options: vec![PermissionChoice {
                option_id: "always".into(),
                name: "Always".into(),
                kind: "allow_always".into(),
            }],
        };
        let back: AdapterEvent =
            serde_json::from_str(&serde_json::to_string(&evt).unwrap()).unwrap();
        assert!(
            matches!(back, AdapterEvent::PermissionRequest { options, .. } if options[0].option_id == "always")
        );
    }

    #[test]
    fn adapter_command_kill_signal_omitted_by_default() {
        let cmd = AdapterCommand::Kill { local_id: "s1".into(), signal: None };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(!json.contains("signal"), "signal:None must not serialize");
        let back: AdapterCommand =
            serde_json::from_str(r#"{"kind":"kill","local_id":"s1"}"#).unwrap();
        assert!(matches!(back, AdapterCommand::Kill { signal: None, .. }));
    }

    #[test]
    fn adapter_diagnose_command_and_event_roundtrip() {
        // the diagnose round-trip rides the generic Command/Event
        // path, so its serde shape must stay wire-stable.
        let req_id = Uuid::new_v4();
        let cmd = AdapterCommand::Diagnose { local_id: "s1".into(), request_id: req_id };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""kind":"diagnose""#));
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        assert!(
            matches!(back, AdapterCommand::Diagnose { request_id, .. } if request_id == req_id)
        );

        let report = crate::diagnose::SessionDiagnose {
            local_id: "s1".into(),
            short: None,
            generated_at_ms: 42,
            adapter: "claude-code".into(),
            effective_state: crate::diagnose::DiagnoseFact::missing("activity", "no status"),
            last_hook_event: crate::diagnose::DiagnoseFact::missing("hook", "none"),
            attach: crate::diagnose::DiagnoseFact::missing("attach", "none"),
            pty_output: crate::diagnose::DiagnoseFact::missing(
                "pty",
                "PTY capture not implemented",
            ),
            claude_socket: crate::diagnose::DiagnoseFact::missing("discovery", "none"),
            transcript: crate::diagnose::DiagnoseFact::missing("filesystem", "none"),
            prompts: crate::diagnose::DiagnoseFact::missing("hook", "none"),
            permission_mode: crate::diagnose::DiagnoseFact::missing("spawn", "none"),
            dispatch: crate::diagnose::DiagnoseFact::missing("dispatch", "none"),
            gateway: crate::diagnose::DiagnoseFact::missing("daemon-config", "none"),
            codex: None,
            opencode: None,
            acp: None,
        };
        let evt = AdapterEvent::Diagnose {
            local_id: "s1".into(),
            request_id: req_id,
            report: Box::new(report.clone()),
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"diagnose""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        match back {
            AdapterEvent::Diagnose { request_id, report: r, .. } => {
                assert_eq!(request_id, req_id);
                assert_eq!(*r, report);
            }
            other => panic!("expected Diagnose, got {other:?}"),
        }
    }

    #[test]
    fn remove_initiator_persists_as_its_wire_name() {
        for i in [RemoveInitiator::User, RemoveInitiator::Automatic] {
            assert_eq!(serde_json::to_value(i).unwrap(), serde_json::json!(i.as_str()));
            assert_eq!(RemoveInitiator::parse(i.as_str()), Some(i));
        }
        assert_eq!(RemoveInitiator::parse("reaper"), None);
    }

    #[test]
    fn watch_pty_command_and_pty_chunk_event_roundtrip() {
        let cmd = AdapterCommand::WatchPty { local_id: "s1".into(), watch: true };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""kind":"watch_pty""#));
        assert!(json.contains(r#""watch":true"#));
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterCommand::WatchPty { watch: true, .. }));

        let evt = AdapterEvent::PtyChunk { local_id: "s1".into(), data: "aGk=".into() };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"pty_chunk""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        match back {
            AdapterEvent::PtyChunk { local_id, data } => {
                assert_eq!(local_id, "s1");
                assert_eq!(data, "aGk=");
            }
            other => panic!("expected PtyChunk, got {other:?}"),
        }
    }

    #[test]
    fn watch_text_command_and_text_delta_event_roundtrip() {
        let cmd = AdapterCommand::WatchText { local_id: "s1".into(), watch: true };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains(r#""kind":"watch_text""#));
        assert_eq!(cmd.local_id(), Some("s1"));
        let back: AdapterCommand = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, AdapterCommand::WatchText { watch: true, .. }));

        let evt = AdapterEvent::TextDelta {
            local_id: "s1".into(),
            item_id: "m:0".into(),
            delta: "Hel".into(),
        };
        let json = serde_json::to_string(&evt).unwrap();
        assert!(json.contains(r#""kind":"text_delta""#));
        let back: AdapterEvent = serde_json::from_str(&json).unwrap();
        match back {
            AdapterEvent::TextDelta { local_id, item_id, delta } => {
                assert_eq!(local_id, "s1");
                assert_eq!(item_id, "m:0");
                assert_eq!(delta, "Hel");
            }
            other => panic!("expected TextDelta, got {other:?}"),
        }
    }

    #[test]
    fn session_spec_minimal_roundtrips() {
        let spec = SessionSpec {
            adapter_id: AdapterId::new("claude-code"),
            working_dir: None,
            prompt: None,
            name: None,
            permission_mode: None,
            effort: None,
            model: None,
            service_tier: None,
            env: std::collections::BTreeMap::new(),
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: None,
        };
        let json = serde_json::to_string(&spec).unwrap();
        let _back: SessionSpec = serde_json::from_str(&json).unwrap();
    }
}

/// Authentication failures that replacing a gateway-bound worker can repair.
///
/// Provider OAuth rejection is deliberately excluded: it needs account recovery,
/// not a replay of the same request with the same upstream credential.
#[must_use]
pub fn is_gateway_auth_error(text: &str) -> bool {
    let text = text.trim();
    let text = text.strip_prefix("Please run /login · ").unwrap_or(text);
    let Some(error) = text.strip_prefix("API Error:") else { return false };
    let error = error.trim_start();
    error.starts_with("401 ")
        && (error.contains("Invalid bearer token")
            || error.contains("cctui gateway rejected the session token"))
}

#[cfg(test)]
mod gateway_auth_tests {
    use super::is_gateway_auth_error;

    #[test]
    fn only_gateway_repairable_auth_errors_match() {
        assert!(is_gateway_auth_error("Please run /login · API Error: 401 Invalid bearer token"));
        assert!(is_gateway_auth_error(
            "API Error: 401 cctui gateway rejected the session token: unknown"
        ));
        for text in [
            "API Error: 401 cctui accepted the session token, but the upstream LLM provider returned 401 for the bound account's OAuth credentials",
            "API Error: 400 Invalid bearer token",
            "API Error: 401 authentication_error",
            "Documentation: API Error: 401 Invalid bearer token",
        ] {
            assert!(!is_gateway_auth_error(text), "{text}");
        }
    }
}
