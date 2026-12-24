//! `/api/v1/settings` (per-user blob) and `/api/v1/admin/settings/*`
//! (admin-editable server settings).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use ts_rs::TS;

use crate::api::uploads::UploadCaps;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SettingsPayload {
    pub version: i32,
    pub data: Value,
    /// Opaque marker of the stored row this copy was read from. A `PUT` carrying
    /// one is refused with `409` once another write has landed since; a `PUT`
    /// without one is refused with `428` when a row is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<String>,
}

/// Your settings as they were between two changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SettingsVersion {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub saved_at: DateTime<Utc>,
    pub replaced_at: DateTime<Utc>,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: i64,
}

/// `GET /settings/history`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SettingsHistory {
    pub versions: Vec<SettingsVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(export))]
pub enum SettingSource {
    Settings,
    Env,
    Default,
}

/// Default `CctuiAgent` limits; `null` fields are unset at that layer, and an
/// unset `max_children` or `max_tree_budget_usd` in `effective` means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[allow(clippy::struct_field_names)]
pub struct SpawnDefaults {
    #[serde(default)]
    pub max_children: Option<u32>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub max_tree_budget_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[allow(clippy::struct_field_names)]
pub struct SpawnDefaultsSources {
    pub max_children: SettingSource,
    pub max_depth: SettingSource,
    pub max_tree_budget_usd: SettingSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpawnDefaultsInfo {
    /// The values new sessions get; `null` = unlimited.
    pub effective: SpawnDefaults,
    pub sources: SpawnDefaultsSources,
    pub settings: SpawnDefaults,
    pub env: SpawnDefaults,
    pub defaults: SpawnDefaults,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UpstreamHostsInfo {
    /// The saved, editable entries.
    pub hosts: Vec<String>,
    /// `settings` once a list has been saved, else `default`.
    pub source: SettingSource,
    /// `CCTUI_UPSTREAM_ALLOWED_HOSTS`, always allowed on top of `hosts`.
    pub env: Vec<String>,
    /// Always allowed on top of `hosts` (the `LiteLLM` endpoint and the speech service).
    pub managed: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UpstreamHostsRequest {
    /// `null` clears the saved list; env and managed hosts stay allowed.
    pub hosts: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UploadCapsInfo {
    pub effective: UploadCaps,
    pub defaults: UploadCaps,
    /// `settings` once an admin saved a value, else `default`.
    pub source: SettingSource,
    /// The router's boot-time ceiling; a saved total cap must stay under it.
    #[cfg_attr(test, ts(type = "number"))]
    pub body_limit_bytes: u64,
    /// Env var that sets `body_limit_bytes` (restart required).
    pub body_limit_env: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct UploadCapsRequest {
    /// `null` clears the saved caps, restoring the built-in defaults.
    pub caps: Option<UploadCaps>,
}

/// How long the event log is kept, `GET /admin/instance/event-retention`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct EventRetentionInfo {
    /// Days of events kept; `0` keeps them forever.
    pub days: u32,
    pub default_days: u32,
    /// `settings` once an admin saved a value, else `default`.
    pub source: SettingSource,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct EventRetentionRequest {
    /// `null` clears the saved value, restoring the default.
    pub days: Option<u32>,
}

/// How many sessions a room may hold, `GET /admin/instance/room-limit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RoomLimitInfo {
    pub max_members: u32,
    pub default_max_members: u32,
    /// The highest value the setting takes.
    pub ceiling: u32,
    /// `settings` once an admin saved a value, else `default`.
    pub source: SettingSource,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct RoomLimitRequest {
    /// `null` clears the saved value, restoring the default.
    pub max_members: Option<u32>,
}

/// Non-secret part of the `speech` instance setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(default)]
pub struct SpeechConfig {
    pub enabled: bool,
    /// OpenAI-compatible root, e.g. `https://speech.example/v1`.
    pub base_url: String,
    pub stt_model: String,
    pub stt_language: Option<String>,
    /// Speech heard before live voice shows its text, for models that do
    /// not transcribe live; `None` keeps the browser default.
    pub stt_part_ms: Option<u32>,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_format: String,
    /// Chat model that shortens long messages before they are read aloud;
    /// empty turns summaries off.
    pub summary_model: String,
}

impl Default for SpeechConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: String::new(),
            stt_model: "parakeet".into(),
            stt_language: None,
            stt_part_ms: None,
            tts_model: "kokoro".into(),
            tts_voice: "af_heart".into(),
            tts_format: "opus".into(),
            summary_model: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpeechSettingsInfo {
    pub config: SpeechConfig,
    /// Whether an API key is stored; the key itself is never returned.
    pub has_key: bool,
    /// `settings` once an admin saved a value, else `default`.
    pub source: SettingSource,
    /// Opaque marker of the stored row this copy was read from, empty when
    /// nothing is saved.
    pub revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpeechSettingsRequest {
    pub config: SpeechConfig,
    /// The `revision` the form was loaded from. The save is refused with `409`
    /// once another write has landed since; `null` overwrites unconditionally.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub revision: Option<String>,
    /// A new key to store; `null` keeps the current one.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub api_key: Option<String>,
    /// Drops the stored key.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub clear_key: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct SpeechCatalog {
    pub models: Vec<String>,
    /// The models the service tags as speech-to-text; empty when it tags none.
    pub stt_models: Vec<String>,
    pub tts_models: Vec<String>,
    pub text_models: Vec<String>,
    pub voices: Vec<String>,
}

/// `GET /voice/config`: what the webui may use, without the URL or key.
// Independent capability flags on a wire shape mirrored to TS, not a state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceConfigInfo {
    pub enabled: bool,
    /// Speech-to-text is available: dictation and voice mode can listen.
    pub stt: bool,
    /// Text-to-speech is available: read-aloud and voice mode can speak.
    pub tts: bool,
    pub stt_model: String,
    pub stt_language: Option<String>,
    pub tts_model: String,
    pub tts_voice: String,
    pub tts_format: String,
    /// Whether `/voice/speak` can summarize long text.
    pub can_summarize: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceSpeakRequest {
    pub text: String,
    /// Read a summary of long text instead of all of it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub summarize: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub voice: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceTranscript {
    pub text: String,
}

/// `GET /voice/voices`: the voices the speech service offers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceVoices {
    pub voices: Vec<String>,
}
