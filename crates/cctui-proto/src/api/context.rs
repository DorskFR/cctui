//! `/api/v1/context` — reusable per-user context attached to a session:
//! always-on rules, durable memory notes and prompt templates.

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Whose machines an item reaches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContextReach {
    /// Only machines the item's owner owns.
    #[default]
    Owner,
    /// Every user's machines. Only an admin may set it.
    AllUsers,
}

impl ContextReach {
    #[must_use]
    pub const fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }
}

/// When an item applies.
///
/// Keys are AND-ed, the values of one key are OR-ed, and an empty key matches
/// anything within the item's [`ContextReach`]. Dispatched workers only match
/// with `dispatch`, and only the owner's own dispatches.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextMatch {
    #[serde(default)]
    pub machines: Vec<String>,
    /// Machine group ids of the owner's; a launch on any member matches the
    /// `machines` key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub groups: Vec<String>,
    /// The members of `groups` as the server read them. Ignored on write.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub group_machines: Vec<String>,
    /// Absolute working-dir prefixes, matched on whole path components.
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub adapters: Vec<String>,
    #[serde(default, skip_serializing_if = "ContextReach::is_owner")]
    #[cfg_attr(test, ts(as = "Option<ContextReach>", optional))]
    pub reach: ContextReach,
    /// Also reach workers the owner dispatches.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub dispatch: bool,
    /// Dispatcher names a dispatch must target; empty is any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub dispatchers: Vec<String>,
    /// Dispatch `payload.profile` values; empty is any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub profiles: Vec<String>,
}

impl ContextMatch {
    /// No key and no reach beyond the default.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.machines.is_empty()
            && self.groups.is_empty()
            && self.paths.is_empty()
            && self.labels.is_empty()
            && self.adapters.is_empty()
            && self.reach.is_owner()
            && !self.dispatch
            && self.dispatchers.is_empty()
            && self.profiles.is_empty()
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextItem {
    #[cfg_attr(test, ts(type = "string"))]
    pub id: Uuid,
    #[cfg_attr(test, ts(type = "string"))]
    pub user_id: Uuid,
    /// `memory`, `prompt` or `rule`.
    pub kind: String,
    /// Slug, unique per `(user_id, kind)`; the stable reference a profile or a
    /// spawn request names.
    pub name: String,
    pub title: String,
    pub body: String,
    /// `user` | `machine` | `path` | `label`. Superseded by `match`.
    pub scope: String,
    /// Machine id, working-dir prefix or label id. `None` for `user` scope.
    pub scope_ref: Option<String>,
    #[serde(rename = "match", default)]
    pub match_: ContextMatch,
    pub tags: Vec<String>,
    pub enabled: bool,
    /// A rule that goes into a launch before the unmarked ones, so it is not
    /// the one dropped when they do not all fit.
    #[serde(default)]
    pub must_deliver: bool,
    pub version: i32,
    /// An agent's proposed replacement spec, awaiting the owner's approval.
    #[serde(default)]
    pub pending: Option<ContextItemSpec>,
    #[serde(default)]
    pub created_by_session: Option<String>,
    #[serde(default)]
    pub updated_by_session: Option<String>,
    #[cfg_attr(test, ts(type = "string"))]
    pub created_at: DateTime<Utc>,
    #[cfg_attr(test, ts(type = "string"))]
    pub updated_at: DateTime<Utc>,
}

/// The editable half of an item.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextItemSpec {
    pub kind: String,
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default = "user_scope")]
    pub scope: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub scope_ref: Option<String>,
    /// Wins over `scope`/`scope_ref` when non-empty.
    #[serde(rename = "match", default)]
    pub match_: ContextMatch,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Absent leaves the item's mark as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub must_deliver: Option<bool>,
}

/// The same defaults a body omitting the fields decodes to.
impl Default for ContextItemSpec {
    fn default() -> Self {
        Self {
            kind: String::new(),
            name: String::new(),
            title: String::new(),
            body: String::new(),
            scope: user_scope(),
            scope_ref: None,
            match_: ContextMatch::default(),
            tags: Vec::new(),
            enabled: yes(),
            must_deliver: None,
        }
    }
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UpdateContextItemRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub spec: Option<ContextItemSpec>,
}

/// `POST /context/{id}/pending/{approve,reject}` body: the item as the client
/// rendered it. When given, the proposal is settled only if it is unchanged.
#[derive(Debug, Default, serde::Deserialize, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct SettlePendingRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<i32>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string", optional))]
    pub updated_at: Option<DateTime<Utc>>,
}

/// `GET /context/resolve`: what a launch into these coordinates gets.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ResolvedContextResponse {
    /// Enabled rules whose filter matches; always attached.
    pub rules: Vec<ContextItem>,
    /// Enabled memories whose filter matches; pre-checked, not forced.
    pub memories: Vec<ContextItem>,
    /// Matching rules that do not fit the launch.
    #[serde(default)]
    pub dropped: Vec<AttachedContextRef>,
    /// Bytes of every matching rule, dropped ones included.
    #[serde(default)]
    pub total_bytes: u32,
    /// Rule bytes one launch carries.
    #[serde(default)]
    pub max_bytes: u32,
}

/// The worst launch a saved rule takes part in, when its rules no longer fit.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct RuleOverflow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
    pub total_bytes: u32,
    pub max_bytes: u32,
    /// Names of the rules sessions there start without.
    pub dropped: Vec<String>,
}

/// What `POST /context`, `PATCH /context/{id}` and an approval answer.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct SavedContextItem {
    #[serde(flatten)]
    pub item: ContextItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub overflow: Option<RuleOverflow>,
}

/// `POST /sessions/{id}/context`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AttachContextRequest {
    #[serde(default)]
    pub names: Vec<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AttachContextResponse {
    pub attached: Vec<String>,
    /// Names that matched no memory of the caller's.
    pub unknown: Vec<String>,
}

/// Why a session holds an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ContextSource {
    /// A rule naming no machine: every machine in its reach.
    AllMachines,
    /// A rule naming the session's machine, directly or through a group.
    ThisMachine,
    /// A memory granted at spawn or attached since.
    Attached,
}

/// One item a session received, at the version it received.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AttachedContextRef {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub title: String,
    pub version: i32,
    /// Set on `GET /sessions/{id}/context`; unknown for a deleted rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub source: Option<ContextSource>,
}

/// `GET /sessions/{id}/context`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct SessionContextResponse {
    /// The rules the latest launch delivered.
    pub rules: Vec<AttachedContextRef>,
    /// The memories granted at spawn or attached since.
    pub memories: Vec<AttachedContextRef>,
    /// Rules that applied to the latest launch but did not fit.
    #[serde(default)]
    pub dropped: Vec<AttachedContextRef>,
}

/// The `CctuiContext` tool call the daemon relays to
/// `POST /daemon/sessions/{id}/context`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContextToolRequest {
    /// `list` | `show` | `save` | `attach`.
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub match_: Option<ContextMatch>,
    /// `create` | `replace` | `append`, for `save`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContextToolEntry {
    pub kind: String,
    pub name: String,
    pub title: String,
    #[serde(rename = "match", default)]
    pub match_: ContextMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_summary: Option<String>,
    pub enabled: bool,
    pub version: i32,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub created_by_session: Option<String>,
    #[serde(default)]
    pub updated_by_session: Option<String>,
}

/// What `POST /daemon/sessions/{id}/context` answers. Validation failures
/// arrive as an HTTP error with the human API's message.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContextToolResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContextToolEntry>,
    /// `show` and `save`: the item as it now stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<ContextToolEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// `save`: the change awaits the owner's approval.
    #[serde(default)]
    pub pending: bool,
    /// `save`: which rules no longer fit once it applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// `attach`: the staged file the memories were written to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
}

/// What `PATCH /context` changes on every listed item. List keys merge into
/// the item's filter; a missing key is left alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextMatchLists {
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub machines: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub groups: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub paths: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub labels: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub adapters: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub dispatchers: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub profiles: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextMatchSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub reach: Option<ContextReach>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub dispatch: Option<bool>,
    /// Empty `machines` and `groups` before `add` applies.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub clear_machines: bool,
}

/// `PATCH /context`: one edit applied to many items, directly, with no
/// approval proposal.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct BulkContextUpdate {
    #[cfg_attr(test, ts(type = "string[]"))]
    pub ids: Vec<Uuid>,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<ContextMatchLists>", optional))]
    pub add: ContextMatchLists,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<ContextMatchLists>", optional))]
    pub remove: ContextMatchLists,
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<ContextMatchSet>", optional))]
    pub set: ContextMatchSet,
    /// `rule` or `memory`: turns Enforced on or off. A prompt is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    /// Delete every item instead of editing it; each outcome carries the item
    /// as it was. Combined with any other change it is refused.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub delete: bool,
}

/// One item's outcome in a bulk edit: the item as it now stands, or why it
/// was left alone.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct BulkContextOutcome {
    #[cfg_attr(test, ts(type = "string"))]
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub item: Option<ContextItem>,
    /// HTTP status the single-item edit would have answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct BulkContextResponse {
    pub outcomes: Vec<BulkContextOutcome>,
}

/// One saved version of an item. `GET /context/{id}/revisions`, newest first.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ContextRevision {
    pub version: i32,
    pub spec: ContextItemSpec,
    /// The agent session that wrote it; `None` for a human edit.
    #[serde(default)]
    pub by_session: Option<String>,
    /// The user who saved or approved it; `None` for an agent's own write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "string", optional))]
    pub by_user: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub by_user_name: Option<String>,
    #[cfg_attr(test, ts(type = "string"))]
    pub created_at: DateTime<Utc>,
}

/// A named set of machines an item's `match.groups` can name.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MachineGroup {
    #[cfg_attr(test, ts(type = "string"))]
    pub id: Uuid,
    #[cfg_attr(test, ts(type = "string"))]
    pub user_id: Uuid,
    pub name: String,
    pub machine_ids: Vec<String>,
    #[cfg_attr(test, ts(type = "string"))]
    pub created_at: DateTime<Utc>,
    #[cfg_attr(test, ts(type = "string"))]
    pub updated_at: DateTime<Utc>,
}

/// `POST /context/groups` and `PATCH /context/groups/{id}`. Only an admin may
/// list another user's machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MachineGroupSpec {
    pub name: String,
    #[serde(default)]
    pub machine_ids: Vec<String>,
}

fn user_scope() -> String {
    "user".to_owned()
}

const fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_is_the_wire_name_and_every_key_defaults_to_any() {
        let spec: ContextItemSpec = serde_json::from_str(
            r#"{"kind":"rule","name":"wt","title":"W","match":{"adapters":["codex"]}}"#,
        )
        .expect("decodes");
        assert_eq!(spec.match_.adapters, ["codex"]);
        assert!(spec.match_.paths.is_empty());
        let wire = serde_json::to_value(&spec).expect("encodes");
        assert!(wire.get("match").is_some(), "{wire}");
        assert!(wire.get("match_").is_none(), "{wire}");

        let legacy: ContextItemSpec =
            serde_json::from_str(r#"{"kind":"memory","name":"n","title":"T"}"#).expect("decodes");
        assert!(legacy.match_.is_empty());
        assert_eq!(legacy.scope, "user");

        let built = ContextItemSpec { kind: "memory".into(), ..ContextItemSpec::default() };
        assert_eq!((built.scope.as_str(), built.enabled), (legacy.scope.as_str(), legacy.enabled));
    }
}
