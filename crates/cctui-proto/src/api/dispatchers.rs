//! `/api/v1/dispatchers` — enrolled-dispatcher management.

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// One enrolled dispatcher. Its key is shown once, at enrollment, never here.
#[derive(Debug, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct DispatcherInfo {
    pub id: Uuid,
    pub name: String,
    /// Reported by the binary at enroll: `kubernetes` | `docker` | `http`.
    pub kind: String,
    /// Non-secret fragment of the enrollment key, for display.
    pub key_preview: Option<String>,
    /// When the key stops authenticating; `None` never expires.
    pub key_expires_at: Option<DateTime<Utc>>,
    /// Liveness tier derived from `last_seen_at` age.
    pub liveness: crate::models::MachineLiveness,
    /// Whether a live WS connection is currently registered for this dispatcher.
    pub connected: bool,
    pub last_seen_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The account a dispatch that names none routes through.
    pub default_account: Option<String>,
    /// The pool such a dispatch elects within. Set with no `default_account`,
    /// or the account wins.
    pub default_pool: Option<String>,
}

/// A dispatcher edit.
///
/// `name` renames; each binding field is left untouched when absent, cleared by an empty string,
/// and set otherwise — so the one-control UI can express "bind this pool, drop the account" in a
/// single call.
#[derive(Debug, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export))]
pub struct RenameDispatcher {
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub default_account: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "string | null", optional))]
    pub default_pool: Option<String>,
}
