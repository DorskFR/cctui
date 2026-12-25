//! Deserializable mirrors of the session-binding wire types.
//!
//! The `cctui-proto` originals are `Serialize`-only, so a client that reads
//! them back needs its own structs.

use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SessionBinding {
    pub family: String,
    pub credential_id: Uuid,
    pub account_id: Uuid,
    pub account_name: String,
    /// The accounts the server accepts instead; `None` from one that names none.
    pub options: Option<Vec<SwitchOption>>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SwitchOption {
    pub credential_id: Uuid,
    pub account_id: Uuid,
    pub account_name: String,
    pub provider: String,
    /// Switching moves the binding from the session's user to the caller.
    #[serde(default)]
    pub takeover: bool,
}
