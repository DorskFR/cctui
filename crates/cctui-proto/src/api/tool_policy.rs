//! `/api/v1/accounts/{id}/tool-policy` — the stored workflow-guard policy.

/// The stored, editable form of an account's policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct ToolPolicy {
    /// Case-insensitive literals.
    #[serde(default)]
    pub terms: Vec<String>,
    /// Case-insensitive regular expressions.
    #[serde(default)]
    pub patterns: Vec<String>,
    /// GitHub owners whose `owner/repo#n` references and PR/issue URLs are
    /// blocked.
    #[serde(default)]
    pub protected_owners: Vec<String>,
    /// Sessions whose cwd is under one of these roots are not scanned.
    #[serde(default)]
    pub exempt_roots: Vec<String>,
}

/// The account policy page: the gateway policy plus the hook rules every
/// session the account launches carries.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct AccountToolPolicy {
    #[serde(flatten)]
    pub guard: ToolPolicy,
    #[serde(default)]
    pub hooks: Vec<crate::hook_policy::HookRule>,
}

/// What saving the account policy page sends.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SaveAccountToolPolicy {
    #[serde(flatten)]
    pub guard: ToolPolicy,
    /// Absent leaves the stored rules, so a page that does not know them
    /// cannot drop them; empty ones clear them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Vec<crate::hook_policy::HookRule>>,
}
