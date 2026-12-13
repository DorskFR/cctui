//! `/api/v1/enroll` and `/api/v1/dispatcher/enroll` — what an enroll returns.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct EnrollDispatcherResponse {
    pub dispatcher_id: Uuid,
    /// The plaintext key — returned ONCE, never recoverable after.
    pub dispatcher_key: String,
    pub server_version: String,
    /// When the key stops working: the enrolling credential's expiry. `None`
    /// never expires, and is what a server that predates the field sends.
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
}

/// The line an enroll prints when the enrolled key will expire.
#[must_use]
pub fn expiry_warning(what: &str, at: DateTime<Utc>) -> String {
    format!(
        "warning: this {what}'s key expires at {} because the enrolling token does; \
         enroll with a non-expiring token for a permanent {what}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_from_a_server_without_the_expiry_parses_as_permanent() {
        let old = r#"{"dispatcher_id":"00000000-0000-0000-0000-000000000001",
                      "dispatcher_key":"k","server_version":"0.34.0-beta.15"}"#;
        let parsed: EnrollDispatcherResponse = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.expires_at, None);
    }

    #[test]
    fn the_warning_names_the_expiry_and_the_fix() {
        let at = DateTime::parse_from_rfc3339("2027-01-02T03:04:05Z").unwrap().to_utc();
        let line = expiry_warning("machine", at);
        assert!(line.contains("2027-01-02T03:04:05Z"), "{line}");
        assert!(line.contains("non-expiring token for a permanent machine"), "{line}");
    }
}
