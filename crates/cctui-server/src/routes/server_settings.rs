//! Admin-editable server settings seeded from env. Each value resolves as:
//! saved in `instance_settings` > env > built-in default, and is read at use
//! time so an edit applies without a restart.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};

pub use cctui_proto::api::settings::{
    EventRetentionInfo, EventRetentionRequest, RoomLimitInfo, RoomLimitRequest, SettingSource,
    SpawnDefaults, SpawnDefaultsInfo, SpeechCatalog, SpeechConfig, SpeechSettingsInfo,
    SpeechSettingsRequest, UploadCapsInfo, UploadCapsRequest, UpstreamHostsInfo,
    UpstreamHostsRequest,
};
use cctui_server_extras::rooms;
use cctui_server_kernel::events::{DEFAULT_RETENTION_DAYS, RETENTION_KEY};

use crate::state::AppState;
use cctui_server_kernel::auth::{AuthContext, Scope};
use cctui_server_kernel::error::AppError;
use cctui_server_sessions::uploads::UploadCaps;

const SPAWN_KEY: &str = "spawn_defaults";
const UPSTREAM_KEY: &str = "upstream_allowed_hosts";
const UPLOAD_CAPS_KEY: &str = "upload_caps";
const SPEECH_KEY: &str = "speech";

const fn env_spawn_defaults(config: &cctui_server_kernel::config::Config) -> SpawnDefaults {
    SpawnDefaults {
        max_children: config.spawn_max_children,
        max_depth: config.spawn_max_depth,
        max_tree_budget_usd: config.spawn_max_tree_budget_usd,
    }
}

#[cfg(test)]
use cctui_server_dispatch::spawn_defaults::resolve_spawn_defaults;
use cctui_server_voice::routes::speech_error;

async fn stored<T: serde::de::DeserializeOwned>(pool: &sqlx::PgPool, key: &str) -> Option<T> {
    sqlx::query_scalar::<_, serde_json::Value>("SELECT value FROM instance_settings WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
}

async fn store(
    pool: &sqlx::PgPool,
    key: &str,
    value: Option<serde_json::Value>,
) -> Result<(), AppError> {
    match value {
        Some(v) => {
            sqlx::query(
                "INSERT INTO instance_settings (key, value, updated_at) VALUES ($1, $2, now()) \
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
            )
            .bind(key)
            .bind(v)
            .execute(pool)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM instance_settings WHERE key = $1")
                .bind(key)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

pub async fn read_spawn_defaults(state: &AppState) -> SpawnDefaultsInfo {
    cctui_server_dispatch::spawn_defaults::read(&state.pool, env_spawn_defaults(&state.config))
        .await
}

/// Capability for a session that declares none.
pub async fn spawn_default_capability(state: &AppState) -> cctui_proto::api::SpawnCapability {
    cctui_server_dispatch::spawn_defaults::capability(
        &state.pool,
        env_spawn_defaults(&state.config),
    )
    .await
}

fn validate_spawn_defaults(v: SpawnDefaults) -> Result<SpawnDefaults, AppError> {
    let bad = |msg: &str| AppError::new(StatusCode::BAD_REQUEST, msg);
    if v.max_children == Some(0) {
        return Err(bad("max_children must be a positive integer"));
    }
    if v.max_depth == Some(0) {
        return Err(bad("max_depth must be a positive integer"));
    }
    if v.max_tree_budget_usd.is_some_and(|b| !b.is_finite() || b < 0.0) {
        return Err(bad("max_tree_budget_usd must be a non-negative number"));
    }
    Ok(v)
}

fn admin(ctx: &AuthContext) -> Result<(), AppError> {
    ctx.requires(Scope::Admin).map_err(|s| AppError::new(s, "admin token required"))
}

pub async fn get_spawn_defaults(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<SpawnDefaultsInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(read_spawn_defaults(&state).await))
}

/// Body is the saved layer; a `null` field falls back to env/default.
pub async fn update_spawn_defaults(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<SpawnDefaults>,
) -> Result<Json<SpawnDefaultsInfo>, AppError> {
    admin(&ctx)?;
    let v = validate_spawn_defaults(req)?;
    let value =
        (v != SpawnDefaults::default()).then(|| serde_json::to_value(v).expect("serializable"));
    store(&state.pool, SPAWN_KEY, value).await?;
    Ok(Json(read_spawn_defaults(&state).await))
}

pub fn resolve_upstream_hosts(
    settings: Option<Vec<String>>,
    env: Vec<String>,
) -> UpstreamHostsInfo {
    let managed = cctui_server_kernel::outbound::managed_upstream_entries();
    let source = if settings.is_some() { SettingSource::Settings } else { SettingSource::Default };
    UpstreamHostsInfo { hosts: settings.unwrap_or_default(), source, env, managed }
}

async fn read_upstream_hosts(pool: &sqlx::PgPool) -> Result<UpstreamHostsInfo, sqlx::Error> {
    let raw = sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT value FROM instance_settings WHERE key = $1",
    )
    .bind(UPSTREAM_KEY)
    .fetch_optional(pool)
    .await?;
    let settings = raw.and_then(|v| serde_json::from_value(v).ok());
    Ok(resolve_upstream_hosts(settings, cctui_server_kernel::outbound::env_upstream_entries()))
}

/// Reloads the in-memory upstream allowlist from the table; a failed read
/// keeps the current list.
pub async fn refresh_upstream_allowlist(pool: &sqlx::PgPool) {
    if let Ok(speech) = stored_speech(pool).await {
        let url = speech.as_ref().map(|s| s.config.base_url.as_str()).filter(|u| !u.is_empty());
        cctui_server_kernel::outbound::set_speech_upstream(url);
    }
    match read_upstream_hosts(pool).await {
        Ok(info) => cctui_server_kernel::outbound::set_upstream_allowlist(&info.hosts),
        Err(e) => tracing::warn!(error = %e, "upstream allowlist refresh failed"),
    }
}

/// Other replicas pick an edit up on this tick.
pub async fn upstream_allowlist_task(pool: sqlx::PgPool) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        tick.tick().await;
        refresh_upstream_allowlist(&pool).await;
    }
}

fn validate_upstream_hosts(raw: &[String]) -> Result<Vec<String>, AppError> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw.iter().filter(|e| !e.trim().is_empty()) {
        let host = cctui_server_kernel::outbound::normalize_allowlist_entry(entry)
            .map_err(|e| AppError::new(StatusCode::BAD_REQUEST, e))?;
        if !out.contains(&host) {
            out.push(host);
        }
    }
    Ok(out)
}

pub async fn get_upstream_hosts(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<UpstreamHostsInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(read_upstream_hosts(&state.pool).await?))
}

pub async fn update_upstream_hosts(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<UpstreamHostsRequest>,
) -> Result<Json<UpstreamHostsInfo>, AppError> {
    admin(&ctx)?;
    let value = req
        .hosts
        .as_deref()
        .map(validate_upstream_hosts)
        .transpose()?
        .map(|h| serde_json::to_value(h).expect("serializable"));
    store(&state.pool, UPSTREAM_KEY, value).await?;
    let info = read_upstream_hosts(&state.pool).await?;
    cctui_server_kernel::outbound::set_upstream_allowlist(&info.hosts);
    Ok(Json(info))
}

fn upload_caps_info(stored: Option<UploadCaps>) -> UploadCapsInfo {
    let source = if stored.is_some() { SettingSource::Settings } else { SettingSource::Default };
    UploadCapsInfo {
        effective: stored.unwrap_or_default(),
        defaults: UploadCaps::default(),
        source,
        body_limit_bytes: cctui_server_kernel::config::upload_body_limit(),
        body_limit_env: cctui_server_kernel::config::UPLOAD_BODY_LIMIT_ENV,
    }
}

/// Reject caps the enforcement path could not honour. A total cap at or above
/// the router's body limit would surface as a generic body-limit error instead
/// of the 413 `parse_upload_multipart` raises, so it needs the env var and a
/// restart first.
pub fn validate_upload_caps(caps: UploadCaps, body_limit: u64) -> Result<UploadCaps, AppError> {
    let bad = |msg: String| AppError::new(StatusCode::BAD_REQUEST, msg);
    if caps.max_files == 0 {
        return Err(bad("max_files must be a positive integer".into()));
    }
    if caps.max_file_bytes == 0 || caps.max_total_bytes == 0 {
        return Err(bad("size caps must be positive byte counts".into()));
    }
    if caps.max_file_bytes > caps.max_total_bytes {
        return Err(bad("max_file_bytes cannot exceed max_total_bytes".into()));
    }
    if caps.max_total_bytes >= body_limit {
        return Err(bad(format!(
            "max_total_bytes must stay below the {body_limit}-byte request ceiling; raise {} and restart the server to go higher",
            cctui_server_kernel::config::UPLOAD_BODY_LIMIT_ENV
        )));
    }
    Ok(caps)
}

async fn read_upload_caps(pool: &sqlx::PgPool) -> UploadCapsInfo {
    upload_caps_info(stored(pool, UPLOAD_CAPS_KEY).await)
}

/// The cached caps every upload is checked against, with no database round
/// trip on the upload path.
pub fn cached_upload_caps(state: &AppState) -> UploadCaps {
    *state.upload_caps.read().expect("upload caps lock")
}

/// Reloads the cache from the table; a failed read keeps the current value.
pub async fn refresh_upload_caps(state: &AppState) {
    let caps = read_upload_caps(&state.pool).await.effective;
    *state.upload_caps.write().expect("upload caps lock") = caps;
}

/// Other replicas pick an edit up on this tick.
pub async fn upload_caps_task(state: AppState) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        tick.tick().await;
        refresh_upload_caps(&state).await;
    }
}

pub async fn get_upload_caps(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<UploadCapsInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(read_upload_caps(&state.pool).await))
}

pub async fn update_upload_caps(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<UploadCapsRequest>,
) -> Result<Json<UploadCapsInfo>, AppError> {
    admin(&ctx)?;
    let value = req
        .caps
        .map(|c| validate_upload_caps(c, cctui_server_kernel::config::upload_body_limit()))
        .transpose()?
        .map(|c| serde_json::to_value(c).expect("serializable"));
    store(&state.pool, UPLOAD_CAPS_KEY, value).await?;
    refresh_upload_caps(&state).await;
    Ok(Json(read_upload_caps(&state.pool).await))
}

const MAX_RETENTION_DAYS: u32 = 36_500;

/// Reads the saved value the way the pruner does: a number or a numeric
/// string; anything else falls back to the default.
fn event_retention_info(saved: Option<&serde_json::Value>) -> EventRetentionInfo {
    let parsed = saved
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok())))
        .and_then(|d| u32::try_from(d).ok());
    let default_days = u32::try_from(DEFAULT_RETENTION_DAYS).unwrap_or(u32::MAX);
    EventRetentionInfo {
        days: parsed.unwrap_or(default_days),
        default_days,
        source: if parsed.is_some() { SettingSource::Settings } else { SettingSource::Default },
    }
}

fn validate_event_retention(days: u32) -> Result<u32, AppError> {
    if days > MAX_RETENTION_DAYS {
        return Err(AppError::new(
            StatusCode::BAD_REQUEST,
            format!("days must be between 0 (keep forever) and {MAX_RETENTION_DAYS}"),
        ));
    }
    Ok(days)
}

async fn read_event_retention(pool: &sqlx::PgPool) -> Result<EventRetentionInfo, sqlx::Error> {
    let saved: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = $1")
            .bind(RETENTION_KEY)
            .fetch_optional(pool)
            .await?;
    Ok(event_retention_info(saved.as_ref()))
}

pub async fn get_event_retention(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<EventRetentionInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(read_event_retention(&state.pool).await?))
}

pub async fn update_event_retention(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<EventRetentionRequest>,
) -> Result<Json<EventRetentionInfo>, AppError> {
    admin(&ctx)?;
    let value = req.days.map(validate_event_retention).transpose()?.map(serde_json::Value::from);
    store(&state.pool, RETENTION_KEY, value).await?;
    Ok(Json(read_event_retention(&state.pool).await?))
}

fn room_limit_info(saved: Option<&serde_json::Value>) -> RoomLimitInfo {
    let parsed = saved.and_then(rooms::parse_member_limit);
    RoomLimitInfo {
        max_members: parsed.unwrap_or(rooms::DEFAULT_MEMBER_LIMIT),
        default_max_members: rooms::DEFAULT_MEMBER_LIMIT,
        ceiling: rooms::MEMBER_LIMIT_CEILING,
        source: if parsed.is_some() { SettingSource::Settings } else { SettingSource::Default },
    }
}

async fn read_room_limit(pool: &sqlx::PgPool) -> Result<RoomLimitInfo, sqlx::Error> {
    let saved: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = $1")
            .bind(rooms::MEMBER_LIMIT_KEY)
            .fetch_optional(pool)
            .await?;
    Ok(room_limit_info(saved.as_ref()))
}

pub async fn get_room_limit(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<RoomLimitInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(read_room_limit(&state.pool).await?))
}

pub async fn update_room_limit(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<RoomLimitRequest>,
) -> Result<Json<RoomLimitInfo>, AppError> {
    admin(&ctx)?;
    let value = req.max_members.map(serde_json::Value::from);
    if value.as_ref().is_some_and(|v| rooms::parse_member_limit(v).is_none()) {
        return Err(AppError::new(
            StatusCode::BAD_REQUEST,
            format!("max_members must be between 2 and {}", rooms::MEMBER_LIMIT_CEILING),
        ));
    }
    store(&state.pool, rooms::MEMBER_LIMIT_KEY, value).await?;
    Ok(Json(read_room_limit(&state.pool).await?))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct StoredSpeech {
    #[serde(flatten)]
    config: SpeechConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encrypted_key: Option<String>,
}

/// The saved row, `None` inside when it does not parse, and its revision.
type SpeechRow = (Option<StoredSpeech>, String);

async fn speech_row(pool: &sqlx::PgPool) -> Result<Option<SpeechRow>, sqlx::Error> {
    let row: Option<(serde_json::Value, String)> =
        sqlx::query_as("SELECT value, updated_at::text FROM instance_settings WHERE key = $1")
            .bind(SPEECH_KEY)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(value, revision)| (parse_speech(value), revision)))
}

fn parse_speech(value: serde_json::Value) -> Option<StoredSpeech> {
    serde_json::from_value(value)
        .inspect_err(|e| {
            tracing::warn!(
                error = %e,
                "saved speech setting does not parse; voice features stay off until it is saved again"
            );
        })
        .ok()
}

async fn stored_speech(pool: &sqlx::PgPool) -> Result<Option<StoredSpeech>, sqlx::Error> {
    Ok(speech_row(pool).await?.and_then(|(stored, _)| stored))
}

fn speech_info(row: Option<&SpeechRow>) -> SpeechSettingsInfo {
    let stored = row.and_then(|(stored, _)| stored.as_ref());
    SpeechSettingsInfo {
        config: stored.map(|s| s.config.clone()).unwrap_or_default(),
        has_key: stored.is_some_and(|s| s.encrypted_key.is_some()),
        source: if stored.is_some() { SettingSource::Settings } else { SettingSource::Default },
        revision: row.map(|(_, revision)| revision.clone()).unwrap_or_default(),
    }
}

fn stale_speech() -> AppError {
    AppError::new(
        StatusCode::CONFLICT,
        "speech settings were changed elsewhere since this form loaded; reload and try again",
    )
}

/// Writes `value` only while the row is still at `expected` (`""`: no row).
/// `None` writes unconditionally. `false` when the row moved on.
async fn store_speech(
    pool: &sqlx::PgPool,
    value: Option<serde_json::Value>,
    expected: Option<&str>,
) -> Result<bool, AppError> {
    let Some(expected) = expected else {
        store(pool, SPEECH_KEY, value).await?;
        return Ok(true);
    };
    let written: Option<String> =
        match (value, expected) {
            (Some(v), "") => {
                sqlx::query_scalar(
                    "INSERT INTO instance_settings (key, value, updated_at) VALUES ($1, $2, now()) \
                 ON CONFLICT (key) DO NOTHING RETURNING key",
                )
                .bind(SPEECH_KEY)
                .bind(v)
                .fetch_optional(pool)
                .await?
            }
            (Some(v), revision) => {
                sqlx::query_scalar(
                    "UPDATE instance_settings SET value = $2, updated_at = now() \
                 WHERE key = $1 AND updated_at::text = $3 RETURNING key",
                )
                .bind(SPEECH_KEY)
                .bind(v)
                .bind(revision.to_owned())
                .fetch_optional(pool)
                .await?
            }
            (None, "") => sqlx::query_scalar(
                "SELECT $1::text WHERE NOT EXISTS (SELECT 1 FROM instance_settings WHERE key = $1)",
            )
            .bind(SPEECH_KEY)
            .fetch_optional(pool)
            .await?,
            (None, revision) => {
                sqlx::query_scalar(
                    "DELETE FROM instance_settings WHERE key = $1 AND updated_at::text = $2 \
                 RETURNING key",
                )
                .bind(SPEECH_KEY)
                .bind(revision.to_owned())
                .fetch_optional(pool)
                .await?
            }
        };
    Ok(written.is_some())
}

/// The audit payload of a save: changed field names with their before and
/// after values, the key only by name. `None` when nothing changed.
fn speech_change_detail(
    prev: Option<&StoredSpeech>,
    next: &StoredSpeech,
) -> Option<serde_json::Value> {
    use serde_json::{Map, Value};
    let fields = |c: &SpeechConfig| match serde_json::to_value(c) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let before = fields(&prev.map(|p| p.config.clone()).unwrap_or_default());
    let after = fields(&next.config);
    let (mut changed, mut from, mut to) = (Vec::new(), Map::new(), Map::new());
    for (field, value) in after {
        let old = before.get(&field).cloned().unwrap_or(Value::Null);
        if old != value {
            changed.push(Value::String(field.clone()));
            from.insert(field.clone(), old);
            to.insert(field, value);
        }
    }
    if prev.and_then(|p| p.encrypted_key.as_ref()) != next.encrypted_key.as_ref() {
        changed.push(Value::String("api_key".into()));
    }
    (!changed.is_empty()).then(
        || serde_json::json!({ "setting": SPEECH_KEY, "changed": changed, "from": from, "to": to }),
    )
}

async fn audit_setting(state: &AppState, ctx: &AuthContext, detail: serde_json::Value) {
    use cctui_server_kernel::state_events::{Actor, Event, kind};
    let event = Event::new(kind::SETTINGS_UPDATED, Actor::User(ctx.user_id)).detail(detail);
    if let Err(err) = cctui_server_kernel::state_events::record_now(state, event).await {
        tracing::warn!(%err, "settings audit event insert failed");
    }
}

/// The saved speech setting with its decrypted key, read at use time.
pub async fn read_speech(pool: &sqlx::PgPool) -> Result<(SpeechConfig, Option<String>), AppError> {
    let stored = stored_speech(pool).await?.unwrap_or_default();
    let key = match stored.encrypted_key {
        Some(enc) => Some(
            cctui_server_kernel::crypto::decrypt(&enc, &cctui_server_kernel::crypto::vault_key())
                .ok_or_else(|| {
                AppError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "speech API key cannot be decrypted",
                )
            })?,
        ),
        None => None,
    };
    Ok((stored.config, key))
}

/// Under the browser's 28 s part cap.
const STT_PART_MS: std::ops::RangeInclusive<u32> = 1_000..=28_000;
const SPEECH_FORMATS: &[&str] = &["opus", "mp3", "aac", "flac", "wav", "pcm"];

fn validate_speech(c: SpeechConfig) -> Result<SpeechConfig, AppError> {
    let bad = |msg: String| AppError::new(StatusCode::BAD_REQUEST, msg);
    let trim = |s: &str| s.trim().to_owned();
    let c = SpeechConfig {
        enabled: c.enabled,
        base_url: trim(&c.base_url).trim_end_matches('/').to_owned(),
        stt_model: trim(&c.stt_model),
        stt_language: c.stt_language.map(|l| trim(&l)).filter(|l| !l.is_empty()),
        stt_part_ms: c.stt_part_ms,
        tts_model: trim(&c.tts_model),
        tts_voice: trim(&c.tts_voice),
        tts_format: trim(&c.tts_format).to_ascii_lowercase(),
        summary_model: trim(&c.summary_model),
    };
    if c.base_url.is_empty() {
        if c.enabled {
            return Err(bad("base_url is required to enable speech".into()));
        }
    } else {
        let url = reqwest::Url::parse(&c.base_url)
            .map_err(|_| bad(format!("`{}` is not a URL", c.base_url)))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(bad("base_url must be an http(s) URL with a host".into()));
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() {
            return Err(bad("base_url cannot carry credentials or a query".into()));
        }
    }
    if c.stt_model.is_empty() && c.tts_model.is_empty() {
        return Err(bad("stt_model or tts_model is required".into()));
    }
    if !c.tts_model.is_empty() && c.tts_voice.is_empty() {
        return Err(bad("tts_voice is required with a tts_model".into()));
    }
    for (name, v) in [
        ("stt_model", &c.stt_model),
        ("tts_model", &c.tts_model),
        ("tts_voice", &c.tts_voice),
        ("summary_model", &c.summary_model),
    ] {
        if v.len() > 128 {
            return Err(bad(format!("{name} must be at most 128 characters")));
        }
    }
    if c.stt_language.as_deref().is_some_and(|l| {
        l.len() > 16 || !l.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    }) {
        return Err(bad("stt_language must be a language code such as `en`".into()));
    }
    if c.stt_part_ms.is_some_and(|ms| !STT_PART_MS.contains(&ms)) {
        return Err(bad("stt_part_ms must be 1000 to 28000 milliseconds".into()));
    }
    if !SPEECH_FORMATS.contains(&c.tts_format.as_str()) {
        return Err(bad(format!("tts_format must be one of {}", SPEECH_FORMATS.join(", "))));
    }
    Ok(c)
}

fn validate_speech_key(raw: &str) -> Result<String, AppError> {
    let key = raw.trim();
    if key.is_empty() || key.len() > 4096 || key.chars().any(char::is_whitespace) {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "api_key must be a single token"));
    }
    Ok(key.to_owned())
}

pub async fn get_speech(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<SpeechSettingsInfo>, AppError> {
    admin(&ctx)?;
    Ok(Json(speech_info(speech_row(&state.pool).await?.as_ref())))
}

pub async fn update_speech(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<SpeechSettingsRequest>,
) -> Result<Json<SpeechSettingsInfo>, AppError> {
    admin(&ctx)?;
    let config = validate_speech(req.config)?;
    let new_key = req.api_key.as_deref().map(validate_speech_key).transpose()?;
    let row = speech_row(&state.pool).await?;
    let current_revision = row.as_ref().map_or("", |(_, revision)| revision.as_str());
    if req.revision.as_deref().is_some_and(|r| r != current_revision) {
        return Err(stale_speech());
    }
    let current = row.and_then(|(stored, _)| stored);
    let encrypted_key = match (new_key, req.clear_key.unwrap_or(false)) {
        (Some(k), _) => Some(cctui_server_kernel::crypto::encrypt(
            &k,
            &cctui_server_kernel::crypto::vault_key(),
        )),
        (None, true) => None,
        (None, false) => current.as_ref().and_then(|c| c.encrypted_key.clone()),
    };
    let tts_changed = current.as_ref().is_none_or(|c| {
        (&c.config.base_url, &c.config.tts_model, &c.config.tts_voice)
            != (&config.base_url, &config.tts_model, &config.tts_voice)
    });
    if tts_changed {
        let key = encrypted_key.as_deref().and_then(|enc| {
            cctui_server_kernel::crypto::decrypt(enc, &cctui_server_kernel::crypto::vault_key())
        });
        check_tts_voice(&config, key).await?;
    }
    let next = StoredSpeech { config, encrypted_key };
    let value = (next != StoredSpeech::default())
        .then(|| serde_json::to_value(&next).expect("serializable"));
    if !store_speech(&state.pool, value, req.revision.as_deref()).await? {
        return Err(stale_speech());
    }
    refresh_upstream_allowlist(&state.pool).await;
    if let Some(detail) = speech_change_detail(current.as_ref(), &next) {
        audit_setting(&state, &ctx, detail).await;
    }
    Ok(Json(speech_info(speech_row(&state.pool).await?.as_ref())))
}

/// Refuses a voice the service does not list for `tts_model`; a service that
/// lists none or cannot be reached lets it through.
async fn check_tts_voice(config: &SpeechConfig, key: Option<String>) -> Result<(), AppError> {
    if config.tts_model.is_empty() {
        return Ok(());
    }
    let Ok(client) = cctui_server_voice::speech::SpeechClient::for_upstream(config.clone(), key)
    else {
        return Ok(());
    };
    let voices = client.voices(&config.tts_model).await.unwrap_or_default();
    if voices.is_empty() || voices.contains(&config.tts_voice) {
        return Ok(());
    }
    Err(AppError::new(
        StatusCode::BAD_REQUEST,
        format!("tts_voice {} is not a voice of {}", config.tts_voice, config.tts_model),
    ))
}

pub async fn speech_client(
    state: &AppState,
) -> Result<cctui_server_voice::speech::SpeechClient, AppError> {
    let (config, key) = read_speech(&state.pool).await?;
    cctui_server_voice::speech::SpeechClient::for_upstream(config, key)
        .map_err(|e| speech_error(&e))
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct SpeechCatalogQuery {
    pub tts_model: Option<String>,
}

/// Models the configured service offers and the voices of `tts_model`
/// (default: the saved one), for the admin pickers.
pub async fn speech_catalog(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
    axum::extract::Query(query): axum::extract::Query<SpeechCatalogQuery>,
) -> Result<Json<SpeechCatalog>, AppError> {
    admin(&ctx)?;
    let client = speech_client(&state).await?;
    let models = client.models().await.map_err(|e| speech_error(&e))?;
    let tts_model = query.tts_model.filter(|m| !m.trim().is_empty());
    let tts_model = tts_model.as_deref().unwrap_or(&client.config().tts_model);
    let voices = client.voices(tts_model).await.unwrap_or_default();
    Ok(Json(catalog(models, voices)))
}

fn catalog(
    models: Vec<cctui_server_voice::speech::ModelEntry>,
    voices: Vec<String>,
) -> SpeechCatalog {
    let tagged = |role: &str| {
        models
            .iter()
            .filter(|m| m.owned_by.as_deref() == Some(role))
            .map(|m| m.id.clone())
            .collect::<Vec<_>>()
    };
    SpeechCatalog {
        stt_models: tagged("stt"),
        tts_models: tagged("tts"),
        text_models: tagged("text"),
        models: models.into_iter().map(|m| m.id).collect(),
        voices,
    }
}

/// Health check plus a short synthesis the admin UI plays back.
pub async fn test_speech(
    State(state): State<AppState>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<axum::response::Response, AppError> {
    admin(&ctx)?;
    let client = speech_client(&state).await?;
    client.health().await.map_err(|e| speech_error(&e))?;
    let audio =
        client.synthesize("Speech is working.", None, None).await.map_err(|e| speech_error(&e))?;
    let mime = cctui_server_voice::routes::audio_mime(&client.config().tts_format);
    Ok(([(http::header::CONTENT_TYPE, mime)], audio).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn ctx(scopes: &[Scope]) -> AuthContext {
        AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
            expires_at: None,
        }
    }

    #[test]
    fn event_retention_reads_a_number_or_a_numeric_string_and_falls_back_to_the_default() {
        let default_days = u32::try_from(DEFAULT_RETENTION_DAYS).unwrap();
        let unset = event_retention_info(None);
        assert_eq!((unset.days, unset.source), (default_days, SettingSource::Default));
        assert_eq!(unset.default_days, default_days);
        let forever = event_retention_info(Some(&serde_json::json!(0)));
        assert_eq!((forever.days, forever.source), (0, SettingSource::Settings));
        let text = event_retention_info(Some(&serde_json::json!("30")));
        assert_eq!((text.days, text.source), (30, SettingSource::Settings));
        for junk in [serde_json::json!(-1), serde_json::json!("soon"), serde_json::json!(null)] {
            let info = event_retention_info(Some(&junk));
            assert_eq!((info.days, info.source), (default_days, SettingSource::Default), "{junk}");
        }
    }

    #[test]
    fn event_retention_refuses_more_than_a_century() {
        assert_eq!(validate_event_retention(0).unwrap(), 0);
        assert_eq!(validate_event_retention(MAX_RETENTION_DAYS).unwrap(), MAX_RETENTION_DAYS);
        let err = validate_event_retention(MAX_RETENTION_DAYS + 1).unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn upload_caps_fall_back_to_the_built_ins() {
        let info = upload_caps_info(None);
        assert_eq!(info.source, SettingSource::Default);
        assert_eq!(info.effective, UploadCaps::default());
        assert_eq!(info.body_limit_env, cctui_server_kernel::config::UPLOAD_BODY_LIMIT_ENV);

        let saved = UploadCaps { max_files: 3, max_file_bytes: 1024, max_total_bytes: 4096 };
        let info = upload_caps_info(Some(saved));
        assert_eq!(info.source, SettingSource::Settings);
        assert_eq!(info.effective, saved);
        assert_eq!(info.defaults, UploadCaps::default());
    }

    #[test]
    fn upload_caps_at_or_above_the_body_ceiling_are_refused_by_name() {
        let limit = 1000;
        let at = UploadCaps { max_files: 1, max_file_bytes: 10, max_total_bytes: limit };
        let err = validate_upload_caps(at, limit).unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
        assert!(
            err.message().contains(cctui_server_kernel::config::UPLOAD_BODY_LIMIT_ENV),
            "{}",
            err.message()
        );
        assert!(err.message().contains("1000"), "{}", err.message());
        assert!(
            validate_upload_caps(UploadCaps { max_total_bytes: limit + 1, ..at }, limit).is_err()
        );
        assert!(
            validate_upload_caps(UploadCaps { max_total_bytes: limit - 1, ..at }, limit).is_ok()
        );
    }

    #[test]
    fn upload_caps_reject_zeroes_and_an_inverted_pair() {
        let limit = 1000;
        let ok = UploadCaps { max_files: 2, max_file_bytes: 100, max_total_bytes: 200 };
        assert!(validate_upload_caps(ok, limit).is_ok());
        for bad in [
            UploadCaps { max_files: 0, ..ok },
            UploadCaps { max_file_bytes: 0, ..ok },
            UploadCaps { max_total_bytes: 0, ..ok },
            UploadCaps { max_file_bytes: 300, ..ok },
        ] {
            assert_eq!(
                validate_upload_caps(bad, limit).unwrap_err().status(),
                StatusCode::BAD_REQUEST,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn spawn_defaults_resolve_settings_then_env_then_default() {
        let settings = SpawnDefaults { max_children: Some(2), ..Default::default() };
        let env =
            SpawnDefaults { max_children: Some(5), max_depth: Some(1), max_tree_budget_usd: None };
        let info = resolve_spawn_defaults(settings, env);
        assert_eq!(info.effective.max_children, Some(2));
        assert_eq!(info.sources.max_children, SettingSource::Settings);
        assert_eq!(info.effective.max_depth, Some(1));
        assert_eq!(info.sources.max_depth, SettingSource::Env);
        assert_eq!(info.effective.max_tree_budget_usd, None, "unset budget is unlimited");
        assert_eq!(info.sources.max_tree_budget_usd, SettingSource::Default);
    }

    #[test]
    fn spawn_defaults_are_unlimited_unless_set_explicitly() {
        let info = resolve_spawn_defaults(SpawnDefaults::default(), SpawnDefaults::default());
        assert_eq!(info.effective.max_children, None);
        assert_eq!(info.effective.max_tree_budget_usd, None);
        assert_eq!(info.effective.max_depth, Some(cctui_proto::api::DEFAULT_MAX_DEPTH));
        assert_eq!(info.defaults.max_children, None);
        assert_eq!(info.defaults.max_tree_budget_usd, None);
    }

    #[test]
    fn spawn_defaults_validation() {
        let ok = SpawnDefaults {
            max_children: Some(1),
            max_depth: Some(1),
            max_tree_budget_usd: Some(0.0),
        };
        assert!(validate_spawn_defaults(ok).is_ok());
        for bad in [
            SpawnDefaults { max_children: Some(0), ..Default::default() },
            SpawnDefaults { max_depth: Some(0), ..Default::default() },
            SpawnDefaults { max_tree_budget_usd: Some(-1.0), ..Default::default() },
            SpawnDefaults { max_tree_budget_usd: Some(f64::INFINITY), ..Default::default() },
            SpawnDefaults { max_tree_budget_usd: Some(f64::NAN), ..Default::default() },
        ] {
            assert_eq!(validate_spawn_defaults(bad).unwrap_err().status(), StatusCode::BAD_REQUEST);
        }
        let parsed: Result<SpawnDefaults, _> = serde_json::from_str(r#"{"max_children": -1}"#);
        assert!(parsed.is_err());
    }

    #[test]
    fn upstream_hosts_keep_env_separate_from_saved() {
        let env = vec!["a.example".to_owned()];
        let info = resolve_upstream_hosts(Some(vec!["b.example".into()]), env.clone());
        assert_eq!(info.hosts, vec!["b.example".to_owned()]);
        assert_eq!((info.source, info.env), (SettingSource::Settings, env.clone()));
        let info = resolve_upstream_hosts(None, env.clone());
        assert_eq!((info.hosts.len(), info.source), (0, SettingSource::Default));
        assert_eq!(info.env, env);
        let info = resolve_upstream_hosts(None, vec![]);
        assert_eq!((info.hosts.len(), info.source), (0, SettingSource::Default));
    }

    #[test]
    fn upstream_hosts_validation_normalizes_and_dedupes() {
        let ok =
            validate_upstream_hosts(&[" A.example ".into(), "a.example".into(), String::new()]);
        assert_eq!(ok.unwrap(), vec!["a.example".to_owned()]);
        let bad = validate_upstream_hosts(&["https://a.example".into()]);
        assert_eq!(bad.unwrap_err().status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn upstream_hosts_round_trip_and_apply_without_restart() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) = state("upstream_hosts_round_trip_and_apply_without_restart").await else {
            return;
        };
        let url = "http://settings-allowlist-probe.internal:8123/v1";
        let denied = update_upstream_hosts(
            State(state.clone()),
            Extension(ctx(&[])),
            Json(UpstreamHostsRequest { hosts: Some(vec!["x.example".into()]) }),
        )
        .await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        let denied = get_upstream_hosts(State(state.clone()), Extension(ctx(&[]))).await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(url).is_err());

        let Json(info) = update_upstream_hosts(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(UpstreamHostsRequest {
                hosts: Some(vec!["Settings-Allowlist-Probe.internal:8123".into()]),
            }),
        )
        .await
        .unwrap();
        assert_eq!(info.source, SettingSource::Settings);
        assert_eq!(info.hosts, vec!["settings-allowlist-probe.internal:8123".to_owned()]);
        cctui_server_kernel::outbound::upstream_url_permitted(url).unwrap();
        cctui_server_kernel::outbound::validate_upstream_url(url).await.unwrap();

        let bad = update_upstream_hosts(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(UpstreamHostsRequest { hosts: Some(vec!["*.example".into()]) }),
        )
        .await;
        assert_eq!(bad.unwrap_err().status(), StatusCode::BAD_REQUEST);

        let Json(info) = update_upstream_hosts(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(UpstreamHostsRequest { hosts: None }),
        )
        .await
        .unwrap();
        assert_ne!(info.source, SettingSource::Settings);
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(url).is_err());
    }

    #[test]
    fn the_catalog_sorts_tagged_models_by_role() {
        let m = |id: &str, owned_by: Option<&str>| cctui_server_voice::speech::ModelEntry {
            id: id.into(),
            owned_by: owned_by.map(str::to_owned),
        };
        let c = catalog(
            vec![
                m("parakeet", Some("stt")),
                m("kokoro", Some("tts")),
                m("qwen3-1.7b", Some("text")),
                m("gpt-4o", Some("openai")),
            ],
            vec!["af_heart".into()],
        );
        assert_eq!(c.models, ["parakeet", "kokoro", "qwen3-1.7b", "gpt-4o"]);
        assert_eq!(
            (c.stt_models, c.tts_models, c.text_models),
            (vec!["parakeet".to_owned()], vec!["kokoro".to_owned()], vec!["qwen3-1.7b".to_owned()])
        );
    }

    #[test]
    fn speech_validation_trims_and_rejects_bad_values() {
        let ok = SpeechConfig {
            enabled: true,
            base_url: " https://speech.example/v1/ ".into(),
            stt_language: Some(" ".into()),
            tts_format: "MP3".into(),
            summary_model: " qwen3-1.7b ".into(),
            stt_part_ms: Some(2_000),
            ..SpeechConfig::default()
        };
        let v = validate_speech(ok.clone()).unwrap();
        assert_eq!(v.stt_part_ms, Some(2_000));
        for edge in [1_000, 28_000] {
            assert!(
                validate_speech(SpeechConfig { stt_part_ms: Some(edge), ..ok.clone() }).is_ok()
            );
        }
        assert_eq!(v.base_url, "https://speech.example/v1");
        assert_eq!(v.summary_model, "qwen3-1.7b");
        assert_eq!((v.stt_language, v.tts_format.as_str()), (None, "mp3"));
        assert!(validate_speech(SpeechConfig::default()).is_ok());
        for half in [
            SpeechConfig { stt_model: " ".into(), ..ok.clone() },
            SpeechConfig { tts_model: String::new(), tts_voice: String::new(), ..ok.clone() },
        ] {
            assert!(validate_speech(half.clone()).is_ok(), "{half:?}");
        }
        for bad in [
            SpeechConfig { base_url: String::new(), ..ok.clone() },
            SpeechConfig { base_url: "ftp://speech.example".into(), ..ok.clone() },
            SpeechConfig { base_url: "https://u:p@speech.example/v1".into(), ..ok.clone() },
            SpeechConfig { base_url: "not a url".into(), ..ok.clone() },
            SpeechConfig { tts_voice: " ".into(), ..ok.clone() },
            SpeechConfig { stt_model: String::new(), tts_model: String::new(), ..ok.clone() },
            SpeechConfig { stt_model: "m".repeat(129), ..ok.clone() },
            SpeechConfig { stt_language: Some("en; drop".into()), ..ok.clone() },
            SpeechConfig { summary_model: "m".repeat(129), ..ok.clone() },
            SpeechConfig { stt_part_ms: Some(999), ..ok.clone() },
            SpeechConfig { stt_part_ms: Some(28_001), ..ok.clone() },
            SpeechConfig { tts_format: "ogg".into(), ..ok },
        ] {
            let status = validate_speech(bad.clone()).unwrap_err().status();
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad:?}");
        }
        assert!(validate_speech_key("sk abc").is_err());
        assert!(validate_speech_key("  ").is_err());
        assert_eq!(validate_speech_key(" sk-1 ").unwrap(), "sk-1");
    }

    #[test]
    fn a_speech_config_saved_before_part_length_loads_with_the_default() {
        let old = r#"{"enabled":true,"base_url":"https://s.example/v1","encrypted_key":"k"}"#;
        let stored: StoredSpeech = serde_json::from_str(old).unwrap();
        assert!(stored.config.enabled);
        assert_eq!((stored.config.stt_part_ms, stored.encrypted_key.as_deref()), (None, Some("k")));
        let stored: StoredSpeech = serde_json::from_str(r#"{"stt_part_ms":2500}"#).unwrap();
        assert_eq!(stored.config.stt_part_ms, Some(2_500));
    }

    #[tokio::test]
    async fn speech_key_is_encrypted_redacted_and_host_allowlisted() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) = state("speech_key_is_encrypted_redacted_and_host_allowlisted").await
        else {
            return;
        };
        cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
        let url = "http://speech-router.speech-probe.svc:8000/v1";
        let put = |config: SpeechConfig, api_key: Option<&str>, clear_key: Option<bool>| {
            update_speech(
                State(state.clone()),
                Extension(ctx(&[Scope::Admin])),
                Json(SpeechSettingsRequest {
                    config,
                    revision: None,
                    api_key: api_key.map(Into::into),
                    clear_key,
                }),
            )
        };
        let denied = get_speech(State(state.clone()), Extension(ctx(&[]))).await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(url).is_err());

        let config =
            SpeechConfig { enabled: true, base_url: url.into(), ..SpeechConfig::default() };
        let Json(info) = put(config.clone(), Some("sk-speech-secret"), None).await.unwrap();
        assert!(info.has_key);
        assert_eq!(info.source, SettingSource::Settings);
        assert!(!serde_json::to_string(&info).unwrap().contains("sk-speech-secret"));
        let raw: serde_json::Value =
            sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = 'speech'")
                .fetch_one(&state.pool)
                .await
                .unwrap();
        assert!(!raw.to_string().contains("sk-speech-secret"), "{raw}");
        assert_eq!(read_speech(&state.pool).await.unwrap().1.as_deref(), Some("sk-speech-secret"));
        cctui_server_kernel::outbound::upstream_url_permitted(url).unwrap();
        let hosts = read_upstream_hosts(&state.pool).await.unwrap();
        assert!(hosts.managed.contains(&"speech-router.speech-probe.svc:8000".to_owned()));

        let Json(info) =
            put(SpeechConfig { tts_voice: "bf_emma".into(), ..config.clone() }, None, None)
                .await
                .unwrap();
        assert!(info.has_key);
        assert_eq!(info.config.tts_voice, "bf_emma");

        let Json(info) = put(config.clone(), None, Some(true)).await.unwrap();
        assert!(!info.has_key);
        assert_eq!(read_speech(&state.pool).await.unwrap().1, None);

        let bad = put(SpeechConfig { base_url: String::new(), ..config }, None, None).await;
        assert_eq!(bad.unwrap_err().status(), StatusCode::BAD_REQUEST);

        let Json(info) = put(SpeechConfig::default(), None, Some(true)).await.unwrap();
        assert_eq!(info.source, SettingSource::Default);
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(url).is_err());
    }

    fn speech_put(
        state: &AppState,
        ctx: AuthContext,
        config: SpeechConfig,
        revision: Option<String>,
        api_key: Option<&str>,
    ) -> impl Future<Output = Result<Json<SpeechSettingsInfo>, AppError>> {
        update_speech(
            State(state.clone()),
            Extension(ctx),
            Json(SpeechSettingsRequest {
                config,
                revision,
                api_key: api_key.map(Into::into),
                clear_key: None,
            }),
        )
    }

    fn enabled_speech() -> SpeechConfig {
        SpeechConfig {
            enabled: true,
            base_url: "http://speech-router.stale-probe.svc:8000/v1".into(),
            ..SpeechConfig::default()
        }
    }

    async fn clear_speech(pool: &sqlx::PgPool) {
        sqlx::query("DELETE FROM instance_settings WHERE key = $1")
            .bind(SPEECH_KEY)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_speech_save_from_a_stale_tab_is_refused_and_overwrites_nothing() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) =
            state("a_speech_save_from_a_stale_tab_is_refused_and_overwrites_nothing").await
        else {
            return;
        };
        cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
        clear_speech(&state.pool).await;
        let admin_ctx = || ctx(&[Scope::Admin]);
        let load = || get_speech(State(state.clone()), Extension(admin_ctx()));
        let put = |config: SpeechConfig, revision: &str| {
            speech_put(&state, admin_ctx(), config, Some(revision.to_owned()), None)
        };

        let Json(empty) = load().await.unwrap();
        assert_eq!(empty.revision, "");
        let Json(first) = put(enabled_speech(), "").await.unwrap();
        assert_ne!(first.revision, "");
        let again = put(enabled_speech(), "").await;
        assert_eq!(again.unwrap_err().status(), StatusCode::CONFLICT, "a row appeared since");

        let Json(first_tab) = load().await.unwrap();
        let Json(second_tab) = load().await.unwrap();
        assert_eq!(first_tab.revision, second_tab.revision);
        let newer = SpeechConfig { tts_voice: "bf_emma".into(), ..enabled_speech() };
        let Json(saved) = put(newer, &first_tab.revision).await.unwrap();
        assert_ne!(saved.revision, second_tab.revision);

        let blank = SpeechConfig { stt_model: String::new(), ..second_tab.config.clone() };
        let refused = put(blank, &second_tab.revision).await;
        assert_eq!(refused.unwrap_err().status(), StatusCode::CONFLICT);
        let Json(kept) = load().await.unwrap();
        assert_eq!(kept.config.stt_model, "parakeet");
        assert_eq!(kept.config.tts_voice, "bf_emma");
        assert_eq!(kept.revision, saved.revision);

        let Json(reset) = put(SpeechConfig::default(), &kept.revision).await.unwrap();
        assert_eq!((reset.source, reset.revision.as_str()), (SettingSource::Default, ""));
        let stale_delete = put(SpeechConfig::default(), &saved.revision).await;
        assert_eq!(stale_delete.unwrap_err().status(), StatusCode::CONFLICT);

        clear_speech(&state.pool).await;
        refresh_upstream_allowlist(&state.pool).await;
    }

    #[tokio::test]
    async fn a_speech_save_records_who_changed_which_fields_without_key_material() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) =
            state("a_speech_save_records_who_changed_which_fields_without_key_material").await
        else {
            return;
        };
        cctui_server_kernel::crypto::install_vault_key(vec![7u8; 32]);
        clear_speech(&state.pool).await;
        let who = ctx(&[Scope::Admin]);
        let actor = format!("user:{}", who.user_id);
        let audit = || {
            sqlx::query_as::<_, (Option<Uuid>, String, serde_json::Value)>(
                "SELECT user_id, summary, detail FROM events \
                 WHERE kind = 'settings.updated' AND actor = $1 ORDER BY id",
            )
            .bind(actor.clone())
            .fetch_all(&state.pool)
        };

        let Json(_) =
            speech_put(&state, who.clone(), enabled_speech(), None, Some("sk-audit-secret"))
                .await
                .unwrap();
        let blank = SpeechConfig { stt_model: String::new(), ..enabled_speech() };
        let Json(_) = speech_put(&state, who.clone(), blank.clone(), None, None).await.unwrap();
        let Json(_) = speech_put(&state, who.clone(), blank, None, None).await.unwrap();

        let rows = audit().await.unwrap();
        assert_eq!(rows.len(), 2, "an unchanged save records nothing: {rows:?}");
        let (user_id, summary, detail) = &rows[1];
        assert_eq!(*user_id, None, "no user: only admins read it");
        assert_eq!(detail["setting"], "speech");
        assert_eq!(detail["changed"], serde_json::json!(["stt_model"]));
        assert_eq!(detail["from"]["stt_model"], "parakeet");
        assert_eq!(detail["to"]["stt_model"], "");
        assert_eq!(summary, "speech settings changed: stt_model");
        let first = &rows[0].2;
        let changed = first["changed"].as_array().unwrap();
        assert!(changed.contains(&serde_json::json!("api_key")), "{first}");
        assert!(changed.contains(&serde_json::json!("base_url")), "{first}");
        let raw = format!("{rows:?}");
        assert!(!raw.contains("sk-audit-secret") && !raw.contains("encrypted_key"), "{raw}");

        clear_speech(&state.pool).await;
        refresh_upstream_allowlist(&state.pool).await;
    }

    #[test]
    fn a_speech_row_that_does_not_parse_reads_as_unset() {
        assert_eq!(parse_speech(serde_json::json!({ "enabled": "yes" })), None);
        assert_eq!(parse_speech(serde_json::json!([1])), None);
        let ok = parse_speech(serde_json::json!({ "enabled": true })).unwrap();
        assert!(ok.config.enabled);
        let info = speech_info(Some(&(None, "rev".to_owned())));
        assert_eq!((info.source, info.revision.as_str()), (SettingSource::Default, "rev"));
        assert_eq!(info.config, SpeechConfig::default());
    }

    #[test]
    fn the_speech_audit_names_the_key_but_never_carries_it() {
        let prev = StoredSpeech { config: enabled_speech(), encrypted_key: Some("enc-a".into()) };
        let next = StoredSpeech {
            config: SpeechConfig { tts_model: String::new(), ..enabled_speech() },
            encrypted_key: Some("enc-b".into()),
        };
        let detail = speech_change_detail(Some(&prev), &next).unwrap();
        assert_eq!(detail["changed"], serde_json::json!(["tts_model", "api_key"]));
        assert!(!detail.to_string().contains("enc-"), "{detail}");
        assert_eq!(speech_change_detail(Some(&prev), &prev), None);
    }

    static UPSTREAM_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    type SpeechBodies = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

    /// A speech router serving `kokoro` and `phonon-en`, each with its own voices.
    async fn two_model_router() -> (String, SpeechBodies) {
        use axum::extract::Query;
        use axum::routing::{get, post};
        use std::collections::HashMap;

        let bodies = SpeechBodies::default();
        let seen = bodies.clone();
        let app = axum::Router::new()
            .route(
                "/v1/models",
                get(|| async {
                    Json(serde_json::json!({ "data": [
                        { "id": "kokoro", "owned_by": "tts" },
                        { "id": "phonon-en", "owned_by": "tts" }
                    ] }))
                }),
            )
            .route(
                "/v1/audio/voices",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let voices = match q.get("model").map(String::as_str) {
                        Some("phonon-en") => serde_json::json!(["harper", "ryan"]),
                        _ => serde_json::json!(["af_heart", "bf_emma"]),
                    };
                    Json(serde_json::json!({ "voices": voices }))
                }),
            )
            .route(
                "/v1/audio/speech",
                post(move |Json(b): Json<serde_json::Value>| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(b);
                        vec![1u8, 2, 3]
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/v1"), bodies)
    }

    fn tts(base_url: &str, model: &str, voice: &str) -> SpeechConfig {
        SpeechConfig {
            enabled: true,
            base_url: base_url.into(),
            tts_model: model.into(),
            tts_voice: voice.into(),
            ..SpeechConfig::default()
        }
    }

    #[tokio::test]
    async fn speech_voices_follow_the_tts_model() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) = state("speech_voices_follow_the_tts_model").await else {
            return;
        };
        clear_speech(&state.pool).await;
        let (url, _) = two_model_router().await;
        let admin = || ctx(&[Scope::Admin]);
        let put = |config| speech_put(&state, admin(), config, None, None);

        let Json(saved) = put(tts(&url, "phonon-en", "harper")).await.unwrap();
        assert_eq!(saved.config.tts_voice, "harper");
        let refused = put(tts(&url, "phonon-en", "af_heart")).await.unwrap_err();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(
            refused.to_string().contains("tts_voice af_heart is not a voice of phonon-en"),
            "{refused}"
        );
        let Json(saved) = put(tts(&url, "phonon-en", "ryan")).await.unwrap();
        assert_eq!(saved.config.tts_voice, "ryan");

        let catalog = |tts_model: Option<&str>| {
            speech_catalog(
                State(state.clone()),
                Extension(admin()),
                axum::extract::Query(SpeechCatalogQuery { tts_model: tts_model.map(Into::into) }),
            )
        };
        assert_eq!(catalog(None).await.unwrap().0.voices, ["harper", "ryan"]);
        assert_eq!(catalog(Some("kokoro")).await.unwrap().0.voices, ["af_heart", "bf_emma"]);
        let Json(listed) =
            cctui_server_voice::routes::voices(State(state.clone()), Extension(admin()))
                .await
                .unwrap();
        assert_eq!(listed.voices, ["harper", "ryan"]);

        clear_speech(&state.pool).await;
        refresh_upstream_allowlist(&state.pool).await;
    }

    #[tokio::test]
    async fn read_aloud_sends_no_speed_and_swaps_a_voice_the_model_lacks() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) =
            state("read_aloud_sends_no_speed_and_swaps_a_voice_the_model_lacks").await
        else {
            return;
        };
        clear_speech(&state.pool).await;
        let (url, bodies) = two_model_router().await;
        let Json(saved) =
            speech_put(&state, ctx(&[Scope::Admin]), tts(&url, "phonon-en", "harper"), None, None)
                .await
                .unwrap();
        assert_eq!(saved.config.tts_model, "phonon-en");
        let req: cctui_server_voice::routes::VoiceSpeakRequest = serde_json::from_value(
            serde_json::json!({ "text": "Hello there.", "voice": "af_heart", "speed": 1.5 }),
        )
        .unwrap();
        let res =
            cctui_server_voice::routes::speak(State(state.clone()), Extension(ctx(&[])), Json(req))
                .await
                .unwrap();
        let audio = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&audio[..], [1, 2, 3]);
        assert_eq!(
            bodies.lock().unwrap().as_slice(),
            [serde_json::json!({
                "model": "phonon-en",
                "input": "Hello there.",
                "voice": "harper",
                "response_format": "opus"
            })]
        );

        clear_speech(&state.pool).await;
        refresh_upstream_allowlist(&state.pool).await;
    }

    #[tokio::test]
    async fn upgrade_seeds_existing_upstreams_into_the_allowlist() {
        let _serial = UPSTREAM_TESTS.lock().await;
        let Some(state) = state("upgrade_seeds_existing_upstreams_into_the_allowlist").await else {
            return;
        };
        let pool = &state.pool;
        sqlx::query("DELETE FROM instance_settings WHERE key = $1")
            .bind(UPSTREAM_KEY)
            .execute(pool)
            .await
            .unwrap();
        let (user, account) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(format!("seed-{user}"))
            .bind(format!("seed-{user}-hash"))
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, 'seed')")
            .bind(account)
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO account_providers (user_id, account_id, provider, base_url, auth_scheme) \
             VALUES ($1, $2, 'anthropic', 'http://10.9.8.7:4000/v1', 'api_key')",
        )
        .bind(user)
        .bind(account)
        .execute(pool)
        .await
        .unwrap();
        let old = "http://10.9.8.7:4000/v1/messages";
        let new = "http://10.9.8.6:4000/v1";
        refresh_upstream_allowlist(pool).await;
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(old).is_err());

        sqlx::raw_sql(include_str!("../../../../migrations/140_seed_upstream_allowlist.up.sql"))
            .execute(pool)
            .await
            .unwrap();
        refresh_upstream_allowlist(pool).await;
        let info = read_upstream_hosts(pool).await.unwrap();
        assert_eq!(info.source, SettingSource::Settings);
        assert!(info.hosts.contains(&"10.9.8.7:4000".to_owned()), "{:?}", info.hosts);
        cctui_server_kernel::outbound::upstream_url_permitted(old).unwrap();
        cctui_server_accounts::routes::accounts::check_base_url("http://10.9.8.7:4000/v1")
            .await
            .unwrap();
        assert!(cctui_server_kernel::outbound::upstream_url_permitted(new).is_err());
        assert!(cctui_server_accounts::routes::accounts::check_base_url(new).await.is_err());

        sqlx::query("DELETE FROM users WHERE id = $1").bind(user).execute(pool).await.unwrap();
        sqlx::query("DELETE FROM instance_settings WHERE key = $1")
            .bind(UPSTREAM_KEY)
            .execute(pool)
            .await
            .unwrap();
        refresh_upstream_allowlist(pool).await;
    }

    async fn state(tag: &str) -> Option<AppState> {
        let url = crate::routes::gateway::test_db_url(tag)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        Some(AppState::for_test(pool))
    }

    #[tokio::test]
    async fn event_retention_is_admin_only_and_bounded() {
        let Some(state) = state("event_retention_is_admin_only_and_bounded").await else {
            return;
        };
        let denied =
            get_event_retention(State(state.clone()), Extension(ctx(&[Scope::Read]))).await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        let denied = update_event_retention(
            State(state.clone()),
            Extension(ctx(&[Scope::Read])),
            Json(EventRetentionRequest { days: Some(1) }),
        )
        .await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        let bad = update_event_retention(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(EventRetentionRequest { days: Some(MAX_RETENTION_DAYS + 1) }),
        )
        .await;
        assert_eq!(bad.unwrap_err().status(), StatusCode::BAD_REQUEST);
        let Json(info) = get_event_retention(State(state.clone()), Extension(ctx(&[Scope::Admin])))
            .await
            .unwrap();
        assert_eq!(info.default_days, u32::try_from(DEFAULT_RETENTION_DAYS).unwrap());
    }

    #[tokio::test]
    async fn spawn_defaults_round_trip_and_apply_without_restart() {
        let Some(mut state) = state("spawn_defaults_round_trip_and_apply_without_restart").await
        else {
            return;
        };
        state.config.spawn_max_depth = Some(2);
        sqlx::query("DELETE FROM instance_settings WHERE key = $1")
            .bind(SPAWN_KEY)
            .execute(&state.pool)
            .await
            .unwrap();

        let denied = get_spawn_defaults(State(state.clone()), Extension(ctx(&[]))).await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);
        let denied = update_spawn_defaults(
            State(state.clone()),
            Extension(ctx(&[])),
            Json(SpawnDefaults { max_children: Some(3), ..Default::default() }),
        )
        .await;
        assert_eq!(denied.unwrap_err().status(), StatusCode::FORBIDDEN);

        let cap = spawn_default_capability(&state).await;
        assert_eq!(cap.max_children, None, "no child-count cap unless one is set");
        assert_eq!(cap.max_tree_budget_usd, None, "no tree budget unless one is set");
        assert_eq!(cap.max_budget_usd, None, "no per-child budget unless one is set");
        assert_eq!(cap.max_depth, Some(2));

        let Json(info) = update_spawn_defaults(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(SpawnDefaults {
                max_children: Some(3),
                max_depth: Some(4),
                max_tree_budget_usd: Some(9.5),
            }),
        )
        .await
        .unwrap();
        assert_eq!(info.sources.max_depth, SettingSource::Settings);
        let cap = spawn_default_capability(&state).await;
        assert_eq!(
            (cap.max_children, cap.max_depth, cap.max_tree_budget_usd),
            (Some(3), Some(4), Some(9.5))
        );

        let bad = update_spawn_defaults(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(SpawnDefaults { max_depth: Some(0), ..Default::default() }),
        )
        .await;
        assert_eq!(bad.unwrap_err().status(), StatusCode::BAD_REQUEST);

        let Json(info) = update_spawn_defaults(
            State(state.clone()),
            Extension(ctx(&[Scope::Admin])),
            Json(SpawnDefaults::default()),
        )
        .await
        .unwrap();
        assert_eq!(info.sources.max_depth, SettingSource::Env);
        assert_eq!(info.effective.max_depth, Some(2));
        assert_eq!(info.sources.max_children, SettingSource::Default);
    }
}
