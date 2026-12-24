//! Everything that waits for an answer from the caller, in one list.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

use crate::adapter::PermissionChoice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    Permission,
    /// The agent asks to trust a folder.
    Trust,
    Question,
    Plan,
    UserAction,
    Approval,
    /// An agent's message to a session whose prompt cache has expired.
    HeldMessage,
    /// A context entry an agent proposed.
    Context,
    /// A linked cctui's message, held or awaiting review.
    LinkMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WaitingItem {
    pub kind: WaitingKind,
    /// What an answer names: the request, action, notification or entry.
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The session's name, else its folder. On another user's context entry,
    /// that user's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_label: Option<String>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `detail` was cut, so it is not enough to decide on.
    #[serde(default)]
    pub cut: bool,
    #[serde(default)]
    pub blocking: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<PermissionChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_id: Option<Uuid>,
    /// The session that asks is archived; answering in it starts a follow-up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
    pub archived: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WaitingList {
    /// Oldest first.
    pub items: Vec<WaitingItem>,
}
