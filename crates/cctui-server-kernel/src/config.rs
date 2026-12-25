use std::collections::HashMap;
use std::env;

use cctui_proto::features::{Feature, FeatureFile, FeatureSet, Resolution};
use cctui_secrets::{Secret, SecretRegistry};

/// One external dispatcher registration, parsed from `CCTUI_HTTP_DISPATCHERS`
/// (a JSON array of these). `token`, when set, is sent as a bearer secret.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct HttpDispatcherConfig {
    pub id: String,
    pub url: String,
    /// As configured: a literal or a secret ref.
    #[serde(default)]
    pub token: Option<String>,
    /// `token` resolved and tracked for reloads.
    #[serde(skip)]
    pub bearer: Option<Secret>,
}

/// Env vars that may hold a secret ref instead of the value; every one
/// follows a rotation.
pub const SECRET_ENV: [&str; 7] = [
    "DATABASE_URL",
    "CCTUI_GITHUB_TOKEN",
    "GH_TOKEN",
    "CCTUI_NTFY_TOKEN",
    "CCTUI_CLAUDE_LITELLM_TOKEN",
    "CCTUI_EMOJI_TOKEN",
    "CCTUI_SMTP_URL",
];

const DEFAULT_EXTERNAL_URL: &str = "http://localhost:8700";

pub const DEFAULT_UPLOAD_BODY_LIMIT: u64 = 24 * 1024 * 1024;
pub const UPLOAD_BODY_LIMIT_ENV: &str = "CCTUI_UPLOAD_BODY_LIMIT";

/// The router's ceiling for the two multipart upload routes.
///
/// Baked in when the router is built: changing it needs a restart. Resolved once
/// so the value the routes enforce is the same one the settings page reports.
pub fn upload_body_limit() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| parse_upload_body_limit(env::var(UPLOAD_BODY_LIMIT_ENV).ok().as_deref()))
}

fn parse_upload_body_limit(raw: Option<&str>) -> u64 {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_UPLOAD_BODY_LIMIT;
    };
    match raw.parse::<u64>() {
        Ok(v) if v > 0 => v,
        _ => {
            tracing::warn!(
                "{UPLOAD_BODY_LIMIT_ENV} must be a positive byte count, got `{raw}`; \
                 using {DEFAULT_UPLOAD_BODY_LIMIT}"
            );
            DEFAULT_UPLOAD_BODY_LIMIT
        }
    }
}

/// Parse `CCTUI_DISPATCHERS` (a JSON array of `{ "kind":..,.. }`)
/// into the http registrations the server still honors. Only `kind:"http"`
/// entries are kept; any other kind (the retired in-process `kube`/`docker`
/// dispatchers) is skipped with a warning rather than failing the
/// parse — prod still ships a stale `kind:"kube"` entry, and a hard error here
/// would crash-loop it. Returns `[]` on malformed input.
fn parse_dispatchers(raw: &str) -> Vec<HttpDispatcherConfig> {
    let entries: Vec<serde_json::Value> = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("CCTUI_DISPATCHERS is not a JSON array, ignoring: {e}");
            return Vec::new();
        }
    };
    entries
        .into_iter()
        .filter_map(|v| {
            let kind = v.get("kind").and_then(|k| k.as_str()).unwrap_or("http");
            if kind != "http" {
                let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("?");
                tracing::warn!(id, kind, "CCTUI_DISPATCHERS entry skipped: in-process kube/docker dispatchers are unsupported; use an enrolled dispatcher");
                return None;
            }
            match serde_json::from_value::<HttpDispatcherConfig>(v) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!("CCTUI_DISPATCHERS http entry skipped (bad shape): {e}");
                    None
                }
            }
        })
        .collect()
}

/// One operator-declared, self-hosted Claude model.
///
/// Parsed from `CCTUI_CLAUDE_LITELLM_MODELS` (a JSON array of these). `model` is the code
/// passed to `claude --model` (and the name a litellm endpoint routes on);
/// `label` is the free-form display name shown in the spawn picker.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LiteLlmModel {
    pub model: String,
    pub label: String,
}

#[derive(Debug, Clone, Copy)]
pub struct CctuiverseConfig {
    /// `CCTUI_CCTUIVERSE=0` turns cross-instance links off entirely.
    pub enabled: bool,
    /// `CCTUI_CCTUIVERSE_ALLOW_PRIVATE=1` lets peers sit on http and private
    /// addresses, for a LAN or a dev setup.
    pub allow_private: bool,
}

impl Default for CctuiverseConfig {
    fn default() -> Self {
        Self { enabled: true, allow_private: false }
    }
}

impl CctuiverseConfig {
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            enabled: get("CCTUI_CCTUIVERSE").is_none_or(|v| v.trim() != "0"),
            allow_private: get("CCTUI_CCTUIVERSE_ALLOW_PRIVATE").is_some_and(|v| v.trim() == "1"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Resolved from `CCTUI_FEATURES_FILE`; every feature when unset.
    pub features: FeatureSet,
    /// Env seeds for the default `CctuiAgent` limits (`CCTUI_SPAWN_MAX_CHILDREN`,
    /// `CCTUI_SPAWN_MAX_DEPTH`, `CCTUI_SPAWN_MAX_TREE_BUDGET_USD`); `None` when
    /// unset. A value saved in Settings wins over these.
    pub spawn_max_children: Option<u32>,
    pub spawn_max_depth: Option<u32>,
    pub spawn_max_tree_budget_usd: Option<f64>,
    pub host: String,
    pub port: u16,
    pub database_url: String,
    pub external_url: String,
    /// `CCTUI_PREVIEW_HOST`: host pattern with `{id}` for dev-server
    /// previews (`cctui-pv-{id}.example`); unset disables previews.
    pub preview_host: Option<crate::preview_host::PreviewHost>,
    /// Browser origins allowed to make credentialed (cookie) cross-origin
    /// requests and to open the user WebSocket. Defaults to the server's own
    /// `external_url` plus the local Vite dev origins; extend via
    /// `CCTUI_ALLOWED_ORIGINS` (comma-separated). A credentialed CORS response
    /// must never use `*`, so this is an explicit list.
    pub allowed_origins: Vec<String>,
    /// `WebAuthn` relying-party id override (`CCTUI_RP_ID`). Unset — the normal
    /// case — derives it from `external_url`'s host. Set it only to scope
    /// passkeys to a parent domain of the host serving the UI.
    pub rp_id: Option<String>,
    /// `CCTUI_ANDROID_APPS` (comma-separated `package=SHA-256 fingerprint`): Android apps that
    /// may use this server's passkeys and open its links. Empty by default.
    pub android_apps: Vec<kagi::AndroidApp>,
    /// `CCTUI_PLUGINS_DIR`: folder of runtime plugins. `None` = feature off.
    pub plugins_dir: Option<std::path::PathBuf>,
    /// How long a session may sit without activity before the reaper
    /// demotes it from `Active` to `Inactive`. `CCTUI_HEARTBEAT_TIMEOUT` is
    /// accepted as an alias.
    pub inactive_after_secs: u64,
    /// How long a session may sit without a heartbeat before the reaper
    /// auto-archives it (hides it from the default list). Configured in
    /// hours via `CCTUI_SESSION_ARCHIVE_TTL_HOURS`; stored as seconds.
    /// `0` disables auto-archiving.
    pub archive_after_secs: u64,
    /// Live daemon WS connections one machine key may hold at once
    /// (`CCTUI_MAX_DAEMON_WS_CONNS`). Per replica, not cluster-wide.
    pub max_daemon_ws_conns: usize,
    /// How many proxies sit in front of this server
    /// (`CCTUI_TRUSTED_PROXY_HOPS`), which is the only way to know how much of
    /// `X-Forwarded-For` was written by someone we trust: a proxy *appends*, so
    /// with `n` trusted hops the caller is the `n`-th entry from the right and
    /// anything the client injected has been pushed further left.
    ///
    /// `0` (the default) trusts no hop and uses the connection's peer address,
    /// because a header cannot be believed without knowing who wrote it. Behind
    /// an ingress, leaving this at `0` makes every caller share one rate-limit
    /// bucket — set it to the real hop count.
    ///
    /// Set it too *high* and a caller's own forged entry starts counting as a
    /// trusted hop, which is the spoofable case this exists to prevent; too low
    /// only collapses callers into fewer buckets. When in doubt, go lower.
    pub trusted_proxy_hops: usize,
    pub cctuiverse: CctuiverseConfig,
    /// Optional GitHub PAT (read access to the releases repo). When set, the
    /// daemon-binary manifest points clients at this server's proxy endpoint
    /// and the server streams the release asset itself (so a private releases
    /// repo stays private and clients never need a token). When unset, the
    /// manifest falls back to the raw GitHub release URLs and the proxy
    /// 302-redirects there — letting selfupdate degrade gracefully (it fails
    /// for a private repo, which is the intended no-op until a token is set).
    pub github_token: Option<Secret>,
    /// External dispatcher registrations, parsed from `CCTUI_HTTP_DISPATCHERS`.
    pub http_dispatchers: Vec<HttpDispatcherConfig>,
    /// Http dispatcher registrations parsed from `CCTUI_DISPATCHERS`,
    /// filtered to `kind:"http"` only (retired the in-process variants).
    /// Merged with `http_dispatchers` at startup.
    pub dispatchers: Vec<HttpDispatcherConfig>,
    /// How long an `ephemeral` (dispatch/worker) machine may go without being
    /// seen before the reaper soft-deletes it — covers pods that die before
    /// self-deenroll. Configured in hours via
    /// `CCTUI_EPHEMERAL_MACHINE_TTL_HOURS`; stored as seconds. `0` disables the
    /// sweep. Persistent machines are never reaped.
    pub ephemeral_machine_ttl_secs: u64,
    /// ntfy access token (`CCTUI_NTFY_TOKEN`, provisioned from vault). With
    /// [`Self::ntfy_url`] it is the on/off switch for ntfy pushes.
    pub ntfy_token: Option<Secret>,
    /// ntfy topic URL to POST notifications to (`CCTUI_NTFY_URL`, a full topic
    /// URL, e.g. `https://ntfy.example.com/cctui-dispatch`). No default: when
    /// unset, push notifications stay off.
    pub ntfy_url: Option<String>,
    /// SMTP relay for the email channel (`CCTUI_SMTP_URL`, e.g.
    /// `smtps://user:pass@host:465` or `smtp://host:587?tls=required`). With
    /// [`Self::smtp_from`] it is the on/off switch for email.
    pub smtp_url: Option<Secret>,
    /// Sender mailbox for the email channel (`CCTUI_SMTP_FROM`).
    pub smtp_from: Option<String>,
    /// Base URL of a self-hosted, Anthropic-compatible endpoint (e.g. a `LiteLLM`
    /// proxy in front of Ollama) dedicated to Claude Code. When set together
    /// with `claude_litellm_models`, the listed models become selectable in the
    /// spawn picker and a session launched under one of them gets
    /// `ANTHROPIC_BASE_URL` (and the token below) injected so `claude` routes
    /// here instead of the real Anthropic API. From `CCTUI_CLAUDE_LITELLM_ENDPOINT`.
    pub claude_litellm_endpoint: Option<String>,
    /// Bearer token injected as `ANTHROPIC_AUTH_TOKEN` for the custom endpoint
    /// (`CCTUI_CLAUDE_LITELLM_TOKEN`). Optional: an open proxy accepts any value,
    /// so when unset we inject a dummy. Never exposed to clients.
    pub claude_litellm_token: Option<Secret>,
    /// Operator-declared self-hosted Claude models (`CCTUI_CLAUDE_LITELLM_MODELS`,
    /// JSON array of `{model,label}`). Only surfaced to clients when
    /// `claude_litellm_endpoint` is also set — see [`Config::claude_litellm_visible_models`].
    pub claude_litellm_models: Vec<LiteLlmModel>,
    /// Small-model endpoint used to pick the emoji that prefixes a session
    /// name when a user enables `sessionEmojiPrefix`. OpenAI-compatible
    /// (`POST <endpoint>/chat/completions`) so a `LiteLLM`, Ollama or any
    /// OpenAI-shaped proxy serves it as-is. Unset leaves the feature on its
    /// deterministic keyword table.
    pub emoji_endpoint: Option<String>,
    /// Model id asked for the emoji. Required alongside the endpoint: together
    /// they gate the model path.
    pub emoji_model: Option<String>,
    /// Optional bearer for [`Self::emoji_endpoint`].
    pub emoji_token: Option<Secret>,
}

/// A daemon holds one connection; the rest is headroom for the overlap of a
/// self-update re-exec and for a half-open socket liveness has not reaped yet.
const DEFAULT_MAX_DAEMON_WS_CONNS: usize = 4;

fn daemon_ws_cap(raw: Option<String>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_DAEMON_WS_CONNS)
}

/// Unparseable or unset means "trust no hop": believing a header without
/// knowing who wrote it is what makes a throttle spoofable.
fn trusted_hops(raw: Option<String>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(0)
}

fn secs_from_hours(raw: Option<String>, default_hours: u64) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(default_hours) * 60 * 60
}

fn add_origin(out: &mut Vec<String>, origin: &str) {
    let origin = origin.trim().trim_end_matches('/');
    if !origin.is_empty() && !out.iter().any(|e| e == origin) {
        out.push(origin.to_owned());
    }
}

/// Build the allowed-origin list: the server's own public URL and the local
/// Vite dev origins are always present so existing deploys keep working, then
/// any comma-separated `CCTUI_ALLOWED_ORIGINS` entries are added.
fn parse_allowed_origins(raw: Option<&str>, external_url: &str) -> Vec<String> {
    let mut out = Vec::new();
    add_origin(&mut out, external_url);
    add_origin(&mut out, "http://localhost:5173");
    add_origin(&mut out, "http://127.0.0.1:5173");
    if let Some(raw) = raw {
        for entry in raw.split(',') {
            add_origin(&mut out, entry);
        }
    }
    out
}

/// `CCTUI_SPAWN_MAX_CHILDREN`, `CCTUI_SPAWN_MAX_DEPTH` (whole numbers) and
/// `CCTUI_SPAWN_MAX_TREE_BUDGET_USD`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn spawn_limits(
    set: &impl Fn(&str) -> Option<String>,
    errors: &mut Vec<String>,
) -> (Option<u32>, Option<u32>, Option<f64>) {
    let mut num = |k: &str| -> Option<f64> {
        set(k).and_then(|s| match s.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && v >= 0.0 => Some(v),
            _ => {
                errors.push(format!("{k} must be a non-negative number, got `{s}`"));
                None
            }
        })
    };
    let children = num("CCTUI_SPAWN_MAX_CHILDREN");
    let depth = num("CCTUI_SPAWN_MAX_DEPTH");
    let budget = num("CCTUI_SPAWN_MAX_TREE_BUDGET_USD");
    let mut whole = |k: &str, v: Option<f64>| {
        if v.is_some_and(|v| v.fract() != 0.0 || v > f64::from(u32::MAX)) {
            errors.push(format!("{k} must be a whole number"));
        }
        v.map(|v| v as u32)
    };
    let children = whole("CCTUI_SPAWN_MAX_CHILDREN", children);
    let depth = whole("CCTUI_SPAWN_MAX_DEPTH", depth);
    (children, depth, budget)
}

pub const FEATURES_FILE_ENV: &str = "CCTUI_FEATURES_FILE";

/// Every feature on when no file is configured.
fn load_features(path: Option<&str>) -> Result<FeatureSet, String> {
    let Some(path) = path else { return Ok(FeatureSet::all()) };
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("{FEATURES_FILE_ENV}: cannot read `{path}`: {e}"))?;
    let resolution =
        parse_features(&text).map_err(|e| format!("{FEATURES_FILE_ENV} `{path}`: {e}"))?;
    if !resolution.forced_off.is_empty() {
        let forced: Vec<String> = resolution
            .forced_off
            .iter()
            .map(|(feature, requires)| format!("{feature} (requires {requires})"))
            .collect();
        tracing::info!("features turned off because a requirement is off: {}", forced.join(", "));
    }
    Ok(resolution.set)
}

pub fn parse_features(text: &str) -> Result<Resolution, String> {
    let file: FeatureFile = toml::from_str(text).map_err(|e| e.to_string())?;
    file.resolve().map_err(|e| e.to_string())
}

impl Config {
    /// Whether `origin` (an `Origin` header value) is in the CORS/WS allowlist.
    #[must_use]
    pub fn origin_allowed(&self, origin: &str) -> bool {
        let origin = origin.trim_end_matches('/');
        self.allowed_origins.iter().any(|o| o == origin)
    }

    /// Reads the environment, resolving secret refs through `secrets`, which
    /// keeps tracking the [`SECRET_ENV`] values and the dispatcher tokens.
    pub async fn from_env(secrets: &SecretRegistry) -> anyhow::Result<Self> {
        Self::from_secrets(secrets, |k| env::var(k).ok()).await
    }

    async fn from_secrets(
        secrets: &SecretRegistry,
        get: impl Fn(&str) -> Option<String> + Send + Sync,
    ) -> anyhow::Result<Self> {
        let tracked = secrets.register_env(&SECRET_ENV, &get).await?;
        let resolved: HashMap<String, String> =
            tracked.iter().map(|(k, v)| (k.clone(), v.get().to_string())).collect();
        let mut config = Self::from_resolved(&resolved, &get)?;
        config.track_secrets(&tracked);
        resolve_dispatcher_tokens(secrets, "CCTUI_HTTP_DISPATCHERS", &mut config.http_dispatchers)
            .await?;
        resolve_dispatcher_tokens(secrets, "CCTUI_DISPATCHERS", &mut config.dispatchers).await?;
        Ok(config)
    }

    /// Swaps each token's startup value for its tracked handle, matched by
    /// the variable it was read from.
    fn track_secrets(&mut self, tracked: &HashMap<String, Secret>) {
        for slot in [
            &mut self.github_token,
            &mut self.ntfy_token,
            &mut self.smtp_url,
            &mut self.claude_litellm_token,
            &mut self.emoji_token,
        ] {
            if let Some(handle) = slot.as_ref().and_then(|s| tracked.get(s.name())).cloned() {
                *slot = Some(handle);
            }
        }
    }

    fn from_resolved(
        secrets: &HashMap<String, String>,
        get: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        Self::from_lookup(|k| secrets.get(k).cloned().or_else(|| get(k)))
    }

    /// Build the config from `get` (an env lookup), reporting every invalid
    /// variable in one error rather than failing on the first.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let set = |k: &str| get(k).filter(|s| !s.trim().is_empty());
        let mut errors: Vec<String> = Vec::new();

        let database_url = get("DATABASE_URL").unwrap_or_else(|| {
            errors.push("DATABASE_URL must be set".into());
            String::new()
        });
        let android_apps = set("CCTUI_ANDROID_APPS")
            .map(|s| {
                kagi::parse_android_apps(&s).unwrap_or_else(|e| {
                    errors.push(format!("CCTUI_ANDROID_APPS: {e}"));
                    Vec::new()
                })
            })
            .unwrap_or_default();
        let http_dispatchers = set("CCTUI_HTTP_DISPATCHERS")
            .map(|s| {
                serde_json::from_str(&s).unwrap_or_else(|e| {
                    errors.push(format!("CCTUI_HTTP_DISPATCHERS must be a JSON array: {e}"));
                    Vec::new()
                })
            })
            .unwrap_or_default();
        let claude_litellm_models = set("CCTUI_CLAUDE_LITELLM_MODELS")
            .map(|s| {
                serde_json::from_str(&s).unwrap_or_else(|e| {
                    errors.push(format!(
                        "CCTUI_CLAUDE_LITELLM_MODELS must be a JSON array of {{model,label}}: {e}"
                    ));
                    Vec::new()
                })
            })
            .unwrap_or_default();
        let (spawn_max_children, spawn_max_depth, spawn_max_tree_budget_usd) =
            spawn_limits(&set, &mut errors);
        let features = load_features(set(FEATURES_FILE_ENV).as_deref()).unwrap_or_else(|e| {
            errors.push(e);
            FeatureSet::all()
        });
        if !errors.is_empty() {
            anyhow::bail!("invalid configuration:\n  {}", errors.join("\n  "));
        }

        let token = |k: &str| set(k).map(|v| Secret::fixed(k, &v));
        let external_url = get("CCTUI_EXTERNAL_URL").unwrap_or_else(|| DEFAULT_EXTERNAL_URL.into());
        let allowed_origins =
            parse_allowed_origins(get("CCTUI_ALLOWED_ORIGINS").as_deref(), &external_url);
        let preview_host = match get("CCTUI_PREVIEW_HOST") {
            Some(pattern) => Some(crate::preview_host::PreviewHost::parse(&pattern)?),
            None => None,
        };
        Ok(Self {
            features,
            spawn_max_children,
            spawn_max_depth,
            spawn_max_tree_budget_usd,
            host: get("CCTUI_HOST").unwrap_or_else(|| "0.0.0.0".into()),
            port: get("CCTUI_PORT").and_then(|p| p.parse().ok()).unwrap_or(8700),
            database_url,
            external_url,
            allowed_origins,
            preview_host,
            rp_id: set("CCTUI_RP_ID"),
            android_apps,
            plugins_dir: set("CCTUI_PLUGINS_DIR").map(std::path::PathBuf::from),
            inactive_after_secs: get("CCTUI_INACTIVE_AFTER")
                .or_else(|| get("CCTUI_HEARTBEAT_TIMEOUT"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(90),
            archive_after_secs: secs_from_hours(get("CCTUI_SESSION_ARCHIVE_TTL_HOURS"), 24),
            max_daemon_ws_conns: daemon_ws_cap(get("CCTUI_MAX_DAEMON_WS_CONNS")),
            trusted_proxy_hops: trusted_hops(get("CCTUI_TRUSTED_PROXY_HOPS")),
            cctuiverse: CctuiverseConfig::from_lookup(&get),
            github_token: token("CCTUI_GITHUB_TOKEN").or_else(|| token("GH_TOKEN")),
            http_dispatchers,
            dispatchers: set("CCTUI_DISPATCHERS")
                .map(|s| parse_dispatchers(&s))
                .unwrap_or_default(),
            ephemeral_machine_ttl_secs: secs_from_hours(
                get("CCTUI_EPHEMERAL_MACHINE_TTL_HOURS"),
                2,
            ),
            ntfy_token: token("CCTUI_NTFY_TOKEN"),
            ntfy_url: set("CCTUI_NTFY_URL"),
            smtp_url: token("CCTUI_SMTP_URL"),
            smtp_from: set("CCTUI_SMTP_FROM"),
            claude_litellm_endpoint: set("CCTUI_CLAUDE_LITELLM_ENDPOINT"),
            claude_litellm_token: token("CCTUI_CLAUDE_LITELLM_TOKEN"),
            emoji_endpoint: get("CCTUI_EMOJI_ENDPOINT")
                .map(|s| s.trim().trim_end_matches('/').to_owned())
                .filter(|s| !s.is_empty()),
            emoji_model: set("CCTUI_EMOJI_MODEL"),
            emoji_token: token("CCTUI_EMOJI_TOKEN"),
            claude_litellm_models,
        }
        .gated())
    }

    /// A feature that is off wins over the env switch of the same integration.
    fn gated(mut self) -> Self {
        if !self.features.contains(Feature::Previews) {
            self.preview_host = None;
        }
        if !self.features.contains(Feature::Plugins)
            && let Some(dir) = self.plugins_dir.take()
        {
            tracing::warn!(dir = %dir.display(), "CCTUI_PLUGINS_DIR is ignored: feature `plugins` is off");
        }
        if !self.features.contains(Feature::Federation) {
            self.cctuiverse.enabled = false;
        }
        if !self.features.contains(Feature::Organising) && self.emoji_endpoint.take().is_some() {
            tracing::warn!("CCTUI_EMOJI_ENDPOINT is ignored: feature `organising` is off");
        }
        self
    }

    #[must_use]
    pub fn has_external_url(&self) -> bool {
        self.external_url != DEFAULT_EXTERNAL_URL
    }

    #[must_use]
    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// The custom Claude models to surface to clients. Non-empty **only when
    /// both** the endpoint and the model list are configured — that conjunction
    /// is the feature gate. When either is missing the feature stays dark and
    /// the spawn picker shows only the native families.
    #[must_use]
    pub fn claude_litellm_visible_models(&self) -> &[LiteLlmModel] {
        if self.claude_litellm_endpoint.is_some() && !self.claude_litellm_models.is_empty() {
            &self.claude_litellm_models
        } else {
            &[]
        }
    }

    /// The configured emoji picker, or `None` when the model path is dark.
    /// Endpoint AND model together are the feature gate, mirroring
    /// [`Self::claude_litellm_visible_models`].
    pub fn emoji_picker(&self) -> Option<Picker<'_>> {
        Some(Picker {
            endpoint: self.emoji_endpoint.as_deref()?,
            model: self.emoji_model.as_deref()?,
            token: self.emoji_token.as_ref().map(Secret::get),
        })
    }

    /// `CCTUI_ADMIN_TOKENS`, comma-separated, tracked for reloads; the whole
    /// value may be a secret ref resolving to that list. `None` when unset.
    pub async fn admin_tokens(secrets: &SecretRegistry) -> anyhow::Result<Option<Secret>> {
        admin_tokens_from(secrets, env::var(ADMIN_TOKENS_ENV).ok().as_deref()).await
    }
}

pub const ADMIN_TOKENS_ENV: &str = "CCTUI_ADMIN_TOKENS";

async fn admin_tokens_from(
    secrets: &SecretRegistry,
    raw: Option<&str>,
) -> anyhow::Result<Option<Secret>> {
    let Some(raw) = raw else { return Ok(None) };
    Ok(Some(secrets.register(ADMIN_TOKENS_ENV, raw).await?))
}

/// Each dispatcher's `token` may be a secret ref, tracked for reloads. Errors
/// name the variable and the dispatcher id, never the token.
async fn resolve_dispatcher_tokens(
    secrets: &SecretRegistry,
    var: &str,
    dispatchers: &mut [HttpDispatcherConfig],
) -> anyhow::Result<()> {
    for d in dispatchers {
        if let Some(token) = &d.token {
            d.bearer = Some(secrets.register(&format!("{var}[{}].token", d.id), token).await?);
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
impl Config {
    /// Minimal `Config` for tests that only exercise the origin allowlist.
    #[must_use]
    pub fn for_test(allowed_origins: Vec<String>) -> Self {
        Self {
            features: FeatureSet::all(),
            spawn_max_children: None,
            spawn_max_depth: None,
            spawn_max_tree_budget_usd: None,
            host: "0.0.0.0".into(),
            port: 8700,
            database_url: String::new(),
            external_url: String::new(),
            allowed_origins,
            preview_host: None,
            rp_id: None,
            android_apps: Vec::new(),
            plugins_dir: None,
            inactive_after_secs: 0,
            archive_after_secs: 0,
            max_daemon_ws_conns: DEFAULT_MAX_DAEMON_WS_CONNS,
            trusted_proxy_hops: 0,
            cctuiverse: CctuiverseConfig::default(),
            github_token: None,
            http_dispatchers: vec![],
            dispatchers: vec![],
            ephemeral_machine_ttl_secs: 0,
            ntfy_token: None,
            ntfy_url: None,
            smtp_url: None,
            smtp_from: None,
            claude_litellm_endpoint: None,
            claude_litellm_token: None,
            claude_litellm_models: vec![],
            emoji_endpoint: None,
            emoji_model: None,
            emoji_token: None,
        }
    }
}

/// A resolver serving one value for a ref of every kind, so tests exercise the
/// config wiring; the engines themselves are tested in `cctui-secrets`.
#[cfg(any(test, feature = "test-support"))]
pub mod test_refs {
    use std::sync::{Arc, Mutex};

    use cctui_secrets::{Credential, RefResolver, SecretError, SecretRef, SecretRegistry};

    pub const KIND_REFS: [&str; 4] = [
        "file:/run/secrets/value",
        "k8s:dev/cctui#value",
        "bao:kv/data/cctui#value",
        "aws-sm:cctui/value",
    ];

    /// `None` fails every ref as a backend error.
    pub struct RefMap(Mutex<Option<String>>);

    impl RefMap {
        pub fn set(&self, value: Option<&str>) {
            *self.0.lock().unwrap() = value.map(str::to_owned);
        }
    }

    #[async_trait::async_trait]
    impl RefResolver for RefMap {
        async fn resolve(&self, r: &SecretRef) -> Result<Credential, SecretError> {
            let shown = r.to_string();
            if !KIND_REFS.iter().any(|k| SecretRef::parse(k).unwrap().to_string() == shown) {
                return Err(SecretError::NotFound { what: r.to_string() });
            }
            let value = self.0.lock().unwrap().clone();
            value
                .map(Credential::new)
                .ok_or_else(|| SecretError::Backend(anyhow::anyhow!("{r}: backend down")))
        }
    }

    #[must_use]
    pub fn map_registry(value: &str) -> (Arc<RefMap>, SecretRegistry) {
        let map = Arc::new(RefMap(Mutex::new(Some(value.to_owned()))));
        let registry = SecretRegistry::new(map.clone()).with_ttl_lookup(Arc::new(|_: &str| None));
        (map, registry)
    }
}

/// A configured small-model emoji picker (see `Config::emoji_picker`).
#[derive(Clone)]
pub struct Picker<'a> {
    pub endpoint: &'a str,
    pub model: &'a str,
    pub token: Option<std::sync::Arc<str>>,
}

/// A present `Origin` must be in the allowlist; an absent one is a non-browser
/// client (TUI/daemon) and is allowed. An unparseable `Origin` is rejected.
pub fn origin_permitted(config: &Config, headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::ORIGIN)
        .is_none_or(|value| value.to_str().is_ok_and(|o| config.origin_allowed(o)))
}

const DEFAULT_REPO: &str = "DorskFR/cctui";

#[must_use]
pub fn repo() -> String {
    std::env::var("CCTUI_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_body_limit_falls_back_on_anything_unusable() {
        assert_eq!(parse_upload_body_limit(Some(" 33554432 ")), 33_554_432);
        for raw in [None, Some(""), Some("  "), Some("0"), Some("-1"), Some("lots")] {
            assert_eq!(parse_upload_body_limit(raw), DEFAULT_UPLOAD_BODY_LIMIT, "{raw:?}");
        }
    }

    #[test]
    fn allowed_origins_default_to_same_origin_plus_dev() {
        let origins = parse_allowed_origins(None, "https://cctui.example.com/");
        assert_eq!(
            origins,
            vec![
                "https://cctui.example.com".to_owned(),
                "http://localhost:5173".to_owned(),
                "http://127.0.0.1:5173".to_owned(),
            ]
        );
    }

    #[test]
    fn allowed_origins_appends_and_dedups_env_entries() {
        let origins = parse_allowed_origins(
            Some("https://extra.example.com/, http://localhost:5173 ,"),
            "https://cctui.example.com",
        );
        assert_eq!(
            origins,
            vec![
                "https://cctui.example.com".to_owned(),
                "http://localhost:5173".to_owned(),
                "http://127.0.0.1:5173".to_owned(),
                "https://extra.example.com".to_owned(),
            ]
        );
    }

    #[test]
    fn origin_allowed_matches_ignoring_trailing_slash() {
        let cfg = Config::for_test(vec!["https://cctui.example.com".to_owned()]);
        assert!(cfg.origin_allowed("https://cctui.example.com"));
        assert!(cfg.origin_allowed("https://cctui.example.com/"));
        assert!(!cfg.origin_allowed("https://evil.example.com"));
    }

    /// the in-process `kube`/`docker` dispatchers are gone, but prod
    /// still ships a stale `kind:"kube"` entry in `CCTUI_DISPATCHERS`. The parse
    /// must skip non-http kinds without panicking and keep the `http`
    /// escape-hatch entries.
    #[test]
    fn cctui_dispatchers_skips_kube_docker_keeps_http() {
        let raw = r#"[
            {"kind":"kube","id":"claude-worker","namespace":"ai","source_cronjob":"claude-worker-base","cctui_url":"http://x:8700"},
            {"kind":"docker","id":"docker-worker","image":"worker:latest"},
            {"kind":"http","id":"ext","url":"http://x:9000"}
        ]"#;
        let parsed = parse_dispatchers(raw);
        assert_eq!(parsed.len(), 1, "only the http entry survives");
        assert_eq!(parsed[0].id, "ext");
        assert_eq!(parsed[0].url, "http://x:9000");
    }

    /// A `CCTUI_DISPATCHERS` entry with no `kind` defaults to http (back-compat
    /// with plain `{id,url}` shapes); malformed JSON yields an empty list rather
    /// than a panic.
    #[test]
    fn cctui_dispatchers_defaults_kind_http_and_tolerates_garbage() {
        assert_eq!(parse_dispatchers(r#"[{"id":"a","url":"http://y"}]"#).len(), 1);
        assert!(parse_dispatchers("not json").is_empty());
    }

    /// `CCTUI_CLAUDE_LITELLM_MODELS` is a JSON array of `{model,label}`; the
    /// label is free-form (spaces, parens) so JSON — not a delimited string —
    /// is the format. Assert it parses.
    #[test]
    fn claude_litellm_models_parse() {
        let raw = r#"[{"model":"qwen3-coder","label":"Qwen3-Coder (local)"}]"#;
        let parsed: Vec<LiteLlmModel> = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].model, "qwen3-coder");
        assert_eq!(parsed[0].label, "Qwen3-Coder (local)");
    }

    /// The shim is gated on BOTH the endpoint and the model list: with
    /// only one set, nothing is surfaced (`claude_litellm_visible_models` empty),
    /// so the back-compat shim is a no-op.
    #[test]
    fn claude_litellm_gating() {
        let base = Config {
            features: FeatureSet::all(),
            spawn_max_children: None,
            spawn_max_depth: None,
            spawn_max_tree_budget_usd: None,
            host: "0.0.0.0".into(),
            port: 8700,
            database_url: String::new(),
            external_url: String::new(),
            allowed_origins: vec![],
            preview_host: None,
            rp_id: None,
            android_apps: Vec::new(),
            plugins_dir: None,
            inactive_after_secs: 0,
            archive_after_secs: 0,
            max_daemon_ws_conns: DEFAULT_MAX_DAEMON_WS_CONNS,
            trusted_proxy_hops: 0,
            cctuiverse: CctuiverseConfig::default(),
            github_token: None,
            http_dispatchers: vec![],
            dispatchers: vec![],
            ephemeral_machine_ttl_secs: 0,
            ntfy_token: None,
            ntfy_url: None,
            smtp_url: None,
            smtp_from: None,
            claude_litellm_endpoint: None,
            claude_litellm_token: None,
            claude_litellm_models: vec![LiteLlmModel {
                model: "qwen3-coder".into(),
                label: "Qwen3-Coder".into(),
            }],
            emoji_endpoint: None,
            emoji_model: None,
            emoji_token: None,
        };

        // Models set but endpoint missing → dark.
        assert!(base.claude_litellm_visible_models().is_empty());

        // Both set → surfaced (the shim then synthesizes managed accounts).
        let cfg = Config {
            claude_litellm_endpoint: Some("https://litellm.example/".into()),
            claude_litellm_token: Some(Secret::fixed("CCTUI_CLAUDE_LITELLM_TOKEN", "tok")),
            ..base
        };
        assert_eq!(cfg.claude_litellm_visible_models().len(), 1);
    }

    fn file_registry() -> cctui_secrets::SecretRegistry {
        let resolver: std::sync::Arc<dyn cctui_secrets::RefResolver> =
            std::sync::Arc::new(cctui_secrets::Engines::new());
        cctui_secrets::SecretRegistry::new(resolver)
            .with_ttl_lookup(std::sync::Arc::new(|_: &str| None))
    }

    #[tokio::test]
    async fn secret_env_refs_resolve_and_literal_urls_pass_through() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("ntfy");
        std::fs::write(&token, "ntfy-tok\n").unwrap();
        let token_ref = format!("file:{}", token.display());
        let env = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://user:pw@host/db".to_owned()),
            "CCTUI_NTFY_TOKEN" => Some(token_ref.clone()),
            "CCTUI_EMOJI_TOKEN" => Some("tok:with:colons".to_owned()),
            _ => None,
        };
        let cfg = Config::from_secrets(&file_registry(), env).await.unwrap();
        assert_eq!(cfg.database_url, "postgres://user:pw@host/db");
        assert_eq!(cfg.ntfy_token.as_ref().map(value).as_deref(), Some("ntfy-tok"));
        assert_eq!(cfg.emoji_token.as_ref().map(value).as_deref(), Some("tok:with:colons"));
    }

    fn value(secret: &Secret) -> String {
        secret.get().to_string()
    }

    #[tokio::test]
    async fn unresolvable_database_url_ref_names_the_var_and_ref() {
        let dir = tempfile::tempdir().unwrap();
        let missing = format!("file:{}", dir.path().join("absent").display());
        let env = |k: &str| (k == "DATABASE_URL").then(|| missing.clone());
        let msg = Config::from_secrets(&file_registry(), env).await.unwrap_err().to_string();
        assert!(msg.contains("DATABASE_URL"), "{msg}");
        assert!(msg.contains(&missing), "{msg}");
    }

    use super::test_refs::{KIND_REFS, map_registry};

    #[tokio::test]
    async fn http_dispatcher_tokens_resolve_from_every_ref_kind() {
        for reference in KIND_REFS {
            let dispatchers = format!(
                r#"[{{"id":"ext","url":"http://x:9000","token":"{reference}"}},
                    {{"id":"lit","url":"http://y:9000","token":"plain:tok"}},
                    {{"id":"none","url":"http://z:9000"}}]"#
            );
            let legacy = format!(r#"[{{"id":"d","url":"http://d","token":"{reference}"}}]"#);
            let env = |k: &str| match k {
                "DATABASE_URL" => Some("postgres://x".to_owned()),
                "CCTUI_HTTP_DISPATCHERS" => Some(dispatchers.clone()),
                "CCTUI_DISPATCHERS" => Some(legacy.clone()),
                _ => None,
            };
            let cfg = Config::from_secrets(&map_registry("dispatch-tok").1, env).await.unwrap();
            let tokens: Vec<_> =
                cfg.http_dispatchers.iter().map(|d| d.bearer.as_ref().map(value)).collect();
            let want = [Some("dispatch-tok".to_owned()), Some("plain:tok".to_owned()), None];
            assert_eq!(tokens, want, "{reference}");
            let legacy = cfg.dispatchers[0].bearer.as_ref().map(value);
            assert_eq!(legacy.as_deref(), Some("dispatch-tok"), "{reference}");
        }
    }

    #[tokio::test]
    async fn unresolvable_dispatcher_token_names_the_var_and_id_not_a_value() {
        let env = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "CCTUI_HTTP_DISPATCHERS" => Some(
                r#"[{"id":"ok","url":"http://a","token":"lit-secret-tok"},
                    {"id":"ext","url":"http://b","token":"k8s:dev/other#value"}]"#
                    .to_owned(),
            ),
            _ => None,
        };
        let msg = Config::from_secrets(&map_registry("v").1, env).await.unwrap_err().to_string();
        assert!(msg.contains("CCTUI_HTTP_DISPATCHERS[ext].token"), "{msg}");
        assert!(msg.contains("k8s:dev/other#value"), "{msg}");
        assert!(!msg.contains("lit-secret-tok"), "{msg}");
    }

    #[tokio::test]
    async fn every_secret_env_ref_is_tracked_for_reload() {
        for reference in KIND_REFS {
            let env = |k: &str| SECRET_ENV.contains(&k).then(|| reference.to_owned());
            let (_, registry) = map_registry("postgres://u:pw@db/app");
            let cfg = Config::from_secrets(&registry, env).await.unwrap();
            assert_eq!(cfg.database_url, "postgres://u:pw@db/app", "{reference}");
            let want = cctui_secrets::SecretRef::parse(reference).unwrap();
            for name in SECRET_ENV {
                let tracked = registry.get(name).unwrap_or_else(|| panic!("{name} tracked"));
                assert_eq!(tracked.reference(), Some(&want), "{name} {reference}");
            }
        }
    }

    const REF: &str = "k8s:dev/cctui#value";

    #[tokio::test]
    async fn every_config_token_reads_the_rotated_value_after_a_reload() {
        let dispatchers = format!(r#"[{{"id":"ext","url":"http://x:9000","token":"{REF}"}}]"#);
        let env = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "CCTUI_GITHUB_TOKEN"
            | "CCTUI_NTFY_TOKEN"
            | "CCTUI_SMTP_URL"
            | "CCTUI_CLAUDE_LITELLM_TOKEN"
            | "CCTUI_EMOJI_TOKEN" => Some(REF.to_owned()),
            "CCTUI_EMOJI_ENDPOINT" => Some("http://emoji".to_owned()),
            "CCTUI_EMOJI_MODEL" => Some("small".to_owned()),
            "CCTUI_HTTP_DISPATCHERS" | "CCTUI_DISPATCHERS" => Some(dispatchers.clone()),
            _ => None,
        };
        let (map, registry) = map_registry("tok-v1");
        let cfg = Config::from_secrets(&registry, env).await.unwrap();
        let sent = cfg.http_dispatchers[0].bearer.as_ref().unwrap().subscribe();
        let legacy = cfg.dispatchers[0].bearer.as_ref().unwrap().subscribe();
        assert_eq!(cfg.github_token.as_ref().map(value).as_deref(), Some("tok-v1"));

        map.set(Some("tok-v2"));
        registry.reload().await;
        for (name, token) in [
            ("github", &cfg.github_token),
            ("ntfy", &cfg.ntfy_token),
            ("smtp", &cfg.smtp_url),
            ("litellm", &cfg.claude_litellm_token),
            ("emoji", &cfg.emoji_token),
        ] {
            assert_eq!(token.as_ref().map(value).as_deref(), Some("tok-v2"), "{name}");
        }
        assert_eq!(cfg.emoji_picker().unwrap().token.as_deref(), Some("tok-v2"));
        assert_eq!(&**sent.borrow(), "tok-v2", "http dispatcher");
        assert_eq!(&**legacy.borrow(), "tok-v2", "legacy dispatcher");

        map.set(None);
        assert!(registry.reload().await.failed > 0);
        assert_eq!(cfg.ntfy_token.as_ref().map(value).as_deref(), Some("tok-v2"));
    }

    #[tokio::test]
    async fn the_gh_token_fallback_follows_a_reload_too() {
        let env = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "GH_TOKEN" => Some(REF.to_owned()),
            _ => None,
        };
        let (map, registry) = map_registry("gh-v1");
        let cfg = Config::from_secrets(&registry, env).await.unwrap();
        assert_eq!(cfg.github_token.as_ref().map(Secret::name), Some("GH_TOKEN"));
        map.set(Some("gh-v2"));
        registry.reload().await;
        assert_eq!(cfg.github_token.as_ref().map(value).as_deref(), Some("gh-v2"));
    }

    #[tokio::test]
    async fn a_reloaded_admin_tokens_ref_swaps_the_accepted_token() {
        let (map, registry) = map_registry("adm-old");
        let admin = admin_tokens_from(&registry, Some(REF)).await.unwrap().unwrap();
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let auth =
            crate::auth::AuthConfig::new(crate::auth::parse_admin_tokens(&admin.get()), pool);
        auth.follow_admin_tokens(admin.subscribe());
        assert!(auth.validate("adm-old").await.is_some());

        map.set(Some("adm-new, adm-other"));
        registry.reload().await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while auth.validate("adm-new").await.is_none() {
            assert!(tokio::time::Instant::now() < deadline, "the new admin token never took");
            tokio::task::yield_now().await;
        }
        assert!(auth.validate("adm-other").await.is_some());
        assert!(auth.validate("adm-old").await.is_none(), "the old admin token is rejected");
    }

    #[tokio::test]
    async fn unset_admin_tokens_track_nothing() {
        let (_, registry) = map_registry("v");
        assert!(admin_tokens_from(&registry, None).await.unwrap().is_none());
        assert!(registry.get(ADMIN_TOKENS_ENV).is_none());
    }

    #[test]
    fn from_lookup_reports_every_invalid_var() {
        let env = |k: &str| match k {
            "CCTUI_HTTP_DISPATCHERS" => Some("not json".to_owned()),
            "CCTUI_ANDROID_APPS" => Some("org.example.app=*".to_owned()),
            "CCTUI_CLAUDE_LITELLM_MODELS" => Some("{}".to_owned()),
            _ => None,
        };
        let msg = Config::from_lookup(env).unwrap_err().to_string();
        assert!(msg.contains("DATABASE_URL"), "{msg}");
        assert!(msg.contains("CCTUI_HTTP_DISPATCHERS"), "{msg}");
        assert!(msg.contains("CCTUI_ANDROID_APPS"), "{msg}");
        assert!(msg.contains("CCTUI_CLAUDE_LITELLM_MODELS"), "{msg}");
    }

    #[test]
    fn from_lookup_accepts_minimal_env() {
        let env = |k: &str| (k == "DATABASE_URL").then(|| "postgres://x".to_owned());
        let cfg = Config::from_lookup(env).unwrap();
        assert_eq!(cfg.database_url, "postgres://x");
        assert_eq!(cfg.port, 8700);
        assert!(cfg.http_dispatchers.is_empty());
        assert!(cfg.android_apps.is_empty());
    }

    #[test]
    fn an_external_url_counts_only_when_it_is_set() {
        let env = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "CCTUI_EXTERNAL_URL" => Some("https://cctui.example.com".to_owned()),
            _ => None,
        };
        assert!(Config::from_lookup(env).unwrap().has_external_url());
        let without = Config::from_lookup(|k| env(k).filter(|_| k == "DATABASE_URL")).unwrap();
        assert!(!without.has_external_url());
    }

    #[test]
    fn cctuiverse_is_on_and_public_only_by_default() {
        let with = |pairs: &'static [(&'static str, &'static str)]| {
            Config::from_lookup(move |k: &str| {
                if k == "DATABASE_URL" {
                    return Some("postgres://x".to_owned());
                }
                pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())
            })
            .unwrap()
        };
        let cfg = with(&[]);
        assert!(cfg.cctuiverse.enabled && !cfg.cctuiverse.allow_private);
        let cfg = with(&[("CCTUI_CCTUIVERSE", "0"), ("CCTUI_CCTUIVERSE_ALLOW_PRIVATE", "1")]);
        assert!(!cfg.cctuiverse.enabled && cfg.cctuiverse.allow_private);
        let cfg = with(&[("CCTUI_CCTUIVERSE", "1"), ("CCTUI_CCTUIVERSE_ALLOW_PRIVATE", "yes")]);
        assert!(cfg.cctuiverse.enabled && !cfg.cctuiverse.allow_private);
    }

    #[test]
    fn spawn_defaults_are_env_tunable() {
        let base = |k: &str| (k == "DATABASE_URL").then(|| "postgres://x".to_owned());
        let cfg = Config::from_lookup(base).unwrap();
        assert_eq!(cfg.spawn_max_children, None);
        assert_eq!(cfg.spawn_max_depth, None);
        assert_eq!(cfg.spawn_max_tree_budget_usd, None);

        let tuned = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "CCTUI_SPAWN_MAX_CHILDREN" => Some("4".to_owned()),
            "CCTUI_SPAWN_MAX_DEPTH" => Some("1".to_owned()),
            "CCTUI_SPAWN_MAX_TREE_BUDGET_USD" => Some("12.5".to_owned()),
            _ => None,
        };
        let cfg = Config::from_lookup(tuned).unwrap();
        assert_eq!(cfg.spawn_max_children, Some(4));
        assert_eq!(cfg.spawn_max_depth, Some(1));
        assert_eq!(cfg.spawn_max_tree_budget_usd, Some(12.5));

        let bad = |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            "CCTUI_SPAWN_MAX_CHILDREN" => Some("2.5".to_owned()),
            "CCTUI_SPAWN_MAX_TREE_BUDGET_USD" => Some("-1".to_owned()),
            _ => None,
        };
        let msg = Config::from_lookup(bad).unwrap_err().to_string();
        assert!(msg.contains("CCTUI_SPAWN_MAX_CHILDREN"), "{msg}");
        assert!(msg.contains("CCTUI_SPAWN_MAX_TREE_BUDGET_USD"), "{msg}");
    }

    fn features_file(name: &str, text: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("cctui-features-{}-{name}.toml", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn with_features(path: Option<String>, extra: &[(&str, &str)]) -> anyhow::Result<Config> {
        let extra: Vec<(String, String)> =
            extra.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        Config::from_lookup(move |k: &str| match k {
            "DATABASE_URL" => Some("postgres://x".to_owned()),
            FEATURES_FILE_ENV => path.clone(),
            _ => extra.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()),
        })
    }

    #[test]
    fn no_features_file_turns_every_feature_on() {
        assert_eq!(with_features(None, &[]).unwrap().features, FeatureSet::all());
        assert_eq!(load_features(None).unwrap(), FeatureSet::all());
    }

    #[test]
    fn an_unreadable_features_file_refuses_to_start_naming_it() {
        let msg = with_features(Some("/nonexistent/cctui-features.toml".into()), &[])
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains(FEATURES_FILE_ENV) && msg.contains("/nonexistent/cctui-features.toml"),
            "{msg}"
        );
    }

    #[test]
    fn an_invalid_features_file_refuses_to_start() {
        for (name, text, needle) in [
            ("unknown", "[features]\nteleport = false\n", "teleport"),
            ("type", "[features]\nvoice = 0\n", "invalid type"),
            ("unmet", "[features]\nmachine_spawn = false\nfiles = true\n", "machine_spawn"),
        ] {
            let path = features_file(name, text);
            let msg = with_features(Some(path.clone()), &[]).unwrap_err().to_string();
            let _ = std::fs::remove_file(&path);
            assert!(msg.contains(needle), "{name}: {msg}");
        }
    }

    #[test]
    fn an_off_feature_wins_over_its_env_switch() {
        let path = features_file(
            "gated",
            "[features]\npreviews = false\nplugins = false\nfederation = false\norganising = false\n",
        );
        let env = [
            ("CCTUI_PREVIEW_HOST", "cctui-pv-{id}.example.test"),
            ("CCTUI_PLUGINS_DIR", "/plugins"),
            ("CCTUI_CCTUIVERSE", "1"),
            ("CCTUI_EMOJI_ENDPOINT", "http://emoji"),
            ("CCTUI_EMOJI_MODEL", "small"),
        ];
        let off = with_features(Some(path.clone()), &env).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(off.preview_host.is_none());
        assert!(off.plugins_dir.is_none());
        assert!(!off.cctuiverse.enabled);
        assert!(off.emoji_picker().is_none(), "no prompt-derived title leaves a core server");
        assert!(!off.features.contains(Feature::Previews));

        let on = with_features(None, &env).unwrap();
        assert!(on.preview_host.is_some());
        assert!(on.plugins_dir.is_some());
        assert!(on.cctuiverse.enabled);
        assert!(on.emoji_picker().is_some());
    }

    #[test]
    fn the_shipped_core_file_loads() {
        let set = parse_features(include_str!("../../../deploy/features/core.toml")).unwrap().set;
        assert_eq!(set, FeatureSet::none());
    }
}
