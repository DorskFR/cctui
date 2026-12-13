//! `GET /api/v1/me` — who the presented token resolves to.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct MeResponse {
    /// Coarse role hint for the UI: `admin` | `user` | `machine`. Derived from
    /// scopes + machine id; authority itself lives in `scopes`.
    pub role: String,
    /// Always present now — everyone is a real user. Kept `Option`
    /// for webui wire-compat; never `null` in practice.
    pub user_id: Option<Uuid>,
    /// Resolved from `users.name`.
    pub user_name: Option<String>,
    pub machine_id: Option<Uuid>,
    /// Effective scopes (`key_acls` ∩ `user_acls`) for this request.
    pub scopes: Vec<String>,
    /// Non-secret fragment of the token this request authenticated with,
    /// e.g. `cctui_u_ab1234…ef34`.
    pub token_preview: String,
    /// Whether this credential may enroll a machine or dispatcher whose key
    /// never expires: a sign-in holding all of the account's scopes.
    #[serde(default)]
    pub can_provision: bool,
    /// The two conditions `can_provision` needs. A sign-in is the primary key,
    /// a passkey session or a device login, not a minted key.
    #[serde(default)]
    pub sign_in: bool,
    /// This credential holds every scope of the account.
    #[serde(default)]
    pub full_scopes: bool,
    /// When this credential stops working; `None` never expires. A key it
    /// enrolls without asking for a permanent one ends then too.
    #[serde(default)]
    pub key_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}
