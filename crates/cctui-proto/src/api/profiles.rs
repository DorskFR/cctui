//! `/api/v1/profiles` — per-user spawn profiles.

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Claude Code's `autoMode` setting: plain sentences per list. A list holding
/// `$defaults` adds to the built-in rules, one without it replaces them, and an
/// absent one leaves the account's.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AutoModeRules {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub environment: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub allow: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub soft_deny: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub hard_deny: Option<Vec<String>>,
    #[serde(default, rename = "classifyAllShell", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub classify_all_shell: Option<bool>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct SessionProfile {
    #[cfg_attr(test, ts(type = "string"))]
    pub id: Uuid,
    #[cfg_attr(test, ts(type = "string"))]
    pub user_id: Uuid,
    pub name: String,
    pub harness: String,
    #[cfg_attr(test, ts(type = "string | null"))]
    pub account_id: Option<Uuid>,
    #[cfg_attr(test, ts(type = "string | null"))]
    pub pool_id: Option<Uuid>,
    pub no_account: bool,
    pub model_alias: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    pub service_tier: Option<String>,
    /// Context items this profile pins, applied server-side at spawn.
    #[cfg_attr(test, ts(type = "string[]"))]
    pub context_items: Vec<Uuid>,
    /// Copied into each session spawned from this profile.
    #[cfg_attr(feature = "sqlx", sqlx(skip))]
    pub auto_followup: Option<super::auto_followup::AutoFollowupOverride>,
    /// Laid over the account's auto mode rules in each Claude Code session
    /// spawned from this profile.
    #[cfg_attr(feature = "sqlx", sqlx(skip))]
    #[serde(default)]
    pub auto_mode: Option<AutoModeRules>,
    pub sort_order: i32,
    #[cfg_attr(test, ts(type = "string"))]
    pub created_at: DateTime<Utc>,
    #[cfg_attr(test, ts(type = "string"))]
    pub updated_at: DateTime<Utc>,
}

/// The knobs a profile carries.
///
/// The account pick is at most one of `account_id` / `pool_id` / `no_account`; none = Auto (the
/// server elects one). `None` model / effort / permission mode = the harness or account default.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ProfileSpec {
    pub harness: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub account_id: Option<Uuid>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub pool_id: Option<Uuid>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "boolean", optional))]
    pub no_account: bool,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub model_alias: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub effort: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub permission_mode: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub service_tier: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string[]", optional))]
    pub context_items: Vec<Uuid>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub auto_followup: Option<super::auto_followup::AutoFollowupOverride>,
    /// Absent leaves the stored rules, so a client that does not know them
    /// cannot drop them; empty ones clear them.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub auto_mode: Option<AutoModeRules>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct CreateProfileRequest {
    pub name: String,
    #[serde(flatten)]
    pub spec: ProfileSpec,
}

/// Every field optional; the spec, when present, replaces the whole kit (the
/// panel always holds the full one), so a cleared knob really clears.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct UpdateProfileRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub spec: Option<ProfileSpec>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ReorderProfilesRequest {
    #[cfg_attr(test, ts(type = "string[]"))]
    pub ids: Vec<Uuid>,
}
