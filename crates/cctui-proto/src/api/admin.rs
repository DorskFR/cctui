//! `/api/v1/admin/*` and `/api/v1/users/*` — users, machines, keys and tokens.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct CreateUserRequest {
    pub name: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct CreateUserResponse {
    pub id: Uuid,
    pub name: String,
    pub key: String,
}

#[derive(Serialize)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserRow {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// Temporary off switch — auth fails while set, nothing is
    /// invalidated, clearing restores. Distinct from the permanent revoke.
    pub disabled_at: Option<DateTime<Utc>>,
    /// Per-user dispatch permission. Enforced on `POST
    /// /sessions/dispatch`; defaults TRUE.
    pub can_dispatch: bool,
    /// Latest use of any of the user's keys; None until one authenticates.
    #[cfg_attr(feature = "sqlx", sqlx(default))]
    pub last_seen_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct MachineRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub display_name: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// `persistent` (a real daemon) or `ephemeral` (a dispatch/worker pod).
    /// The New-session picker hides `ephemeral` machines.
    pub kind: String,
    /// Operator-set badge hue (0-359). `None` = hash of the name.
    pub hue: Option<i16>,
    /// Non-secret machine-key fragment, e.g. `cctui_m_ab1234…ef34`.
    /// `None` for machines enrolled before the preview column existed.
    pub key_preview: Option<String>,
    /// Kept to itself: nothing passes between its sessions and other machines.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub isolated: bool,
    /// Derived online/stale/offline tier from `last_seen_at` age.
    /// Not a DB column — `#[sqlx(skip)]` makes `query_as` ignore it (filled via
    /// `Default`); the handler fills it in from `last_seen_at` after the fetch.
    #[cfg_attr(feature = "sqlx", sqlx(skip))]
    pub liveness: crate::models::MachineLiveness,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RenameMachineRequest {
    /// `None` clears the override so the UI falls back to `name`.
    pub display_name: Option<String>,
    /// Badge hue override (0-359). `None` clears it (hash fallback).
    /// The PATCH replaces both fields, so callers send the full pair.
    pub hue: Option<i16>,
    /// Keep the machine to itself, or stop doing so. `None` leaves it as it is.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub isolated: Option<bool>,
}

/// Partial update of a user. Any field left `None` is unchanged, so
/// the same endpoint serves both rename and the dispatch-permission toggle.
#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UpdateUserRequest {
    /// Blank/whitespace is rejected (name is `NOT NULL`); `None` leaves it.
    pub name: Option<String>,
    pub can_dispatch: Option<bool>,
    /// `true` sets `disabled_at = now()`, `false` clears it.
    pub disabled: Option<bool>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RelabelTokenRequest {
    /// `None`/blank clears the label.
    pub label: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserTokenRow {
    pub id: Uuid,
    pub label: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// Non-secret fragment for display, e.g. `cctui_u_ab12…ef34`.
    /// `None` for tokens minted before the preview column existed.
    pub token_preview: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RotateResponse {
    pub id: Uuid,
    pub key: String,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UserAclsResponse {
    pub user_id: Uuid,
    /// The user's ceiling (what its keys may be granted), as scope strings.
    pub scopes: Vec<String>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SetAclsRequest {
    /// The full desired scope set (replaces the existing rows). Strings from the
    /// `read|dispatch|enroll|admin` set; unknown values are rejected.
    pub scopes: Vec<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ApiKeyRow {
    pub id: Uuid,
    pub label: Option<String>,
    pub key_preview: Option<String>,
    pub kind: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    /// The key's granted scopes (`key_acls`), filled by the handler. Empty for
    /// a `client` key, whose rights are its kind's.
    #[cfg_attr(feature = "sqlx", sqlx(skip))]
    pub scopes: Vec<String>,
    /// What a `client` key is bound to. Absent for any other kind, and once its
    /// profile or machine is deleted: the key then authenticates nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "sqlx", sqlx(skip))]
    #[cfg_attr(test, ts(optional))]
    pub client: Option<ClientKeyInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ClientKeyInfo {
    pub profile_id: Uuid,
    pub profile_name: String,
    pub machine_id: Uuid,
    pub machine_name: String,
    pub working_dir: String,
    /// `false` once the machine is revoked: the key authenticates nothing.
    pub usable: bool,
    /// See [`ClientKeySpec::allowed_tools`].
    pub allowed_tools: Vec<String>,
    /// Its sessions are deleted for good this many hours after their last
    /// activity. Absent: never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub delete_after_hours: Option<u32>,
    /// Whether a person has confirmed that deletion. Until then it only lists.
    #[serde(default)]
    pub delete_confirmed: bool,
}

/// `PUT /users/{id}/keys/{kid}/purge`, and `POST …/purge/confirm`, which
/// confirms exactly this value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ClientKeyPurgeRequest {
    /// 1 to 8760; `null` for never.
    pub delete_after_hours: Option<u32>,
}

/// What would be deleted of a key's sessions now, and what stays and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ClientKeyPurge {
    pub delete_after_hours: Option<u32>,
    /// Sessions that were last active before this stay.
    pub changed_at: Option<DateTime<Utc>>,
    /// `null` until a person confirms: nothing is deleted before.
    pub confirmed_at: Option<DateTime<Utc>>,
    /// Every session of the key, by state.
    pub due: u32,
    pub deleting: u32,
    pub silent: u32,
    pub kept: u32,
    /// The latest active first, 500 at most.
    pub sessions: Vec<PurgeSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(TS), ts(export))]
pub enum PurgeState {
    /// Goes with the next sweep, once the key is confirmed.
    Due,
    /// The machine was told, or has done its part.
    Deleting,
    /// The machine has not answered for a week.
    Silent,
    /// Stays, for `reason`.
    Kept,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct PurgeSession {
    pub session_id: String,
    pub name: Option<String>,
    pub state: PurgeState,
    /// Why it stays, as a word: see `docs/authz.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
    pub last_activity: DateTime<Utc>,
    pub messages: u32,
    pub pictures: u32,
    /// Since when the machine has not answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub asked_at: Option<DateTime<Utc>>,
}

/// Binds a new key to one profile, one machine and one folder: a program's key,
/// which starts sessions there and sees and drives only those.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ClientKeySpec {
    pub profile_id: Uuid,
    pub machine_id: Uuid,
    /// An absolute path, without `.` or `..` in it.
    pub working_dir: String,
    /// Tools of MCP servers that its Claude Code sessions use without asking,
    /// `mcp__SERVER__TOOL` or `mcp__SERVER__*` for all of one server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub allowed_tools: Vec<String>,
    /// See [`ClientKeyInfo::delete_after_hours`]. Has to be confirmed too.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub delete_after_hours: Option<u32>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct MintKeyRequest {
    pub label: Option<String>,
    /// Scopes to grant — must be ⊆ the owner's ceiling (enforced server-side).
    /// Empty for a `client` key.
    pub scopes: Vec<String>,
    /// Required for a `client` key, at most a year ahead.
    pub expires_at: Option<DateTime<Utc>>,
    /// Makes this a `client` key.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub client: Option<ClientKeySpec>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RevokeKeysRequest {
    pub ids: Vec<Uuid>,
}

/// One key's result in a bulk revoke: each key is revoked on its own, so a
/// refused key leaves the others revoked.
#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct KeyRevokeOutcome {
    pub id: Uuid,
    pub revoked: bool,
    pub error: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RevokeKeysResponse {
    pub outcomes: Vec<KeyRevokeOutcome>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct MintKeyResponse {
    pub id: Uuid,
    /// The plaintext token — returned ONCE, never recoverable after.
    pub key: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MintTokenRequest {
    pub label: Option<String>,
    pub expires_at: Option<chrono::DateTime<Utc>>,
}

#[derive(serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct MintTokenResponse {
    pub token: String,
    pub label: Option<String>,
    pub expires_at: Option<chrono::DateTime<Utc>>,
}

/// A context pack a policy lets the user attach through `payload.env`.
///
/// Matched against `CONTEXT_PACK_URL` / `CONTEXT_PACK_REF` / `CONTEXT_PACK_SUBDIR`.
/// A pinned `git_ref` or `subdir` must match exactly; an unpinned one accepts
/// any value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ContextPackGrant {
    pub name: String,
    pub url: String,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub subdir: Option<String>,
}

/// What a policy-bound user may dispatch.
///
/// Every list restricts its dimension when non-empty and leaves it open when
/// empty; every limit applies only when set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchPolicyRules {
    /// Dispatcher names, resolved across owners.
    #[serde(default)]
    pub dispatchers: Vec<String>,
    /// Allowed `payload.profile` values; the payload must name one.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Allowed `payload.adapter` values (`claude-code` when absent).
    #[serde(default)]
    pub adapters: Vec<String>,
    /// Allowed `payload.model` values; the payload must name one.
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub context_packs: Vec<ContextPackGrant>,
    /// The only task identities the user may select, on any dispatcher it
    /// reaches; when empty, only a dispatcher's owner selects one.
    #[serde(default)]
    pub identities: Vec<String>,
    /// Ceiling on the request `timeout`; a request without one gets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_timeout_minutes: Option<u32>,
    /// Live dispatched sessions allowed at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_concurrent: Option<u32>,
    /// Dispatches allowed per UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub daily_cap: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct DispatchPolicy {
    pub user_id: Uuid,
    pub updated_at: DateTime<Utc>,
    pub rules: DispatchPolicyRules,
}
