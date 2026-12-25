//! `/api/v1/sessions/{id}/settings` — what applies to one session: the comfort
//! settings it may have differently, and the safety ones it may not.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

/// A setting that keeps the session safe. It is set for the account or the
/// user and cannot be changed for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LockedSetting {
    HookPolicy,
    SoftLimits,
    SecretScrubbing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct LockedState {
    pub setting: LockedSetting,
    pub on: bool,
}

/// Changes here apply from the session's next launch on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SessionSettings {
    /// Launch without the standing rules, save those marked for delivery.
    pub skip_rules: bool,
    /// Lift the account's worktree blocking.
    pub allow_worktrees: bool,
    /// The account blocks worktrees; without that there is nothing to lift.
    pub worktrees_blocked: bool,
    pub locked: Vec<LockedState>,
}

/// `PUT /sessions/{id}/settings`: what is absent stays as it is. Any other
/// key is refused, a safety setting with its reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(deny_unknown_fields)]
pub struct SessionSettingsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub skip_rules: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub allow_worktrees: Option<bool>,
}
