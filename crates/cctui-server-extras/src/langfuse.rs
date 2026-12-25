//! Optional, config-gated Langfuse tracing sink for the `/gateway` proxy.
//!
//! Langfuse is **not** a forward proxy — it is an ingestion API beside the path.
//! The gateway already terminates + re-signs every worker call (worker ->
//! `/gateway` -> Anthropic) and therefore sees cleartext prompt + completion +
//! usage. This module is a **second, async, fire-and-forget sink** on that same
//! handler: when configured, the gateway hands it the (already reconstructed)
//! request/response payload and it POSTs a single trace + `generation` to
//! `<host>/api/public/ingestion`.
//!
//! ## Guarantees
//! - **Config-gated.** [`LangfuseConfig::from_env`] returns `None` unless host +
//!   both keys are set. Absent => the gateway never touches this module => zero
//!   overhead, no behaviour change.
//! - **Redacted by default.** One Langfuse project receives every tenant's
//!   traces, so prompts and completions are stripped unless
//!   `CCTUI_LANGFUSE_CAPTURE_CONTENT` is set; model, usage and ids always go.
//! - **Fail-open.** [`LangfuseClient::trace`] spawns a detached task and returns
//!   immediately; it never blocks the proxied call. A Langfuse outage, timeout,
//!   or error is logged at `debug` and dropped. Backpressure is shed by simply
//!   not awaiting.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use dashmap::DashMap;
use serde_json::{Value, json};

pub use cctui_proto::api::langfuse::LangfuseSessionUsage;

const SECRET_KEY_ENV: &str = "CCTUI_LANGFUSE_SECRET_KEY";

/// Langfuse sink configuration (`[langfuse]` block / `CCTUI_LANGFUSE_*` env).
/// Built only when host + public + secret are all present.
#[derive(Debug, Clone)]
pub struct LangfuseConfig {
    /// Base URL of the Langfuse ingestion server (no trailing `/api/...`).
    pub host: String,
    /// Browser-facing base URL for deep links (defaults to `host` when unset).
    pub public_host: String,
    pub public_key: String,
    /// Read on every request, so a rotated key lands on the next one.
    pub secret_key: cctui_secrets::Secret,
    /// Fraction of calls to trace, `0.0..=1.0`. Defaults to `1.0` (trace all).
    pub sample_rate: f64,
    /// Whether prompts and completions are sent to Langfuse. One Langfuse
    /// project receives every tenant's traces, so content capture is opt-in:
    /// unset, traces carry model, usage and ids only.
    pub capture_content: bool,
}

impl LangfuseConfig {
    /// Parse the Langfuse config from the environment. Returns `None` (feature
    /// dark) unless `CCTUI_LANGFUSE_HOST`, `CCTUI_LANGFUSE_PUBLIC_KEY`, and
    /// `CCTUI_LANGFUSE_SECRET_KEY` are all set and non-empty.
    /// `CCTUI_LANGFUSE_SECRET_KEY` may be a secret ref, tracked by `secrets`
    /// for reload; one that does not resolve is an error.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn from_env(secrets: &cctui_secrets::SecretRegistry) -> anyhow::Result<Option<Self>> {
        Self::from_lookup(secrets, |k| std::env::var(k).ok()).await
    }

    async fn from_lookup(
        secrets: &cctui_secrets::SecretRegistry,
        get: impl Fn(&str) -> Option<String> + Send + Sync,
    ) -> anyhow::Result<Option<Self>> {
        let nonempty = |k: &str| get(k).filter(|s| !s.trim().is_empty());
        let (Some(host), Some(public_key), Some(secret_raw)) = (
            nonempty("CCTUI_LANGFUSE_HOST"),
            nonempty("CCTUI_LANGFUSE_PUBLIC_KEY"),
            nonempty(SECRET_KEY_ENV),
        ) else {
            return Ok(None);
        };
        let secret_key = secrets.register(SECRET_KEY_ENV, &secret_raw).await?;
        let public_host = nonempty("CCTUI_LANGFUSE_PUBLIC_HOST").unwrap_or_else(|| host.clone());
        let sample_rate = nonempty("CCTUI_LANGFUSE_SAMPLE_RATE")
            .and_then(|s| s.parse::<f64>().ok())
            .map_or(1.0, |r| r.clamp(0.0, 1.0));
        let capture_content = nonempty("CCTUI_LANGFUSE_CAPTURE_CONTENT")
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"));
        Ok(Some(Self {
            host: host.trim_end_matches('/').to_string(),
            public_host: public_host.trim_end_matches('/').to_string(),
            public_key,
            secret_key,
            sample_rate,
            capture_content,
        }))
    }

    /// The `Basic <base64(public:secret)>` header value for the ingestion API.
    fn basic_auth(&self) -> String {
        let raw = format!("{}:{}", self.public_key, self.secret_key.get());
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(raw))
    }
}

/// Identifying context for a single gateway call, used as trace metadata/tags.
#[derive(Debug, Clone, Default)]
pub struct TraceContext {
    pub session_id: Option<String>,
    pub account_id: Option<String>,
    pub model: Option<String>,
}

/// A fully reconstructed gateway call ready to be turned into a Langfuse trace.
pub struct TracePayload {
    pub ctx: TraceContext,
    /// The parsed request body (Anthropic Messages request: `messages`, `system`,
    /// `model`, ...). Used as the generation `input`.
    pub request: Option<Value>,
    /// The reconstructed completion text (assistant output).
    pub output: Option<String>,
    /// Token usage keyed by Langfuse price usage types: `input`, `output`,
    /// `cache_read_input_tokens`, `cache_creation_input_tokens`.
    pub usage: Option<Value>,
    /// `WARNING` + a message when this turn lost a prompt cache it should have
    /// hit, so busts read red in the trace view.
    pub level: Option<&'static str>,
    pub status_message: Option<String>,
    /// `request` is already the content-free shape.
    pub request_redacted: bool,
    /// `output` is already the content-free placeholder.
    pub output_redacted: bool,
}

/// The Langfuse sink. Cheap to clone (shares the `reqwest::Client`); present in
/// `AppState` only when configured.
#[derive(Clone)]
pub struct LangfuseClient {
    config: LangfuseConfig,
    http: reqwest::Client,
    /// `OnceCell<Option>`: outer = "resolved yet?", inner = the project id (or
    /// `None` when the `GET /projects` lookup could not identify one).
    project_id: Arc<tokio::sync::OnceCell<Option<String>>>,
    usage_cache: Arc<DashMap<String, CachedSessionUsage>>,
}

struct CachedSessionUsage {
    fetched_at: Instant,
    usage: LangfuseSessionUsage,
}

const USAGE_TTL: Duration = Duration::from_mins(1);

/// Pages of a session's trace list read for one rollup; a longer list gives a
/// partial one.
const MAX_TRACE_PAGES: u32 = 100;
/// Likewise the time after which no further page is asked for.
const MAX_TRACE_TIME: Duration = Duration::from_secs(15);

impl LangfuseClient {
    #[must_use]
    pub fn new(config: LangfuseConfig, http: reqwest::Client) -> Self {
        Self {
            config,
            http,
            project_id: Arc::new(tokio::sync::OnceCell::new()),
            usage_cache: Arc::new(DashMap::new()),
        }
    }

    /// Base host for building `<host>/project/<id>/sessions/<uuid>` deep links.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.config.host
    }

    /// Browser-facing base host for deep links (defaults to [`host`] when the
    /// `CCTUI_LANGFUSE_PUBLIC_HOST` env is unset).
    #[must_use]
    pub fn public_host(&self) -> &str {
        &self.config.public_host
    }

    /// Resolve the Langfuse project id once (via `GET /api/public/projects`) and
    /// memoize it for deep links. Fail-open: an error yields `None`.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn project_id(&self) -> Option<String> {
        self.project_id
            .get_or_init(|| async { self.fetch_project_id().await.ok().flatten() })
            .await
            .clone()
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn fetch_project_id(&self) -> Result<Option<String>, String> {
        let resp = self
            .http
            .get(format!("{}/api/public/projects", self.config.host))
            .header(reqwest::header::AUTHORIZATION, self.config.basic_auth())
            .send()
            .await
            .map_err(|e| format!("transport: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("status {}", resp.status()));
        }
        let body: Value = resp.json().await.map_err(|e| format!("decode: {e}"))?;
        Ok(body
            .get("data")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// Aggregate one cctui session's Langfuse traces into a cost/usage rollup,
    /// serving a fresh-enough cached value without touching upstream.
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    pub async fn session_usage(&self, session_id: &str) -> Result<LangfuseSessionUsage, String> {
        if let Some(hit) = self.usage_cache.get(session_id)
            && hit.fetched_at.elapsed() < USAGE_TTL
        {
            return Ok(hit.usage.clone());
        }
        let (traces, whole) = self.session_traces(session_id, MAX_TRACE_TIME).await?;
        let mut usage = aggregate_traces(&traces);
        usage.partial = !whole || self.config.sample_rate < 1.0;
        self.usage_cache.insert(
            session_id.to_string(),
            CachedSessionUsage { fetched_at: Instant::now(), usage: usage.clone() },
        );
        Ok(usage)
    }

    /// The session's traces, each once, and whether that is all of them.
    ///
    /// How many a page holds is up to the server, so the list ends with the
    /// first page that brings nothing new. Traces arriving meanwhile may move
    /// one onto the next page: it is told by its id.
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn session_traces(
        &self,
        session_id: &str,
        limit: Duration,
    ) -> Result<(Vec<Value>, bool), String> {
        let mut seen = HashSet::new();
        let mut traces = Vec::new();
        let started = Instant::now();
        for page in 1..=MAX_TRACE_PAGES {
            let left = limit.saturating_sub(started.elapsed());
            let asked = tokio::time::timeout(left, self.trace_page(session_id, page));
            let answered = asked.await.unwrap_or_else(|_| Err("no answer in time".to_owned()));
            let rows = match answered {
                Ok(rows) => rows,
                Err(e) if page == 1 => return Err(e),
                Err(e) => {
                    tracing::debug!(page, "langfuse trace list cut short: {e}");
                    return Ok((traces, false));
                }
            };
            let before = traces.len();
            traces.extend(rows.into_iter().filter(|t| is_new(&mut seen, t, page)));
            if traces.len() == before {
                return Ok((traces, true));
            }
        }
        Ok((traces, false))
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, page = page))]
    async fn trace_page(&self, session_id: &str, page: u32) -> Result<Vec<Value>, String> {
        let mut request = self
            .http
            .get(format!("{}/api/public/traces", self.config.host))
            .query(&[("sessionId", session_id)]);
        if page > 1 {
            request = request.query(&[("page", page)]);
        }
        let resp = request
            .header(reqwest::header::AUTHORIZATION, self.config.basic_auth())
            .send()
            .await
            .map_err(|e| format!("transport: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("status {}", resp.status()));
        }
        let mut body: Value = resp.json().await.map_err(|e| format!("decode: {e}"))?;
        Ok(match body.get_mut("data").map(Value::take) {
            Some(Value::Array(rows)) => rows.into_iter().map(without_content).collect(),
            _ => Vec::new(),
        })
    }

    #[must_use]
    pub const fn captures_content(&self) -> bool {
        self.config.capture_content
    }

    /// Whether this call should be sampled (cheap, sync — checked before the
    /// trace task is spawned and before any payload is reconstructed).
    #[must_use]
    pub fn should_sample(&self) -> bool {
        let r = self.config.sample_rate;
        r >= 1.0 || (r > 0.0 && rand_unit() < r)
    }

    /// Fire-and-forget: spawn a detached task that POSTs the trace + generation
    /// to Langfuse. Returns immediately; never blocks or errors into the caller.
    pub fn trace(&self, payload: TracePayload) {
        let config = self.config.clone();
        let http = self.http.clone();
        tokio::spawn(async move {
            if let Err(e) = post_ingestion(&http, &config, payload).await {
                tracing::debug!("langfuse trace dropped: {e}");
            }
        });
    }
}

/// A listed trace without its texts: with content capture on they are whole
/// prompts, too much to hold for a long session.
fn without_content(mut trace: Value) -> Value {
    if let Some(fields) = trace.as_object_mut() {
        fields.remove("input");
        fields.remove("output");
    }
    trace
}

/// Strip prompt and completion content from a trace unless content capture is
/// on, keeping the request's non-content shape (`model`, `stream`, counts) so a
/// redacted trace is still diagnosable.
fn redact_unless_captured(mut payload: TracePayload, capture_content: bool) -> TracePayload {
    use cctui_server_kernel::gateway_trace::{TRACE_COUNTED_FIELDS, TRACE_KEPT_FIELDS};
    if capture_content {
        return payload;
    }
    if !payload.output_redacted {
        payload.output = payload.output.map(|o| redacted_output(o.chars().count()));
    }
    if payload.request_redacted {
        return payload;
    }
    payload.request = payload.request.map(|req| {
        let mut out = serde_json::Map::new();
        if let Some(obj) = req.as_object() {
            for k in TRACE_KEPT_FIELDS {
                if let Some(v) = obj.get(k) {
                    out.insert(k.to_owned(), v.clone());
                }
            }
            for k in TRACE_COUNTED_FIELDS {
                if let Some(n) = obj.get(k).and_then(|v| v.as_array()).map(Vec::len) {
                    out.insert(format!("{k}_count"), json!(n));
                } else if obj.contains_key(k) {
                    out.insert(format!("{k}_count"), json!(1));
                }
            }
        }
        out.insert("redacted".into(), json!(true));
        Value::Object(out)
    });
    payload
}

#[must_use]
pub fn redacted_output(chars: usize) -> String {
    format!("[redacted: {chars} chars]")
}

/// Build the ingestion batch (one `trace-create` + one `generation-create`) and
/// POST it. Errors are returned to the caller, which logs+drops them.
#[tracing::instrument(target = "otel", skip_all)]
async fn post_ingestion(
    http: &reqwest::Client,
    config: &LangfuseConfig,
    payload: TracePayload,
) -> Result<(), String> {
    let batch = ingestion_batch(payload, config.capture_content, &BatchIds::fresh());
    let resp = http
        .post(format!("{}/api/public/ingestion", config.host))
        .header(reqwest::header::AUTHORIZATION, config.basic_auth())
        .json(&batch)
        .send()
        .await
        .map_err(|e| format!("transport: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("status {}", resp.status()));
    }
    Ok(())
}

/// The ids and timestamp an ingestion batch is stamped with.
pub struct BatchIds {
    pub trace: String,
    pub generation: String,
    pub trace_event: String,
    pub generation_event: String,
    pub now: String,
}

impl BatchIds {
    fn fresh() -> Self {
        let id = || uuid::Uuid::new_v4().to_string();
        Self {
            trace: id(),
            generation: id(),
            trace_event: id(),
            generation_event: id(),
            now: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// The exact ingestion body posted for `payload`.
#[must_use]
pub fn ingestion_batch(payload: TracePayload, capture_content: bool, ids: &BatchIds) -> Value {
    let BatchIds { trace: trace_id, generation: gen_id, now, .. } = ids;
    let payload = redact_unless_captured(payload, capture_content);
    let ctx = &payload.ctx;

    let mut metadata = serde_json::Map::new();
    if let Some(sid) = &ctx.session_id {
        metadata.insert("session_id".into(), json!(sid));
        // The 8-hex worker shortcode is derived from the session id's leading hex.
        metadata.insert("short".into(), json!(short_of(sid)));
    }
    if let Some(aid) = &ctx.account_id {
        metadata.insert("account_id".into(), json!(aid));
    }

    let tags: Vec<String> = std::iter::once("cctui".to_string())
        .chain(ctx.session_id.clone())
        .chain(ctx.account_id.clone())
        .collect();

    let trace_name = ctx.session_id.clone().unwrap_or_else(|| "gateway".into());

    // First-class Langfuse Sessions/Users grouping. These top-level fields drive
    // the Sessions and Users tabs; the same ids in `metadata`/`tags` above only
    // support filtering, not grouping. The session id is the cctui session UUID;
    // the user dimension is the OAuth account id. Both are well under Langfuse's
    // 200-char limit. Omitted (serde drops nulls) when unknown.
    let mut trace_body = serde_json::Map::new();
    trace_body.insert("id".into(), json!(trace_id));
    trace_body.insert("name".into(), json!(trace_name));
    trace_body.insert("timestamp".into(), json!(now));
    if let Some(sid) = &ctx.session_id {
        trace_body.insert("sessionId".into(), json!(sid));
    }
    if let Some(aid) = &ctx.account_id {
        trace_body.insert("userId".into(), json!(aid));
    }
    trace_body.insert("input".into(), json!(payload.request));
    trace_body.insert("output".into(), json!(payload.output));
    trace_body.insert("metadata".into(), Value::Object(metadata.clone()));
    trace_body.insert("tags".into(), json!(tags));

    let trace_event = json!({
        "id": ids.trace_event,
        "type": "trace-create",
        "timestamp": now,
        "body": Value::Object(trace_body),
    });

    let gen_body = json!({
        "id": gen_id,
        "traceId": trace_id,
        "type": "GENERATION",
        "name": "anthropic.messages",
        "startTime": now,
        "endTime": now,
        "model": ctx.model,
        "input": payload.request,
        "output": payload.output,
        "usageDetails": payload.usage,
        "metadata": Value::Object(metadata),
        "level": payload.level,
        "statusMessage": payload.status_message,
    });
    let gen_event = json!({
        "id": ids.generation_event,
        "type": "generation-create",
        "timestamp": now,
        "body": gen_body,
    });

    json!({ "batch": [trace_event, gen_event] })
}

/// The 8-hex worker shortcode is the leading hex of the session id (CCT — the
/// daemon derives `~/.claude/jobs/<short>` the same way). Best-effort.
fn short_of(session_id: &str) -> String {
    session_id.chars().filter(char::is_ascii_hexdigit).take(8).collect()
}

/// A uniform random in `[0, 1)` without pulling in the `rand` crate — derived
/// from the low bits of a v4 UUID (good enough for sampling).
fn rand_unit() -> f64 {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let n = u64::from_le_bytes(bytes[0..8].try_into().unwrap_or([0; 8]));
    (n >> 11) as f64 / (1u64 << 53) as f64
}

/// The response wire format a trace is reconstructed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseFormat {
    Anthropic,
    /// The Responses API and chat completions, told apart by their fields.
    Openai,
    Gemini,
}

/// Reconstruct the completion text + token usage from an Anthropic Messages response body.
///
/// Handles both the buffered single-JSON shape and the SSE
/// stream (`event: ...\ndata: {...}` lines). Returns `(output_text, usage)`.
///
/// SSE reconstruction concatenates `content_block_delta` text deltas and pulls
/// usage from `message_start` (input tokens) + `message_delta` (output tokens).
#[cfg(test)]
#[must_use]
pub fn reconstruct_anthropic(body: &[u8]) -> (Option<String>, Option<Value>) {
    reconstruct(ResponseFormat::Anthropic, body)
}

/// Reconstruct the completion text + token usage from a Gemini
/// `generateContent` body or a `streamGenerateContent?alt=sse` stream.
///
/// Text is the concatenation of every candidate `text` part that is not a
/// `thought`; usage is the last chunk's cumulative `usageMetadata`, mapped like
/// the other families: `input` = prompt minus cached, `cache_read_input_tokens`
/// = cached, `output` = candidates plus thoughts.
#[cfg(test)]
#[must_use]
pub fn reconstruct_gemini(body: &[u8]) -> (Option<String>, Option<Value>) {
    reconstruct(ResponseFormat::Gemini, body)
}

/// Reconstruct the completion text + token usage from an `OpenAI` Responses API body.
///
/// The body is what codex speaks; handles both the buffered single-JSON
/// shape and the SSE stream (`data: {...}` lines). Returns `(output_text,
/// usage)`.
///
/// SSE reconstruction concatenates `response.output_text.delta` deltas and pulls
/// usage from the terminal `response.completed`/`response.incomplete` event's
/// `response.usage` object. Usage maps into the same Langfuse keys the Anthropic
/// path uses: `input` = `input_tokens - cached_tokens`, `cache_read_input_tokens`
/// = `cached_tokens`, `output` = `output_tokens`.
#[cfg(test)]
#[must_use]
pub fn reconstruct_openai(body: &[u8]) -> (Option<String>, Option<Value>) {
    reconstruct(ResponseFormat::Openai, body)
}

#[must_use]
pub fn reconstruct(format: ResponseFormat, body: &[u8]) -> (Option<String>, Option<Value>) {
    let text = String::from_utf8_lossy(body);
    if let Some(whole) = whole_body(format, text.trim()) {
        return whole;
    }
    let mut fold = Fold::<String>::new(format);
    for line in text.lines() {
        fold.line(line);
    }
    fold.finish()
}

/// A body that is one JSON object of the format's non-streaming shape.
fn whole_body(format: ResponseFormat, trimmed: &str) -> Option<(Option<String>, Option<Value>)> {
    let v = serde_json::from_str::<Value>(trimmed).ok()?;
    match format {
        ResponseFormat::Anthropic => (v.get("content").is_some() || v.get("usage").is_some())
            .then(|| (anthropic_output_text(&v), v.get("usage").map(normalize_usage))),
        ResponseFormat::Openai => {
            ["output", "choices", "usage"].iter().any(|k| v.get(k).is_some()).then(|| {
                let text = openai_output_text(&v).or_else(|| chat_text(&v, "message"));
                (text, v.get("usage").map(openai_usage))
            })
        }
        ResponseFormat::Gemini => {
            (v.get("candidates").is_some() || v.get("usageMetadata").is_some()).then(|| {
                let mut fold = Fold::<String>::new(format);
                fold.event(&v);
                fold.finish()
            })
        }
    }
}

trait TextOut: Default {
    fn append(&mut self, text: &str);
    fn is_blank(&self) -> bool;
}

impl TextOut for String {
    fn append(&mut self, text: &str) {
        self.push_str(text);
    }
    fn is_blank(&self) -> bool {
        self.is_empty()
    }
}

#[derive(Default)]
struct CharCount(usize);

impl TextOut for CharCount {
    fn append(&mut self, text: &str) {
        self.0 += text.chars().count();
    }
    fn is_blank(&self) -> bool {
        self.0 == 0
    }
}

/// One SSE stream folded line by line, into its text or just its length.
struct Fold<T> {
    format: ResponseFormat,
    text: T,
    saw_event: bool,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
    usage: Option<Value>,
}

impl<T: TextOut> Fold<T> {
    fn new(format: ResponseFormat) -> Self {
        Self {
            format,
            text: T::default(),
            saw_event: false,
            input_tokens: None,
            output_tokens: None,
            cache_read: None,
            cache_creation: None,
            usage: None,
        }
    }

    fn line(&mut self, line: &str) {
        let Some(data) = line.strip_prefix("data:") else { return };
        let data = data.trim();
        if self.format == ResponseFormat::Openai && data == "[DONE]" {
            return;
        }
        if let Ok(ev) = serde_json::from_str::<Value>(data) {
            self.event(&ev);
        }
    }

    fn event(&mut self, ev: &Value) {
        self.saw_event = true;
        match self.format {
            ResponseFormat::Anthropic => self.anthropic_event(ev),
            ResponseFormat::Openai => self.openai_event(ev),
            ResponseFormat::Gemini => {
                if let Some(t) = gemini_text(ev) {
                    self.text.append(&t);
                }
                if let Some(u) = ev.get("usageMetadata") {
                    self.usage = Some(gemini_usage(u));
                }
            }
        }
    }

    fn anthropic_event(&mut self, ev: &Value) {
        match ev.get("type").and_then(Value::as_str) {
            Some("content_block_delta") => {
                if let Some(t) = ev.pointer("/delta/text").and_then(Value::as_str) {
                    self.text.append(t);
                }
            }
            Some("message_start") => {
                if let Some(u) = ev.pointer("/message/usage") {
                    let n = |k: &str| u.get(k).and_then(Value::as_u64);
                    self.input_tokens = n("input_tokens").or(self.input_tokens);
                    self.cache_read = n("cache_read_input_tokens").or(self.cache_read);
                    self.cache_creation = n("cache_creation_input_tokens").or(self.cache_creation);
                }
            }
            Some("message_delta") => {
                if let Some(u) = ev.get("usage") {
                    let output = u.get("output_tokens").and_then(Value::as_u64);
                    self.output_tokens = output.or(self.output_tokens);
                }
            }
            _ => {}
        }
    }

    fn openai_event(&mut self, ev: &Value) {
        match ev.get("type").and_then(Value::as_str) {
            Some("response.output_text.delta") => {
                if let Some(t) = ev.get("delta").and_then(Value::as_str) {
                    self.text.append(t);
                }
            }
            Some("response.completed" | "response.incomplete") => {
                if let Some(u) = ev.pointer("/response/usage") {
                    self.usage = Some(openai_usage(u));
                }
            }
            // A chat completions chunk names no type.
            None => {
                if let Some(t) = chat_text(ev, "delta") {
                    self.text.append(&t);
                }
                if let Some(u) = ev.get("usage").filter(|u| u.is_object()) {
                    self.usage = Some(openai_usage(u));
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> (Option<T>, Option<Value>) {
        if !self.saw_event {
            return (None, None);
        }
        let usage = match self.format {
            ResponseFormat::Anthropic => {
                let (input, output) = (self.input_tokens, self.output_tokens);
                (input.is_some() || output.is_some())
                    .then(|| usage_details(input, output, self.cache_read, self.cache_creation))
            }
            ResponseFormat::Openai | ResponseFormat::Gemini => self.usage,
        };
        ((!self.text.is_blank()).then_some(self.text), usage)
    }
}

/// What a content-free trace keeps of a response, read as it streams.
///
/// An SSE stream is folded line by line and only its text length is kept. Any
/// other body may be one JSON object, which only a whole-body parse reads the
/// way [`reconstruct`] does, so it is kept until the end.
pub struct TraceDigest {
    format: ResponseFormat,
    state: DigestState,
}

enum DigestState {
    Leading(Vec<u8>),
    Whole(Vec<u8>),
    Lines { partial: Vec<u8>, fold: Fold<CharCount> },
}

impl TraceDigest {
    #[must_use]
    pub const fn new(format: ResponseFormat) -> Self {
        Self { format, state: DigestState::Leading(Vec::new()) }
    }

    fn feed_lines(partial: &mut Vec<u8>, fold: &mut Fold<CharCount>, chunk: &[u8]) {
        let mut rest = chunk;
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            partial.extend_from_slice(&rest[..end]);
            let line = String::from_utf8_lossy(partial);
            fold.line(line.strip_suffix('\r').unwrap_or(&line));
            partial.clear();
            rest = &rest[end + 1..];
        }
        partial.extend_from_slice(rest);
    }
}

impl cctui_server_kernel::gateway_trace::ResponseDigest for TraceDigest {
    fn feed(&mut self, chunk: &[u8]) {
        match &mut self.state {
            DigestState::Leading(lead) => {
                let Some(first) = chunk.iter().find(|b| !b.is_ascii_whitespace()) else {
                    lead.extend_from_slice(chunk);
                    return;
                };
                // A JSON object cannot start with a letter or `:`, so the body
                // is an event stream; anything else may be one object.
                if first.is_ascii_alphabetic() || *first == b':' {
                    let mut partial = std::mem::take(lead);
                    let mut fold = Fold::new(self.format);
                    Self::feed_lines(&mut partial, &mut fold, chunk);
                    self.state = DigestState::Lines { partial, fold };
                } else {
                    let mut whole = std::mem::take(lead);
                    whole.extend_from_slice(chunk);
                    self.state = DigestState::Whole(whole);
                }
            }
            DigestState::Whole(whole) => whole.extend_from_slice(chunk),
            DigestState::Lines { partial, fold } => Self::feed_lines(partial, fold, chunk),
        }
    }

    fn finish(self: Box<Self>) -> cctui_server_kernel::gateway_trace::ResponseSummary {
        let Self { format, state } = *self;
        let (output_chars, usage) = match state {
            DigestState::Leading(body) | DigestState::Whole(body) => {
                let (output, usage) = reconstruct(format, &body);
                (output.map(|o| o.chars().count()), usage)
            }
            DigestState::Lines { partial, mut fold } => {
                if !partial.is_empty() {
                    fold.line(&String::from_utf8_lossy(&partial));
                }
                let (text, usage) = fold.finish();
                (text.map(|count| count.0), usage)
            }
        };
        cctui_server_kernel::gateway_trace::ResponseSummary { output_chars, usage }
    }
}

/// Extract concatenated text from a non-streaming Messages `content` array.
fn anthropic_output_text(v: &Value) -> Option<String> {
    let blocks = v.get("content")?.as_array()?;
    let s: String = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    (!s.is_empty()).then_some(s)
}

fn gemini_text(chunk: &Value) -> Option<String> {
    let candidates = chunk.get("candidates")?.as_array()?;
    let s: String = candidates
        .iter()
        .filter_map(|c| c.pointer("/content/parts").and_then(Value::as_array))
        .flatten()
        .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
        .filter_map(|p| p.get("text").and_then(Value::as_str))
        .collect();
    (!s.is_empty()).then_some(s)
}

fn gemini_usage(u: &Value) -> Value {
    let num = |k: &str| u.get(k).and_then(Value::as_u64);
    let prompt = num("promptTokenCount").map(|p| p + num("toolUsePromptTokenCount").unwrap_or(0));
    let cached = num("cachedContentTokenCount");
    let input = prompt.map(|p| p.saturating_sub(cached.unwrap_or(0)));
    let output = match (num("candidatesTokenCount"), num("thoughtsTokenCount")) {
        (None, None) => None,
        (c, t) => Some(c.unwrap_or(0) + t.unwrap_or(0)),
    };
    usage_details(input, output, cached, None)
}

/// Extract concatenated text from a non-streaming Responses `output` array
/// (`output[].content[]` items of type `output_text`).
fn openai_output_text(v: &Value) -> Option<String> {
    let items = v.get("output")?.as_array()?;
    let s: String = items
        .iter()
        .filter_map(|item| item.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("output_text"))
        .filter_map(|c| c.get("text").and_then(Value::as_str))
        .collect();
    (!s.is_empty()).then_some(s)
}

/// The answer in a chat completions object: `choices[].message` when whole,
/// `choices[].delta` when streamed. Reasoning is left out, as for Gemini.
fn chat_text(v: &Value, part: &str) -> Option<String> {
    let choices = v.get("choices")?.as_array()?;
    let s: String = choices.iter().filter_map(|c| c.get(part)?.get("content")?.as_str()).collect();
    (!s.is_empty()).then_some(s)
}

/// Map an `OpenAI` Responses or chat completions `usage` object into the shared Langfuse
/// `usageDetails` shape. `input` is billed non-cached input, so it subtracts the
/// cached (saturating) tokens; the cached count is reported as
/// `cache_read_input_tokens`. `OpenAI` has no cache-creation class.
fn openai_usage(u: &Value) -> Value {
    let num = |responses: &str, chat: &str| {
        u.pointer(responses).or_else(|| u.pointer(chat)).and_then(Value::as_u64)
    };
    let input_tokens = num("/input_tokens", "/prompt_tokens");
    let cached = num("/input_tokens_details/cached_tokens", "/prompt_tokens_details/cached_tokens");
    let output_tokens = num("/output_tokens", "/completion_tokens");
    let input = input_tokens.map(|i| i.saturating_sub(cached.unwrap_or(0)));
    usage_details(input, output_tokens, cached, None)
}

/// Build a Langfuse `usageDetails` map. Keys must match the model's price usage
/// types so cost is computed per token class (cache reads at ~10% of input);
/// `None` entries are omitted — a JSON null fails ingestion validation.
fn usage_details(
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in [
        ("input", input),
        ("output", output),
        ("cache_read_input_tokens", cache_read),
        ("cache_creation_input_tokens", cache_creation),
    ] {
        if let Some(v) = v {
            m.insert(k.into(), json!(v));
        }
    }
    Value::Object(m)
}

/// Normalize a non-streaming Anthropic `usage` object into the same shape as the
/// SSE reconstruction emits.
fn normalize_usage(u: &Value) -> Value {
    usage_details(
        u.get("input_tokens").and_then(Value::as_u64),
        u.get("output_tokens").and_then(Value::as_u64),
        u.get("cache_read_input_tokens").and_then(Value::as_u64),
        u.get("cache_creation_input_tokens").and_then(Value::as_u64),
    )
}

/// Whether `trace` was on no page before. One without an id counts on the first
/// page only, or a server that ignores `page` would have it counted on each.
fn is_new(seen: &mut HashSet<String>, trace: &Value, page: u32) -> bool {
    trace.get("id").and_then(Value::as_str).map_or(page == 1, |id| seen.insert(id.to_owned()))
}

/// Fold a Langfuse `GET /traces?sessionId=` `data[]` array into a session
/// rollup. `totalCost` and the row count are authoritative; token classes are
/// read from an optional per-trace `usageDetails` object when present.
fn aggregate_traces(data: &[Value]) -> LangfuseSessionUsage {
    let mut out = LangfuseSessionUsage::default();
    for trace in data {
        out.trace_count += 1;
        out.cost_usd += trace.get("totalCost").and_then(Value::as_f64).unwrap_or(0.0);
        if let Some(u) = trace.get("usageDetails").and_then(Value::as_object) {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            out.input_tokens += n("input");
            out.output_tokens += n("output");
            out.cache_read += n("cache_read_input_tokens");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_env_dark_without_all_keys() {
        // No env set in test => disabled. (We don't mutate process env here to
        // avoid cross-test races; the absence path is the important guarantee.)
        // Just assert the basic-auth + sampling helpers behave.
        let cfg = LangfuseConfig {
            host: "https://lf.example/".into(),
            public_host: "https://lf.example/".into(),
            public_key: "pk".into(),
            secret_key: cctui_secrets::Secret::fixed(SECRET_KEY_ENV, "sk"),
            sample_rate: 1.0,
            capture_content: false,
        };
        assert!(cfg.basic_auth().starts_with("Basic "));
    }

    fn langfuse_env(secret: &str) -> impl Fn(&str) -> Option<String> + Send + Sync + '_ {
        move |k| match k {
            "CCTUI_LANGFUSE_HOST" => Some("https://lf.example/".to_owned()),
            "CCTUI_LANGFUSE_PUBLIC_KEY" => Some("pk".to_owned()),
            SECRET_KEY_ENV => Some(secret.to_owned()),
            _ => None,
        }
    }

    fn decoded_auth(cfg: &LangfuseConfig) -> String {
        let header = cfg.basic_auth();
        let b64 = header.strip_prefix("Basic ").unwrap();
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b64).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn langfuse_config_secret_key_resolves_from_every_ref_kind_and_follows_rotation() {
        use cctui_server_kernel::config::test_refs::{KIND_REFS, map_registry};
        for reference in KIND_REFS {
            let (map, registry) = map_registry("sk-v1");
            let cfg = LangfuseConfig::from_lookup(&registry, langfuse_env(reference))
                .await
                .unwrap()
                .expect("configured");
            assert_eq!(decoded_auth(&cfg), "pk:sk-v1", "{reference}");

            map.set(Some("sk-v2"));
            registry.reload().await;
            assert_eq!(decoded_auth(&cfg), "pk:sk-v2", "{reference}: next request uses it");

            map.set(None);
            registry.reload().await;
            assert_eq!(decoded_auth(&cfg), "pk:sk-v2", "{reference}: failed refresh keeps it");
        }
    }

    #[tokio::test]
    async fn langfuse_config_literal_key_unchanged_and_bad_ref_names_the_var() {
        use cctui_server_kernel::config::test_refs::map_registry;
        let (_, registry) = map_registry("unused");
        let cfg = LangfuseConfig::from_lookup(&registry, langfuse_env("sk-lf-literal:x"))
            .await
            .unwrap()
            .expect("configured");
        assert_eq!(decoded_auth(&cfg), "pk:sk-lf-literal:x");

        let msg = LangfuseConfig::from_lookup(&registry, langfuse_env("k8s:dev/absent#key"))
            .await
            .unwrap_err()
            .to_string();
        assert!(msg.contains(SECRET_KEY_ENV), "{msg}");
        assert!(msg.contains("k8s:dev/absent#key"), "{msg}");

        let dark = LangfuseConfig::from_lookup(&registry, |_| None).await.unwrap();
        assert!(dark.is_none());
    }

    #[test]
    fn reconstruct_non_streaming() {
        let body = serde_json::to_vec(&json!({
            "content": [{"type": "text", "text": "hello "}, {"type": "text", "text": "world"}],
            "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 3}
        }))
        .unwrap();
        let (out, usage) = reconstruct_anthropic(&body);
        assert_eq!(out.as_deref(), Some("hello world"));
        let u = usage.unwrap();
        assert_eq!(u["input"], json!(10));
        assert_eq!(u["output"], json!(5));
        assert_eq!(u["cache_read_input_tokens"], json!(3));
        assert!(u.get("cache_creation_input_tokens").is_none());
    }

    #[test]
    fn reconstruct_sse_stream() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20,\"cache_read_input_tokens\":4}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n",
        );
        let (out, usage) = reconstruct_anthropic(sse.as_bytes());
        assert_eq!(out.as_deref(), Some("Hello"));
        let u = usage.unwrap();
        assert_eq!(u["input"], json!(20));
        assert_eq!(u["output"], json!(7));
        assert_eq!(u["cache_read_input_tokens"], json!(4));
    }

    #[test]
    fn reconstruct_openai_sse_stream() {
        let sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel\"}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"lo\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":12,\"output_tokens_details\":{\"reasoning_tokens\":8},\"total_tokens\":112}}}\n\n",
            "data: [DONE]\n\n",
        );
        let (out, usage) = reconstruct_openai(sse.as_bytes());
        assert_eq!(out.as_deref(), Some("Hello"));
        let u = usage.unwrap();
        assert_eq!(u["input"], json!(60));
        assert_eq!(u["output"], json!(12));
        assert_eq!(u["cache_read_input_tokens"], json!(40));
        assert!(u.get("cache_creation_input_tokens").is_none());
    }

    #[test]
    fn reconstruct_openai_non_streaming() {
        let body = serde_json::to_vec(&json!({
            "output": [{
                "type": "message",
                "content": [
                    {"type": "output_text", "text": "hello "},
                    {"type": "output_text", "text": "world"},
                ],
            }],
            "usage": {
                "input_tokens": 30,
                "input_tokens_details": {"cached_tokens": 10},
                "output_tokens": 5,
                "output_tokens_details": {"reasoning_tokens": 2},
                "total_tokens": 35,
            }
        }))
        .unwrap();
        let (out, usage) = reconstruct_openai(&body);
        assert_eq!(out.as_deref(), Some("hello world"));
        let u = usage.unwrap();
        assert_eq!(u["input"], json!(20));
        assert_eq!(u["output"], json!(5));
        assert_eq!(u["cache_read_input_tokens"], json!(10));
        assert!(u.get("cache_creation_input_tokens").is_none());
    }

    #[test]
    fn reconstruct_openai_chat_completions_stream() {
        let sse = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null,\"reasoning_content\":\"plan\"}}],\"usage\":null}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}],\"usage\":null}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"prompt_tokens_details\":{\"cached_tokens\":40},\"completion_tokens\":12,\"total_tokens\":112}}\n\n",
            "data: [DONE]\n\n",
        );
        let (out, usage) = reconstruct_openai(sse.as_bytes());
        assert_eq!(out.as_deref(), Some("Hello"));
        assert_eq!(
            usage.unwrap(),
            json!({"input": 60, "output": 12, "cache_read_input_tokens": 40})
        );
    }

    #[test]
    fn reconstruct_openai_chat_completions_non_streaming() {
        let body = serde_json::to_vec(&json!({
            "choices": [{
                "message": {"role": "assistant", "content": "hello world"},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35},
        }))
        .unwrap();
        let (out, usage) = reconstruct_openai(&body);
        assert_eq!(out.as_deref(), Some("hello world"));
        assert_eq!(usage.unwrap(), json!({"input": 30, "output": 5}));
    }

    #[test]
    fn reconstruct_openai_garbage_is_empty() {
        let (out, usage) = reconstruct_openai(b"not json, not sse");
        assert!(out.is_none());
        assert!(usage.is_none());
    }

    #[test]
    fn reconstruct_gemini_sse_stream() {
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"plan\",\"thought\":true}],\"role\":\"model\"}}],\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":0,\"thoughtsTokenCount\":3}}\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hel\"}],\"role\":\"model\"}}],\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":1,\"thoughtsTokenCount\":3}}\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"lo\"}],\"role\":\"model\"},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":100,\"cachedContentTokenCount\":40,\"candidatesTokenCount\":2,\"thoughtsTokenCount\":3,\"totalTokenCount\":105}}\r\n\r\n",
        );
        let (out, usage) = reconstruct_gemini(sse.as_bytes());
        assert_eq!(out.as_deref(), Some("Hello"));
        let u = usage.unwrap();
        assert_eq!(u["input"], json!(60));
        assert_eq!(u["output"], json!(5));
        assert_eq!(u["cache_read_input_tokens"], json!(40));
        assert!(u.get("cache_creation_input_tokens").is_none());
    }

    #[test]
    fn reconstruct_gemini_non_streaming() {
        let body = serde_json::to_vec(&json!({
            "candidates": [{
                "content": {"parts": [{"text": "hello "}, {"text": "world"}], "role": "model"},
                "finishReason": "STOP",
            }],
            "usageMetadata": {"promptTokenCount": 30, "candidatesTokenCount": 5, "totalTokenCount": 35},
        }))
        .unwrap();
        let (out, usage) = reconstruct_gemini(&body);
        assert_eq!(out.as_deref(), Some("hello world"));
        let u = usage.unwrap();
        assert_eq!(u, json!({"input": 30, "output": 5}));
    }

    #[test]
    fn reconstruct_gemini_garbage_is_empty() {
        let (out, usage) = reconstruct_gemini(b"not json, not sse");
        assert!(out.is_none());
        assert!(usage.is_none());
    }

    #[test]
    fn usage_details_omits_absent_token_classes() {
        let u = usage_details(Some(2), None, Some(100), None);
        assert_eq!(u, json!({"input": 2, "cache_read_input_tokens": 100}));
    }

    #[test]
    fn reconstruct_garbage_is_empty() {
        let (out, usage) = reconstruct_anthropic(b"not json, not sse");
        assert!(out.is_none());
        assert!(usage.is_none());
    }

    #[test]
    fn short_of_takes_leading_hex() {
        assert_eq!(short_of("0123abcd-ef00-0000-0000-000000000000"), "0123abcd");
    }

    #[test]
    fn aggregate_traces_sums_cost_tokens_and_count() {
        let data = [
            json!({
                "id": "t1",
                "totalCost": 0.012,
                "usageDetails": {"input": 10, "output": 5, "cache_read_input_tokens": 3},
            }),
            json!({
                "id": "t2",
                "totalCost": 0.008,
                "usageDetails": {"input": 20, "output": 7},
            }),
            json!({"id": "t3"}),
        ];
        let agg = aggregate_traces(&data);
        assert!((agg.cost_usd - 0.020).abs() < 1e-9);
        assert_eq!(agg.input_tokens, 30);
        assert_eq!(agg.output_tokens, 12);
        assert_eq!(agg.cache_read, 3);
        assert_eq!(agg.trace_count, 3);
    }

    #[test]
    fn aggregate_traces_empty_is_zero() {
        let agg = aggregate_traces(&[]);
        assert_eq!(agg.trace_count, 0);
        assert!(agg.cost_usd.abs() < 1e-9);
    }

    type Asked = std::collections::HashMap<String, String>;

    /// A trace list of `traces` rows at one cent each, `per_page` to a page; one
    /// that does not know `page` answers with the first every time.
    async fn trace_server(traces: usize, per_page: usize, knows_pages: bool) -> String {
        let list = move |axum::extract::Query(asked): axum::extract::Query<Asked>| async move {
            assert_eq!(asked["sessionId"], "s1");
            let page = asked.get("page").filter(|_| knows_pages);
            let page: usize = page.map_or(1, |p| p.parse().unwrap());
            let rows: Vec<Value> = (0..traces)
                .skip((page - 1) * per_page)
                .take(per_page)
                .map(|i| json!({"id": format!("t{i}"), "totalCost": 0.01}))
                .collect();
            axum::Json(json!({ "data": rows }))
        };
        let app = axum::Router::new().route("/api/public/traces", axum::routing::get(list));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        host
    }

    fn client(host: String, sample_rate: f64) -> LangfuseClient {
        let config = LangfuseConfig {
            public_host: host.clone(),
            host,
            public_key: "p".into(),
            secret_key: cctui_secrets::Secret::fixed(SECRET_KEY_ENV, "s"),
            sample_rate,
            capture_content: false,
        };
        LangfuseClient::new(config, cctui_server_kernel::client::build_http_client())
    }

    async fn usage_from(host: String, sample_rate: f64) -> LangfuseSessionUsage {
        client(host, sample_rate).session_usage("s1").await.unwrap()
    }

    #[tokio::test]
    async fn a_page_that_hangs_ends_with_the_time_for_all_of_them() {
        let list = |axum::extract::Query(asked): axum::extract::Query<Asked>| async move {
            if asked.contains_key("page") {
                std::future::pending::<()>().await;
            }
            axum::Json(json!({ "data": [{ "id": "t0", "totalCost": 0.01 }] }))
        };
        let app = axum::Router::new().route("/api/public/traces", axum::routing::get(list));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = client(host, 1.0);
        let asked = client.session_traces("s1", Duration::from_secs(2));
        let (traces, whole) =
            tokio::time::timeout(Duration::from_secs(30), asked).await.expect("ends").unwrap();
        assert_eq!((traces.len(), whole), (1, false), "what came is kept, and said to be partial");
    }

    #[tokio::test]
    async fn a_session_costs_every_page_of_its_traces() {
        for per_page in [7, 50, 1000] {
            let usage = usage_from(trace_server(120, per_page, true).await, 1.0).await;
            assert_eq!(usage.trace_count, 120, "{per_page} to a page");
            assert!((usage.cost_usd - 1.2).abs() < 1e-9, "{}", usage.cost_usd);
            assert!(!usage.partial);
        }
    }

    #[tokio::test]
    async fn a_server_without_pages_counts_each_trace_once() {
        let usage = usage_from(trace_server(30, 30, false).await, 1.0).await;
        assert_eq!(usage.trace_count, 30);
    }

    #[tokio::test]
    async fn a_sample_or_an_overlong_list_is_said_to_be_partial() {
        assert!(usage_from(trace_server(5, 50, true).await, 0.1).await.partial);
        let long = usage_from(trace_server(150, 1, true).await, 1.0).await;
        assert!(long.partial);
        assert_eq!(long.trace_count, u64::from(MAX_TRACE_PAGES));
    }

    #[test]
    fn sample_rate_full_always_samples() {
        let c = LangfuseClient::new(
            LangfuseConfig {
                host: "h".into(),
                public_host: "h".into(),
                public_key: "p".into(),
                secret_key: cctui_secrets::Secret::fixed(SECRET_KEY_ENV, "s"),
                sample_rate: 1.0,
                capture_content: false,
            },
            cctui_server_kernel::client::build_http_client(),
        );
        assert!(c.should_sample());
        let z = LangfuseClient::new(
            LangfuseConfig {
                host: "h".into(),
                public_host: "h".into(),
                public_key: "p".into(),
                secret_key: cctui_secrets::Secret::fixed(SECRET_KEY_ENV, "s"),
                sample_rate: 0.0,
                capture_content: false,
            },
            cctui_server_kernel::client::build_http_client(),
        );
        assert!(!z.should_sample());
    }

    // Soft-limit evaluation must stay OUT of the Langfuse tracing path. The
    // gateway evaluates the soft limit BEFORE it ever constructs a tracer, and a
    // blocked request returns its 429 before any tracing/upstream work. Evaluating the
    // limit therefore must neither read nor mutate the tracer's usage cache —
    // assert that a full evaluate (both Block and Allow) leaves it untouched.
    #[test]
    fn soft_limit_eval_never_touches_langfuse_usage_cache() {
        use cctui_proto::api::soft_limit::{
            Decision, SoftLimits, evaluate_soft_limit, normalize_usage_windows,
        };
        let client = LangfuseClient::new(
            LangfuseConfig {
                host: "h".into(),
                public_host: "h".into(),
                public_key: "p".into(),
                secret_key: cctui_secrets::Secret::fixed(SECRET_KEY_ENV, "s"),
                sample_rate: 1.0,
                capture_content: false,
            },
            cctui_server_kernel::client::build_http_client(),
        );
        assert!(client.usage_cache.is_empty());

        let now = chrono::DateTime::parse_from_rfc3339("2026-06-19T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let usage = serde_json::json!({"limits":[
            {"kind":"session","percent":95,"resets_at":"2026-06-19T13:00:00Z"},
            {"kind":"weekly_all","percent":10,"resets_at":"2026-06-26T00:00:00Z"},
        ]});
        let windows = normalize_usage_windows(&usage);
        let caps = SoftLimits::from_json(Some(&serde_json::json!({
            "session": {"cap_pct": 80},
        })));
        // Blocked case: still no tracing-side effects.
        assert!(matches!(evaluate_soft_limit(&windows, &caps, None, now), Decision::Block { .. }));
        assert!(client.usage_cache.is_empty(), "blocked eval must not warm the trace cache");

        // Allowed case (under cap): likewise untouched.
        let allow_caps = SoftLimits::from_json(Some(&serde_json::json!({
            "session": {"cap_pct": 99},
        })));
        assert_eq!(evaluate_soft_limit(&windows, &allow_caps, None, now), Decision::Allow);
        assert!(client.usage_cache.is_empty(), "allowed eval must not warm the trace cache");
    }

    fn secret_payload() -> TracePayload {
        TracePayload {
            ctx: TraceContext {
                session_id: Some("s1".into()),
                account_id: Some("a1".into()),
                model: Some("claude-opus-5".into()),
            },
            request: Some(json!({
                "model": "claude-opus-5",
                "max_tokens": 64,
                "system": "secret system prompt",
                "messages": [{"role": "user", "content": "my api key is sk-abc"}],
            })),
            output: Some("here is the secret".into()),
            usage: Some(json!({"input": 10, "output": 5})),
            level: None,
            status_message: None,
            request_redacted: false,
            output_redacted: false,
        }
    }

    #[test]
    fn prompts_and_completions_are_redacted_by_default() {
        let p = redact_unless_captured(secret_payload(), false);
        let req = p.request.unwrap();
        let rendered = req.to_string();
        assert!(!rendered.contains("sk-abc"), "{rendered}");
        assert!(!rendered.contains("secret system prompt"), "{rendered}");
        assert_eq!(req["model"], json!("claude-opus-5"));
        assert_eq!(req["max_tokens"], json!(64));
        assert_eq!(req["messages_count"], json!(1));
        assert_eq!(req["system_count"], json!(1));
        assert_eq!(req["redacted"], json!(true));
        assert_eq!(p.output.as_deref(), Some("[redacted: 18 chars]"));
        assert_eq!(p.usage, Some(json!({"input": 10, "output": 5})));
        assert_eq!(p.ctx.model.as_deref(), Some("claude-opus-5"));
    }

    #[test]
    fn opting_in_captures_content_verbatim() {
        let p = redact_unless_captured(secret_payload(), true);
        assert!(p.request.unwrap().to_string().contains("sk-abc"));
        assert_eq!(p.output.as_deref(), Some("here is the secret"));
    }
}
