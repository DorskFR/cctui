pub mod account_pools;
pub mod account_redirects;
pub mod accounts;
pub mod activity;
pub mod admin;
pub mod attachments;
pub mod auto_followup;
pub mod bookmarks;
pub mod cache_loss;
pub mod capabilities;
pub mod cctuiverse;
pub mod context;
pub mod device_auth;
pub mod dispatchers;
pub mod enroll;
pub mod events;
pub mod followup;
pub mod gateway;
pub mod guard_step;
pub mod harness_update;
pub mod hidden_owners;
pub mod instance;
pub mod langfuse;
pub mod limit_reset;
pub mod machine_adapters;
pub mod machine_resources;
pub mod me;
pub mod notifications;
pub mod outcome;
pub mod pace;
pub mod passkeys;
pub mod plugins;
pub mod pool_usage;
pub mod presets;
pub mod previews;
pub mod privacy_scan;
pub mod profiles;
pub mod prompts;
pub mod provider_status;
pub mod routes;
pub mod self_update;
pub mod service_tokens;
pub mod session_bindings;
pub mod session_settings;
pub mod settings;
pub mod settings_catalog;
pub mod shares;
pub mod soft_limit;
pub mod tool_guard;
pub mod tool_policy;
pub mod update_hook;
pub mod uploads;
pub mod usage_history;
pub mod version;
pub mod waiting;
pub mod webhooks;
pub mod worker_jobs;

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

use crate::adapter::{AdapterId, RemoveInitiator};
use crate::classifier::Bucket;
use crate::models::{Attention, Liveness, SessionEndReason, SessionStatus, TokenUsage};

// --- Daemon ↔ Server ---

/// Body for `POST /api/v1/daemon/auth`: machine key in, short-lived WS session token out.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAuthRequest {
    pub machine_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAuthResponse {
    pub session_token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub machine_id: Uuid,
    pub user_id: Uuid,
    /// Optional event kinds this server understands, from
    /// [`crate::capability`]. A server too old to answer omits the field, and
    /// the daemon must then not send those kinds: an unknown `kind` fails the
    /// whole `DaemonFrameUp` deserialization, taking any batched sibling events
    /// down with it.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// What a session may spawn through `CctuiAgent`. Set only by the launcher;
/// absent = spawning denied.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpawnCapability {
    /// Empty = deny all.
    #[serde(default)]
    pub adapters: Vec<String>,
    /// Per-child `budget_usd` ceiling and default. `None` = unlimited: a child
    /// runs uncapped unless the call names its own budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Lifetime child count. `None` = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_children: Option<u32>,
    /// Most permissive child posture. `None` = capped only by the parent's mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_permission_mode: Option<crate::adapter::PermissionMode>,
    /// Further generations allowed. `0` = none, `None` = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    /// Aggregate budget across all descendants of `tree_root`. `None` = unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tree_budget_usd: Option<f64>,
    /// `None` = this session is the root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_root: Option<String>,
    /// What this session itself may spend, set when it was spawned as a child.
    /// The gateway holds it to this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// Another session wrote this one's prompt, though it is no child of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_agent: bool,
}

impl SpawnCapability {
    #[must_use]
    pub fn allows_adapter(&self, adapter: &str) -> bool {
        self.adapters.iter().any(|a| a == adapter)
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.adapters.is_empty()
    }

    /// No children at all, as a decision: unlike an empty capability it is never
    /// replaced by the default.
    #[must_use]
    pub fn none() -> Self {
        Self { max_children: Some(0), max_depth: Some(0), ..Self::default() }
    }

    /// Whether this is [`Self::none`], whatever else was filled in since.
    #[must_use]
    pub const fn is_none(&self) -> bool {
        self.is_empty() && matches!(self.max_children, Some(0))
    }

    /// Default for an interactive machine spawn that names no capability: no
    /// dollar ceiling and no child-count cap, only the depth limit. A ceiling
    /// exists only when an admin setting or the launcher sets one explicitly.
    ///
    /// Grants every harness that runs by default;
    /// [`with_adapters`](Self::with_adapters) narrows it to what one machine
    /// actually runs.
    #[must_use]
    pub fn machine_default() -> Self {
        Self {
            adapters: crate::adapter::default_enabled_adapters()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            max_budget_usd: None,
            max_children: None,
            max_permission_mode: None,
            max_depth: Some(DEFAULT_MAX_DEPTH),
            max_tree_budget_usd: None,
            tree_root: None,
            budget_usd: None,
            by_agent: false,
        }
    }

    /// The same capability granting exactly `adapters`.
    #[must_use]
    pub fn with_adapters(mut self, adapters: Vec<String>) -> Self {
        self.adapters = adapters;
        self
    }

    /// Capability handed to a child: per-child ceiling, posture and depth only
    /// shrink; tree budget and root carry over; its own budget is the one granted.
    #[must_use]
    pub fn inherited(
        &self,
        self_id: &str,
        child_budget: Option<f64>,
        child_mode: Option<crate::adapter::PermissionMode>,
    ) -> Self {
        let max_budget_usd = match (self.max_budget_usd, child_budget) {
            (Some(mine), Some(granted)) => Some(mine.min(granted)),
            (Some(mine), None) => Some(mine),
            (None, granted) => granted,
        };
        let max_permission_mode = match (self.max_permission_mode, child_mode) {
            (Some(mine), Some(child)) => {
                Some(crate::adapter::PermissionMode::stricter(mine, child))
            }
            (mine, child) => mine.or(child),
        };
        Self {
            adapters: self.adapters.clone(),
            max_budget_usd,
            max_children: self.max_children,
            max_permission_mode,
            max_depth: self.max_depth.map(|d| d.saturating_sub(1)),
            max_tree_budget_usd: self.max_tree_budget_usd,
            tree_root: Some(self.tree_root.clone().unwrap_or_else(|| self_id.to_owned())),
            budget_usd: child_budget,
            by_agent: self.by_agent,
        }
    }
}

/// Generations below the root.
pub const DEFAULT_MAX_DEPTH: u32 = 3;

/// Body for `POST /api/v1/daemon/sessions/{id}/spawn-child`; `{id}` is the parent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpawnChildRequest {
    pub adapter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Never more permissive than the parent's. `None` = the parent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::adapter::PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Added to the parent's rules, never instead of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hook_rules: Vec<crate::hook_policy::HookRule>,
    /// A room of the calling session, by id or name, the child joins as it starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// The user's own session: not nested, not followed, its answer not delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
    /// One per tool call: a repeat with the same id is answered with the child
    /// the first one started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<uuid::Uuid>,
}

impl SpawnChildRequest {
    /// The child `call` starts for `parent`, the same for every repeat of the
    /// call. The parent is part of it, so a call can never name another session.
    #[must_use]
    pub fn child_of(parent: &str, call: uuid::Uuid) -> uuid::Uuid {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(format!("cctui child call\n{parent}\n{call}"));
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        uuid::Builder::from_random_bytes(bytes).into_uuid()
    }

    /// Effort levels `adapter` accepts; `None` when its own catalog decides.
    #[must_use]
    pub fn effort_levels(adapter: &str) -> Option<Vec<String>> {
        let levels = match adapter {
            "claude-code" => crate::harness_models::claude_efforts(),
            "codex" => crate::harness_models::codex_efforts(),
            "opencode" => Vec::new(),
            _ => return None,
        };
        Some(levels.into_iter().filter(|l| !l.is_empty()).collect())
    }

    /// `effort` normalized, or an error naming the levels `adapter` accepts.
    ///
    /// # Errors
    /// The adapter takes no effort, or `effort` is not one of its levels.
    pub fn checked_effort(adapter: &str, effort: &str) -> Result<String, String> {
        let effort = effort.trim().to_ascii_lowercase();
        match Self::effort_levels(adapter) {
            None => Ok(effort),
            Some(levels) if levels.is_empty() => {
                Err(format!("adapter {adapter} takes no effort level; omit effort"))
            }
            Some(levels) if levels.contains(&effort) => Ok(effort),
            Some(levels) => Err(format!(
                "effort {effort:?} is not a level adapter {adapter} accepts; use one of: {}",
                levels.join(", ")
            )),
        }
    }

    /// Rejects a `model` ending in `:<effort>`: the harness takes the suffix as
    /// part of the model id and the child dies on its first turn.
    ///
    /// # Errors
    /// The suffix after the last `:` is a known effort level.
    pub fn check_model_suffix(model: &str) -> Result<(), String> {
        let Some((base, suffix)) = model.rsplit_once(':') else { return Ok(()) };
        let suffix = suffix.trim().to_ascii_lowercase();
        if crate::harness_models::codex_efforts().iter().any(|l| !l.is_empty() && *l == suffix) {
            return Err(format!(
                "model {model:?} carries an effort suffix; pass model {base:?} and effort \
                 {suffix:?} as separate arguments"
            ));
        }
        Ok(())
    }
}

/// Body for `POST /api/v1/daemon/sessions/{id}/message-peer`: `session_id` is
/// the TARGET, the caller being the path segment.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PeerMessageRequest {
    pub session_id: String,
    pub message: String,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/room`: the `CctuiRoom` call.
/// `room_id` absent means "my only room"; `message` is required only for `post`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoomToolRequest {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/message-child`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageChildRequest {
    pub session_id: String,
    pub prompt: String,
    /// One per tool call: a repeat with the same id reaches the child once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<uuid::Uuid>,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/archive-child`: `session_id` is a
/// descendant of the caller in its spawn tree.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchiveChildRequest {
    pub session_id: String,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/answer-child`: the caller answers
/// an open permission prompt of its direct child `session_id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnswerChildRequest {
    pub session_id: String,
    pub request_id: String,
    pub allow: bool,
}

/// Body for `PUT /sessions/{id}/agent-answers`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AgentAnswersRequest {
    /// The session may answer its children's permission prompts, within the
    /// kinds the user's settings allow.
    pub enabled: bool,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/detach-child`: `session_id` is a
/// direct child of the caller.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DetachChildRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchiveChildResponse {
    pub archived: Vec<String>,
    pub children_used: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_children: Option<u32>,
}

/// `session_id` is pre-minted and is the `local_id` the daemon waits on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnChildResponse {
    pub session_id: String,
    /// Budget applied after clamping to the capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// `detached` was honoured. A server that does not know it leaves this out,
    /// and the session is an ordinary child.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
}

/// Response for `GET /api/v1/daemon/sessions/{id}/gateway-env`, pulled at every
/// worker launch. `account_bound` with empty `env` means the daemon must refuse
/// the launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GatewayEnvResponse {
    pub account_bound: bool,
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// Per-account `settings_json`, merged under the daemon's managed hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
    /// `{ mode, phrases, guidance? }`. `None` = hook defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whip_phrases: Option<serde_json::Value>,
    /// `None` = no `CctuiAgent` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_capability: Option<SpawnCapability>,
    /// Runtime plugins the session owner enabled that ship skills. The daemon
    /// mirrors each one under its cache and hands it to the agent through
    /// whatever channel that harness has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<SessionPlugin>,
    /// Rules, memory notes and the prompt template this launch carries,
    /// already resolved by the server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<SessionContextItem>,
    /// The policy the session's newest launch recorded, empty when none did.
    /// `None` from a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_policy: Option<crate::hook_policy::SessionHookPolicy>,
    /// The mode the session last reported to run in; `None` when it never did,
    /// or from a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::adapter::PermissionMode>,
    /// The mode chosen for the session in cctui; `None` when nobody recorded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_mode: Option<crate::adapter::PermissionMode>,
    /// The model the session last reported, as its agent names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The machine user's own deny rules, which `settings` holds too: the daemon
    /// keeps them for a launch while the server is away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_rules: Option<Vec<String>>,
}

/// One resolved context item as the daemon needs it: enough to stage the body
/// and name it to the agent. Server-side scoping is already applied.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionContextItem {
    /// `rule`, `memory` or `prompt`. A daemon that predates rules stages only
    /// memories, so a rule degrades to absent rather than misdelivered.
    pub kind: String,
    pub name: String,
    pub title: String,
    pub body: String,
    pub version: i32,
}

/// `GET /daemon/sessions/{id}/context`: the context of
/// [`GatewayEnvResponse`] alone, with no credential minted.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchContextResponse {
    #[serde(default)]
    pub context: Vec<SessionContextItem>,
}

/// What a spawn asks for by way of reusable context.
///
/// `auto` adds every filter-matching memory on top of the explicit picks; an
/// omitted `auto` is off. Matching rules attach whatever it says.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpawnContext {
    /// Item names, any kind.
    #[serde(default)]
    pub items: Vec<String>,
    #[serde(default)]
    pub auto: bool,
}

/// One enabled plugin's skill bundle, as served under
/// `/plugins/{id}/skills/{file}` for every entry of `files`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionPlugin {
    pub id: String,
    pub version: String,
    /// Content hash of the skill files; the daemon's cache key.
    pub skills_hash: String,
    /// Paths relative to the plugin's `skills/` folder.
    pub files: Vec<String>,
    /// The owner's plugin settings as `env name -> value`, exported into the
    /// agent's environment. Names are validated on both ends.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
    /// The tool of an app that can be lent to the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<SessionTool>,
}

/// A tool server the machine starts for a session. The program is the one of the plugin's own
/// app: it is looked for only in the app's folders, never by a path from here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTool {
    /// The app's name, which its folder has.
    pub name: String,
    pub args: Vec<String>,
}

/// Response for `GET /api/v1/daemon/sessions/{id}/token-valid?hash=<sha256hex>`.
/// `false` means the worker's gateway token is revoked or unbound.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TokenValidResponse {
    pub valid: bool,
}

/// Adapter configuration row sent in the initial `Reconcile` frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonAdapterConfig {
    pub adapter_id: AdapterId,
    #[serde(default)]
    pub config: serde_json::Value,
    pub enabled: bool,
}

// --- Agent-facing ---

#[derive(Debug, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub machine_id: String,
    pub working_dir: String,
    pub claude_session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub session_id: String,
    pub ws_url: String,
}

// --- TUI-facing ---

const fn default_liveness() -> Liveness {
    Liveness::Dead
}

const fn default_bucket() -> Bucket {
    Bucket::Working
}

/// Who started a session's underlying job.
///
/// `Foreign` is a `claude --bg` (or shell) job the daemon discovered rather
/// than launched: it is driveable like any other, but nothing automatic of
/// ours may attach to, kill or `claude rm` it — only an explicit user removal.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    /// Launched by cctui.
    #[default]
    Fleet,
    Foreign,
}

impl SessionOrigin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fleet => "fleet",
            Self::Foreign => "foreign",
        }
    }

    /// Reads the marker the daemon merges into `sessions.metadata`. An absent
    /// or unknown value is [`Self::Fleet`]: a session cctui has no discovery
    /// record for is one it started.
    #[must_use]
    pub fn from_metadata(metadata: &serde_json::Value) -> Self {
        match metadata.get("origin").and_then(serde_json::Value::as_str) {
            Some("foreign") => Self::Foreign,
            _ => Self::Fleet,
        }
    }

    #[must_use]
    pub const fn is_foreign(self) -> bool {
        matches!(self, Self::Foreign)
    }
}

/// What a dispatcher polls for once a session should be done.
///
/// `final_assistant_text` joins the trailing visible assistant text rows of
/// the last message, thinking excluded.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionResult {
    pub done: bool,
    #[serde(default)]
    pub end_reason: Option<String>,
    #[serde(default)]
    pub final_assistant_text: Option<String>,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub token_usage: Option<TokenUsage>,
    /// The dispatch waits in its dispatcher's queue; no session exists yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
}

// Public wire/data shape mirrored to TS bindings; the bool fields are independent
// session flags, not a state machine, so refactoring them into enums would churn the API.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionListItem {
    pub id: String,
    pub parent_id: Option<String>,
    pub machine_id: String,
    pub working_dir: String,
    pub status: SessionStatus,
    #[serde(default = "default_liveness")]
    pub liveness: Liveness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<Attention>,
    #[serde(default = "default_bucket")]
    pub bucket: Bucket,
    pub token_usage: TokenUsage,
    pub metadata: serde_json::Value,
    #[serde(default)]
    pub adapter_id: Option<AdapterId>,
    /// Who started the underlying job; `Fleet` unless the daemon discovered it.
    #[serde(default)]
    pub origin: SessionOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_name: Option<String>,
    /// 0–359. `None` = derived from the machine name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_hue: Option<i16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// The mode cctui goes on in and starts others in, when it is not `permission_mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_to_give: Option<String>,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub cache_cold: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_burst_tokens: Option<u64>,
    #[serde(default)]
    pub hibernated: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub labels: Vec<Label>,
    /// The room this session is in, for grouping and the card badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    /// Capped at 99; populated by the live list only.
    #[serde(default)]
    pub unread_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    #[serde(default)]
    pub tool_use_count: u32,
    /// Empty means render nothing.
    #[serde(default)]
    pub todos: Vec<TodoEntry>,
    /// Absent when this session has no open user action and no child with one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_actions: Option<UserActionCounts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_outcome: Option<outcome::SessionOutcome>,
    /// Absent when the session was delivered no rules and holds no memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_counts: Option<ContextCounts>,
    #[serde(default)]
    pub has_token_credentials: bool,
    #[serde(default)]
    pub account_traffic_observed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_links: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_archive_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_by: Option<RemoveInitiator>,
    /// When the session was last archived; absent while it is not archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The session archives itself once its current turn ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archive_when_done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive: Option<KeepaliveState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_keepalive_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Draft only: when the queued launch is due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Draft only: the last launch attempt's failure, kept until it succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_error: Option<String>,
    /// The latest follow-up that continues this session (its `parent_id` is
    /// this one and its relation is `followup`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_session_id: Option<String>,
    /// How many follow-ups continue this session, `next_session_id` included:
    /// above one, the thread forks here.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub followup_count: u32,
    /// The gateway tool guard is lifted for this session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tool_guard_bypass: bool,
    /// Always false: a hidden owner's sessions are left out. Kept on the wire for one release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// The newest turn's prompt size: input + cache read + cache creation.
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    /// The effective auto follow-up threshold in tokens; `None` when it can never fire.
    #[serde(default)]
    pub auto_followup_at: Option<u64>,
    #[serde(default)]
    pub auto_followup_override: Option<auto_followup::AutoFollowupOverride>,
    /// Set when a threshold applies but nothing would start now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_followup_held: Option<auto_followup::FollowupHold>,
    /// The voice and speed this session speaks with, over its owner's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_override: Option<crate::voice::VoiceOverride>,
    /// A person allowed this session to answer its children's permission prompts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub answers_children: bool,
    /// The workflow guard refuses the same call of this session again and again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_stuck: Option<crate::guard_step::GuardAgain>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Cache keep-alive: one tick every `interval_secs` while idle, stopping after
/// `max_ticks` (`0` = never). Human activity resets `ticks_sent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct KeepaliveState {
    pub interval_secs: u32,
    pub max_ticks: u32,
    #[serde(default)]
    pub ticks_sent: u32,
    /// `None` when indefinite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<chrono::DateTime<chrono::Utc>>,
}

/// `enabled: false` clears the schedule; omitted fields use provider defaults.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionKeepaliveRequest {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ticks: Option<u32>,
}

pub const USER_ACTION_LIMIT: usize = 50;
pub const USER_ACTION_TITLE_MAX: usize = 120;
/// Choices on one item: with one there is nothing to choose, more belong on a page.
pub const USER_ACTION_OPTIONS: std::ops::RangeInclusive<usize> = 2..=4;
pub const USER_ACTION_OPTION_LABEL_MAX: usize = 60;
pub const USER_ACTION_OPTION_DESCRIPTION_MAX: usize = 160;
pub const USER_ACTION_ANSWER_MAX: usize = 4000;
/// How long an answer can be taken back before it goes to the agent.
pub const USER_ACTION_UNDO_SECS: i64 = 6;

/// What the agent needs from the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UserActionKind {
    #[default]
    Action,
    Input,
    Decision,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UserActionStatus {
    #[default]
    Open,
    Done,
    Dropped,
}

/// Who resolved an item. The agent must see the user's own ticks, so this is
/// recorded rather than assumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UserActionResolver {
    Agent,
    User,
}

impl UserActionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Action => "action",
            Self::Input => "input",
            Self::Decision => "decision",
        }
    }

    /// Unknown spellings fall back to `action` rather than failing a read: a row
    /// written by a newer server must stay listable.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw {
            "input" => Self::Input,
            "decision" => Self::Decision,
            _ => Self::Action,
        }
    }
}

impl UserActionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw {
            "done" => Self::Done,
            "dropped" => Self::Dropped,
            _ => Self::Open,
        }
    }

    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }
}

impl UserActionResolver {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::User => "user",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "agent" => Some(Self::Agent),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

/// One choice of an item: a tap on it is the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserActionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The agent's own pick; one item has at most one, unless several may be chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
    pub recommended: bool,
}

/// Body for `POST /api/v1/sessions/{id}/user-actions/{aid}/answer`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AnswerUserActionRequest {
    /// Positions of the chosen options. Empty for an answer in own words.
    #[serde(default)]
    pub picks: Vec<usize>,
    /// Own words, or a note to the chosen options.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
}

/// What became of an answer, or of taking one back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserActionAnswered {
    #[serde(flatten)]
    pub list: UserActionList,
    /// False when somebody settled the item first, or when the answer to take
    /// back had already gone to the agent.
    pub applied: bool,
    /// Whether the agent gets it as a message. An ended session does not: the
    /// answer stays on its list.
    pub sent: bool,
}

/// One thing the agent is waiting on from the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserAction {
    pub id: Uuid,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub kind: UserActionKind,
    #[serde(default)]
    pub blocking: bool,
    pub status: UserActionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<UserActionResolver>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(optional, as = "Option<Vec<UserActionOption>>"))]
    pub options: Vec<UserActionOption>,
    /// Several options may be chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
    pub multi: bool,
    /// The answer goes to the agent then, and can be taken back until it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub undo_until: Option<chrono::DateTime<chrono::Utc>>,
}

/// A session's whole list. Every mutation returns it, so the caller — model or
/// browser — never has to reconstruct the state it did not cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserActionList {
    pub session_id: String,
    #[serde(default)]
    pub items: Vec<UserAction>,
}

/// What the daemon-facing add/tick endpoints answer.
///
/// A rejected call is a tool-level result, not an HTTP error: the model must
/// always get the list back with the reason, never a bare failure it could read
/// as "the list is gone".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserActionResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<Uuid>,
    pub list: UserActionList,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/user-actions`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AddUserActionRequest {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub kind: UserActionKind,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(optional, as = "Option<Vec<UserActionOption>>"))]
    pub options: Vec<UserActionOption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
    pub multi: bool,
}

/// Body for `POST /api/v1/daemon/sessions/{id}/user-actions/tick`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct TickUserActionRequest {
    /// A string, not a `Uuid`: a model that invents an id must get the list back
    /// with a readable reason, not a deserialization failure.
    pub id: String,
    pub status: UserActionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Open user-action counts for a session card. `child_*` rolls up the session's
/// subagents, so a parent sees that a child is blocked on the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserActionCounts {
    pub open: u32,
    pub blocking: u32,
    #[serde(default)]
    pub child_open: u32,
    #[serde(default)]
    pub child_blocking: u32,
}

impl UserActionCounts {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.open == 0 && self.child_open == 0
    }
}

/// Context the session carries, for the session card's chip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ContextCounts {
    pub rules: u32,
    pub memories: u32,
}

/// Task-list entry. `status` is `pending`, `in_progress` or `completed`;
/// `active_form` is claude-only.
///
/// `id`, `description`, `blocked_by` and `owner` come from Claude Code's task
/// list (`TaskCreate` / `TaskUpdate`), never from `TodoWrite` or `update_plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct TodoEntry {
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Ids of the tasks this one waits on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// `color` is a CSS hex string.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct Label {
    pub id: String,
    pub name: String,
    pub color: String,
}

/// Get-or-create by name.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct CreateLabelRequest {
    pub name: String,
    pub color: String,
    /// Admin only: create the label for this session's owner, whose
    /// vocabulary the session's labels live in. Ignored for other callers,
    /// whose labels are always their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Admin only: create the label for this machine's owner (the spawn form,
    /// before a session exists). `session_id` wins when both resolve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
}

/// Omitted fields are unchanged.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UpdateLabelRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AttachLabelRequest {
    pub label_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct LabelListResponse {
    pub labels: Vec<Label>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionListResponse {
    pub sessions: Vec<SessionListItem>,
    /// Parents of `sessions` rows that are not themselves in `sessions` (live,
    /// or on another page), so a client can group a child under its parent.
    #[serde(default)]
    pub parents: Vec<SessionParentStub>,
    /// `/sessions/search` only: pass back as `cursor` for the next page; null
    /// once nothing older is left to scan.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// The search ran out of time before filling the page, so more matches may
    /// lie past `next_cursor`.
    #[serde(default)]
    pub partial: bool,
    /// `/sessions/search` first page only: how many sessions match in all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub total: Option<SearchTotal>,
}

/// `at_least` when counting stopped at its cap or time budget, so more may match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SearchTotal {
    pub count: u32,
    pub at_least: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionParentStub {
    pub id: String,
    pub name: Option<String>,
    pub working_dir: String,
    pub status: SessionStatus,
}

/// One transcript match inside a single session. `seq` is `stream_events.id`,
/// the same address pins and the client's jump primitive use; `role` is the
/// webui's `MsgCategory`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ConversationHit {
    pub seq: i64,
    pub ts: i64,
    pub role: String,
    pub tool: Option<String>,
    pub snippet: String,
}

/// `total` counts the hits returned; `truncated` says the scan stopped at the
/// cap, so the real total is higher.
///
/// `partial` says the scan ran out of time first: the hits cover the oldest
/// part of the conversation only, and `truncated` is set too.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ConversationSearchResponse {
    pub hits: Vec<ConversationHit>,
    pub total: u32,
    pub truncated: bool,
    #[serde(default)]
    pub partial: bool,
    /// Tool ids seen among the hits, for the `tool:` autocomplete.
    pub tools: Vec<String>,
}

/// Session counts from SQL aggregates, not the capped list.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionStats {
    /// Includes archived.
    pub total: i64,
    /// In the session list's Working bucket.
    pub live: i64,
    pub needs_input: i64,
    pub archived: i64,
    /// Registered in local calendar periods, including archived.
    pub today: i64,
    pub yesterday: i64,
    /// Since Monday, local.
    pub week: i64,
    pub month: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WindowTokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
}

/// `today` is since local midnight; the rest are rolling.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct TokenUsageWindows {
    pub hour: WindowTokenUsage,
    pub today: WindowTokenUsage,
    pub day: WindowTokenUsage,
    pub week: WindowTokenUsage,
    pub month: WindowTokenUsage,
}

/// Missing buckets are zero-filled client-side.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UsageBucket {
    /// Bucket start, RFC3339 UTC.
    pub bucket: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    /// Dollars, priced from each session's account catalog like the session
    /// list's cost; tokens of an unpriced model add nothing. Absent from a
    /// server that predates pricing.
    #[serde(default)]
    pub cost_usd: f64,
}

/// Attributed by session model, not per turn.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ModelUsage {
    /// `"unknown"` when unrecorded.
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    /// Assistant messages.
    pub messages: u64,
}

/// Empty cells are omitted.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct HeatmapCell {
    /// 0 = Sunday.
    pub dow: u8,
    pub hour: u8,
    pub messages: u64,
    pub output: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UsageAnalytics {
    /// `hour` or `day`.
    pub granularity: String,
    /// Oldest first.
    pub buckets: Vec<UsageBucket>,
    /// By output tokens, descending.
    pub models: Vec<ModelUsage>,
    pub heatmap: Vec<HeatmapCell>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct MessageRequest {
    pub content: String,
    /// Client-minted `UUIDv7` echoed on every event of the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<uuid::Uuid>,
    /// The person typed or dictated all of it: nothing was pasted or put in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typed: bool,
    /// RFC3339, at most 30 days ahead; the request is queued and returns 202.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_at: Option<String>,
    #[serde(default, skip_serializing_if = "auto_followup::SendFollowup::is_auto")]
    pub followup: auto_followup::SendFollowup,
}

/// `launch_at`: RFC3339, at most 30 days ahead.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ScheduleLaunchRequest {
    pub launch_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RenameRequest {
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AutoApproveRequest {
    pub enabled: bool,
}

/// Body of `PUT /sessions/{id}/auto-archive`.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct AutoArchiveRequest {
    pub enabled: bool,
}

/// `None` fields are left unchanged.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SetModelRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Omitted fields inherit from the parent; working dir, adapter and account always do.
///
/// [`Default`] is a whole-session fork: every dial inherited, no prompt.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ForkRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Fork only a slice of history. Claude only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<crate::adapter::ForkExtract>,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ApiError {
    pub error: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
// `no_account` / `auto_account` / `save_draft` / `auto_archive` are independent
// wire flags, each defaulting to false; an enum would change the JSON shape.
#[allow(clippy::struct_excessive_bools)]
pub struct SpawnRequest {
    pub machine_id: String,
    pub working_dir: String,
    pub prompt: Option<String>,
    pub prompt_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Defaults to `claude-code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    /// `None` = the daemon's per-host default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::adapter::PermissionMode>,
    /// Adapter-specific level. `None` = adapter default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Model or family alias. `None` = adapter default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Codex only: `fast` or `default`. `None` = the account's setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// Keys match `^[A-Z_][A-Z0-9_]*$`. Never logged or returned; a draft
    /// keeps the values vault-encrypted.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
    /// Account from the caller's vault to route through the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Disambiguates `account` across providers. `None` = derived from the adapter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Run on the machine's ambient login. Ignored when `account` is set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_account: bool,
    /// Pick the matching account with the most allocation left instead of
    /// rejecting an ambiguous choice. Ignored when `account` or `no_account` is set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_account: bool,
    /// Pick among this pool's members only. Ignored when `account` or `no_account` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Persist as a draft without dispatching.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub save_draft: bool,
    /// Archive once the first turn ends cleanly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_archive: bool,
    /// The prompt came, at least partly, from speech-to-text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dictated: bool,
    /// Draft only: the names of its sealed env. On a draft edit a listed name
    /// sent without a value in `env` keeps its stored value; an unlisted one is dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<String>,
    /// Draft only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_names: Vec<String>,
    /// Attached when the worker registers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_ids: Vec<String>,
    /// `None` = cannot spawn children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(skip))]
    pub spawn_capability: Option<SpawnCapability>,
    /// `followup`: the first prompt embeds the parent's brief. `None` = root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Archive the session a `followup` continues once this one runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(type = "boolean", optional))]
    pub archive_source: bool,
    /// Reusable context to attach. Resolved server-side so a webui spawn, a
    /// `CctuiAgent` child and a dispatch all get the same kit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<SpawnContext>,
    /// Profile this spawn came from. Only its context set is applied here;
    /// the other knobs still arrive as explicit fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub profile_id: Option<uuid::Uuid>,
}

impl std::fmt::Debug for SpawnRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnRequest")
            .field("machine_id", &self.machine_id)
            .field("working_dir", &self.working_dir)
            .field("prompt", &self.prompt)
            .field("prompt_name", &self.prompt_name)
            .field("name", &self.name)
            .field("adapter_id", &self.adapter_id)
            .field("permission_mode", &self.permission_mode)
            .field("effort", &self.effort)
            .field("model", &self.model)
            .field("service_tier", &self.service_tier)
            .field("account", &self.account)
            .field("provider", &self.provider)
            .field("no_account", &self.no_account)
            .field("auto_account", &self.auto_account)
            .field("pool", &self.pool)
            .field("env", &format_args!("<{} secret(s) redacted>", self.env.len()))
            .field("save_draft", &self.save_draft)
            .field("auto_archive", &self.auto_archive)
            .field("dictated", &self.dictated)
            .field("env_keys", &self.env_keys)
            .field("attachment_names", &self.attachment_names)
            .field("label_ids", &self.label_ids)
            .field("context", &self.context)
            .field("profile_id", &self.profile_id)
            .field("spawn_capability", &self.spawn_capability)
            .field("relation", &self.relation)
            .field("parent_session_id", &self.parent_session_id)
            .field("archive_source", &self.archive_source)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpawnResponse {
    pub command_id: Uuid,
    pub status: String,
    /// `None` when unbound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Pre-minted id, when the adapter accepts one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
}

/// Body for `POST /api/v1/sessions/{id}/launch`; `env` wins over the draft's
/// stored env per name and is not stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct LaunchRequest {
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
}

/// `session_id` is set when the adapter accepts a pre-minted id.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ForkResponse {
    pub command_id: Uuid,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ThreadSession {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub working_dir: String,
    pub registered_at: chrono::DateTime<chrono::Utc>,
    /// The entry this one follows up on; `None` on the thread's root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Put away: opening it lands on the follow-up that carried it on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

/// Answer of `POST /sessions/archive`: what it archived and the pinned ids it refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct BatchArchiveResponse {
    pub archived: u32,
    pub skipped_pinned: Vec<String>,
}

/// The follow-up tree through a session: root first, then depth first with
/// siblings oldest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionThreadResponse {
    pub sessions: Vec<ThreadSession>,
}

/// An app of the caller's that can be lent on a machine, and the session that has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct LentApp {
    /// The id of its plugin.
    pub app: String,
    pub machine_id: uuid::Uuid,
    pub session_id: Option<String>,
    /// `false`: it is set up there but doesn't answer now, so it can't be lent.
    pub runs: bool,
}

/// User/assistant transcript as markdown, oldest turns elided past the caps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct BriefResponse {
    pub markdown: String,
    pub turns: u32,
    pub omitted: u32,
    pub truncated: bool,
    /// `?chain=1` only: the follow-up chain root first, ending with this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub sessions: Option<Vec<BriefSession>>,
}

/// One session of a follow-up chain brief. An ancestor the caller cannot read
/// has no `name` and a one-line placeholder for `markdown`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct BriefSession {
    pub id: String,
    pub name: Option<String>,
    pub markdown: String,
    pub turns: u32,
    pub omitted: u32,
    pub truncated: bool,
    /// The newest turns of `markdown` that fit inline beside the pointer to
    /// the file holding the whole chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub tail: Option<String>,
}

/// Absolute paths on the session's machine, in upload order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StageFilesResponse {
    pub paths: Vec<String>,
}

/// Dispatcher-routed session start. `payload` is opaque and forwarded verbatim.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchRequest {
    pub dispatcher: String,
    /// Idempotency key; minted when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Minutes. `None` = runtime default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u32>,
    /// Bearer capability the worker posts its result to. Never logged or persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_url: Option<String>,
    /// The server posts the completion payload here on any terminal state, crashes included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_url: Option<String>,
    /// Signs the webhook body: `X-CCTUI-Signature: sha256=<hex>`. Never logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_secret: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
    /// Account whose gateway env is merged into `payload.env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// `None` = anthropic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// At most one per provider family. Takes precedence over `account`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<DispatchAccount>,
    /// Labels the session gets when its worker registers. Not forwarded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_ids: Vec<String>,
}

/// One `(account, provider)` entry in [`DispatchRequest::accounts`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchAccount {
    pub account: String,
    /// `None` = anthropic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchResponse {
    pub session_id: String,
    pub dispatcher: String,
    /// Opaque dispatcher handle.
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// `dispatched`, `deduplicated`, `redispatched` or `queued`.
    pub status: String,
    /// 1-based place among the profile's queued workers, on `queued` and on a `deduplicated` re-send that joined a still-queued run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
    /// `None` when the dispatcher reports no exposure for the run's profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<DispatchExposure>,
}

/// The Rule of Two exposure the run's worker profile declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchExposure {
    pub untrusted_input: bool,
    pub sensitive_data: bool,
    pub outward: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_gate: Option<HumanGate>,
}

/// The human step bounding a worker's outward actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum HumanGate {
    NoPush,
    DraftPrOnly,
    OutwardHeldForApproval,
    /// An operator-defined gate, or any value this build does not know.
    #[serde(other)]
    Custom,
}

/// Why a dispatched worker never ran to completion as a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FailedDispatchReason {
    /// The dispatcher refused to place the workload.
    Refused,
    NeverRegistered,
    OomKilled,
    Crashed,
    SpawnFailed,
}

/// Why a failed dispatch cannot be re-run in one click.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RerunBlocker {
    Env,
    PromptTruncated,
    /// The prompt had `<redacted>` spans, stored only masked.
    PromptRedacted,
    PayloadTooLarge,
}

/// A dispatch whose worker never registered or died before it could report,
/// as recorded at dispatch time. Never carries env values or callback secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct FailedDispatch {
    pub session_id: String,
    pub dispatcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    /// At most 2 KiB of the inline prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,
    /// Names of the env keys the dispatch carried; values are never stored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_keys: Vec<String>,
    pub reason: FailedDispatchReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub dispatched_at: chrono::DateTime<chrono::Utc>,
    /// `None` when the stored fields re-send as a new dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_blocked: Option<RerunBlocker>,
    /// A later dispatch of the same work by the same caller that ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// The viewer dismissed this card; only listed for the history.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_exit: Option<WorkerExit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<DispatchExposure>,
}

/// How a dispatched worker's container ended, read from the cluster before
/// its pod is reaped. The log tail is scrubbed of secret-looking values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WorkerExit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// The last lines the container wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_tail: Option<String>,
    /// Why the log tail is missing, e.g. the permission the dispatcher lacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs_error: Option<String>,
}

/// Body of `POST /api/v1/dispatch-records/dismiss-all`'s reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DismissedDispatches {
    pub dismissed: u64,
}

/// `image_id` is referenced as `cctui-img://<image_id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionImageUploadResponse {
    pub image_id: String,
}

/// One per skill name, last write wins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillIndexEntry {
    pub name: String,
    pub version: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub uploaded_by_machine: Option<Uuid>,
    pub uploaded_at: chrono::DateTime<chrono::Utc>,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageOverview {
    #[cfg_attr(test, ts(type = "number"))]
    pub database_bytes: u64,
    pub tables: Vec<StorageTableSize>,
    pub images: StorageImages,
    pub sample: Option<StorageSample>,
    pub sample_error: Option<String>,
    pub lifecycle: StorageLifecycleInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageTableSize {
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub table_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub index_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub toast_bytes: u64,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub row_estimate: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageImages {
    #[cfg_attr(test, ts(type = "number"))]
    pub blobs: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub image_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub table_bytes: u64,
}

/// Counts and bytes are already scaled by `100 / percent` of a block sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageSample {
    pub percent: f64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_sampled: u64,
    pub sessions: Vec<StorageSessionSize>,
    pub tools: Vec<StorageToolSize>,
    pub by_size: Vec<StorageBucket>,
    pub by_age: Vec<StorageBucket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageSessionSize {
    pub session_id: String,
    pub name: Option<String>,
    pub harness: Option<String>,
    pub machine: Option<String>,
    pub machine_kind: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub events: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub tool_output_bytes: u64,
}

/// `tool` is empty when the result's call was not found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageToolSize {
    pub tool: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub results: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
}

/// `key` is a stable band id such as `lt_1k` or `d1_7`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageBucket {
    pub key: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub results: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageTrimRule {
    pub enabled: bool,
    pub after_days: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub above_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageDropRule {
    pub enabled: bool,
    pub after_days: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageLifecycleRules {
    #[serde(default)]
    pub trim: Option<StorageTrimRule>,
    #[serde(default)]
    pub drop: Option<StorageDropRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageLifecycleRun {
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub finished_at: Option<chrono::DateTime<chrono::Utc>>,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_scanned: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_trimmed: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_dropped: u64,
    /// A row with the rewritten content already existed.
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_skipped: u64,
    /// Stored payload bytes; the disk gets them back only after vacuum.
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_freed: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageLifecycleInfo {
    pub rules: StorageLifecycleRules,
    pub last_run: Option<StorageLifecycleRun>,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_freed_total: u64,
}

/// Rows are exact only at `percent` 100; bytes are always estimated from stored sizes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct StorageLifecyclePreview {
    pub percent: f64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_trimmed: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rows_dropped: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_freed: u64,
}

#[cfg(test)]
mod tests {
    use super::auto_followup::{
        AutoFollowupOverride, AutoFollowupThreshold, SendFollowup, ThresholdUnit,
    };
    use super::{DaemonAuthResponse, MessageRequest, SessionListItem, UsageBucket};

    /// A server that predates pricing sends buckets without `cost_usd`; a newer
    /// client reads them as unpriced rather than failing the whole response.
    #[test]
    fn an_older_servers_usage_bucket_decodes_with_no_cost() {
        let legacy = r#"{"bucket":"2026-01-01T00:00:00Z","input":1,"output":2,
                         "cache_read":3,"cache_creation":4}"#;
        let bucket: UsageBucket = serde_json::from_str(legacy).expect("legacy bucket");
        assert!(bucket.cost_usd.abs() < f64::EPSILON, "{}", bucket.cost_usd);
        assert_eq!((bucket.input, bucket.output), (1, 2));
    }

    /// A server that predates capability advertising answers without the field;
    /// a newer daemon must read that as "no new event kinds".
    #[test]
    fn an_older_servers_auth_response_still_decodes_with_no_capabilities() {
        let legacy = r#"{
            "session_token": "t",
            "expires_at": "2026-01-01T00:00:00Z",
            "machine_id": "00000000-0000-0000-0000-000000000001",
            "user_id": "00000000-0000-0000-0000-000000000002"
        }"#;
        let resp: DaemonAuthResponse = serde_json::from_str(legacy).expect("legacy auth response");
        assert!(resp.capabilities.is_empty());
        assert!(!crate::capability::has(resp.capabilities.as_slice(), crate::capability::TURN_END));
    }

    #[test]
    fn a_message_request_follows_up_unless_told_never() {
        let plain: MessageRequest = serde_json::from_str(r#"{"content":"hi"}"#).unwrap();
        assert_eq!(plain.followup, SendFollowup::Auto);
        assert!(!serde_json::to_string(&plain).unwrap().contains("followup"));
        let here: MessageRequest =
            serde_json::from_str(r#"{"content":"hi","followup":"never"}"#).unwrap();
        assert_eq!(here.followup, SendFollowup::Never);
        assert!(serde_json::to_string(&here).unwrap().contains(r#""followup":"never""#));
    }

    fn listed(extra: &serde_json::Value) -> SessionListItem {
        let mut item = serde_json::json!({
            "id": "s", "parent_id": null, "machine_id": "m", "working_dir": "/w",
            "status": "active", "token_usage": {"tokens_in": 0, "tokens_out": 0, "cost_usd": 0.0},
            "metadata": {},
        });
        item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(item).unwrap()
    }

    #[test]
    fn a_session_list_item_carries_the_context_measure_and_its_override() {
        let old = listed(&serde_json::json!({}));
        assert_eq!(old.context_tokens, None);
        assert_eq!((old.context_window, old.auto_followup_at), (None, None));
        assert_eq!(old.auto_followup_override, None);

        let item = listed(&serde_json::json!({
            "context_tokens": 160_000, "context_window": 1_000_000, "auto_followup_at": 150_000,
            "auto_followup_override": {
                "enabled": true, "threshold": {"unit": "percent", "value": 15},
            },
        }));
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["context_tokens"], 160_000);
        assert_eq!(json["auto_followup_at"], 150_000);
        let back: SessionListItem = serde_json::from_value(json).unwrap();
        assert_eq!(back.context_window, Some(1_000_000));
        assert_eq!(
            back.auto_followup_override,
            Some(AutoFollowupOverride {
                enabled: Some(true),
                threshold: Some(AutoFollowupThreshold { unit: ThresholdUnit::Percent, value: 15 }),
            })
        );
        let unset = serde_json::to_value(&old).unwrap();
        assert!(unset["context_tokens"].is_null() && unset["auto_followup_override"].is_null());
    }
}
