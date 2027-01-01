//! The host side of the accounts domain: its context traits for `AppState`.
use std::sync::Arc;

use cctui_server_accounts::context::AccountsHost;
use cctui_server_accounts::gateway::failover::FailoverContext;
use cctui_server_accounts::routes::accounts;
use cctui_server_accounts::routes::gateway::{
    Account, CachedUsage, CredentialContext, Family, LimitContext, MintContext, OrphanSpamMap,
    ProxyContext, ResponseDigest, ResponseStream, ResponseTee, SessionCredentialContext,
    TraceCapture, TraceSink, UsageContext, voicetee,
};
use cctui_server_extras::langfuse::TracePayload;
use uuid::Uuid;

use crate::state::AppState;

impl FailoverContext for AppState {
    fn provider_status(&self) -> &cctui_server_accounts::provider_status::ProviderStatusCache {
        &self.provider_status
    }
    async fn clear_failover_signals(&self, session: &str) {
        cctui_server_accounts::routes::gateway::clear_orphan_block_for_session(self, session).await;
        cctui_server_accounts::routes::gateway::clear_soft_limit_block(self, session).await;
    }
}

impl LimitContext for AppState {
    fn limit_bus(&self) -> &cctui_server_kernel::bus::Bus {
        &self.bus
    }
    fn session_usd_budgets(&self) -> &dashmap::DashMap<String, f64> {
        &self.session_usd_budgets
    }
    fn orphan_spam(&self) -> &OrphanSpamMap {
        &self.gateway_orphan_spam
    }
}

impl MintContext for AppState {
    fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }
    fn vault_key(&self) -> Vec<u8> {
        cctui_server_kernel::crypto::vault_key()
    }
    fn external_url(&self) -> &str {
        &self.config.external_url
    }
    fn clear_orphan_fingerprint(&self, fingerprint: &str) {
        cctui_server_accounts::routes::gateway::clear_orphan_fingerprint(
            &self.gateway_orphan_spam,
            fingerprint,
        );
    }
}

impl SessionCredentialContext for AppState {
    fn token_pool(&self) -> &sqlx::PgPool {
        &self.pool
    }
    fn spawn_capabilities(&self) -> &dashmap::DashMap<String, cctui_proto::api::SpawnCapability> {
        &self.spawn_capabilities
    }
    fn session_budgets(&self) -> &dashmap::DashMap<String, f64> {
        &self.session_usd_budgets
    }
    async fn after_execution_rebind(&self, spawn: &str, session: &str) -> Result<(), sqlx::Error> {
        cctui_server_sessions::store::tokens::rebind_attachments(&self.pool, spawn, session).await
    }
}

impl CredentialContext for AppState {
    fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }
    fn http_client(&self) -> &reqwest::Client {
        &self.http_client
    }
    fn account_locks(
        &self,
    ) -> &dashmap::DashMap<uuid::Uuid, std::sync::Arc<tokio::sync::Mutex<()>>> {
        &self.account_locks
    }
    fn account_reauth(&self) -> &dashmap::DashMap<uuid::Uuid, ()> {
        &self.account_reauth
    }
    fn account_signed_out(&self, provider: Uuid) {
        cctui_server_notify::notify::signed_out::tell(&self.pool, &self.config, provider);
    }
    fn account_signed_in(&self, provider: Uuid) {
        cctui_server_notify::notify::signed_out::signed_in(&self.pool, &self.config, provider);
    }
    fn vault_key(&self) -> Vec<u8> {
        cctui_server_kernel::crypto::vault_key()
    }
    fn service_tokens(&self) -> bool {
        self.config.features.contains(cctui_proto::features::Feature::ServiceTokens)
    }
}

impl UsageContext for AppState {
    fn usage_cache(&self) -> &dashmap::DashMap<Uuid, CachedUsage> {
        &self.account_usage_cache
    }

    fn probe_client(&self) -> &reqwest::Client {
        cctui_server_kernel::outbound::upstream_client()
    }

    fn probe_url_permitted(&self, url: &str) -> Result<(), String> {
        cctui_server_kernel::outbound::upstream_url_permitted(url).map_err(|e| e.to_string())
    }

    async fn usage_updated(&self, id: Uuid, provider: String, usage: Option<&serde_json::Value>) {
        let row = accounts::render_and_broadcast_usage(self, id, provider, usage.cloned()).await;
        cctui_server_accounts::routes::gateway::record_usage_samples(self, id, usage);
        cctui_server_notify::notify::limit_reset::on_usage(&self.pool, &self.config, &row).await;
    }
}

impl cctui_server_accounts::accounts::AccountsContext for AppState {}

impl cctui_server_accounts::account_resolve::AccountResolutionContext for AppState {
    fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }

    fn cached_needs_reauth(&self, provider: uuid::Uuid) -> bool {
        self.account_reauth.contains_key(&provider)
    }

    async fn usage_for_soft_limit(&self, provider: uuid::Uuid) -> Option<serde_json::Value> {
        cctui_server_accounts::routes::gateway::usage_for_soft_limit(self, provider).await
    }
}

/// A name somebody else may have chosen, for a notice: phones and mail programs
/// make links of what looks like an address.
fn plain_name(label: &str) -> String {
    let kept = |c: char| if c.is_alphanumeric() || matches!(c, '-' | '\'') { c } else { ' ' };
    let words: String = label.chars().map(kept).take(40).collect();
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() { "Passkey".to_owned() } else { words }
}

impl AccountsHost for AppState {
    fn passkeys(&self) -> Option<&cctui_server_accounts::relying_party::Passkeys> {
        self.passkeys.as_deref()
    }
    fn passkey_added_with_a_key(&self, user_id: Uuid, label: &str) {
        use cctui_server_notify::notify::{NewNotification, emit_detached_on, kind};
        let lends = if self.plugins.lends() { " and can lend a computer in 7 days" } else { "" };
        let body = format!(
            "\u{201c}{}\u{201d} signs in from now on{lends}. Wasn't it you? Remove it in Settings, \
             and the keys you don't know too.",
            plain_name(label)
        );
        emit_detached_on(self.pool.clone(), &self.config, Some(user_id), move |owner| {
            NewNotification {
                severity: "high",
                body: Some(body),
                ..NewNotification::new(
                    owner,
                    kind::SYSTEM_ALERT,
                    "A passkey was added to your account".to_owned(),
                )
            }
        });
    }
}

struct FullTraceSink {
    client: Arc<cctui_server_extras::langfuse::LangfuseClient>,
    pool: sqlx::PgPool,
}
impl TraceSink for FullTraceSink {
    fn should_sample(&self) -> bool {
        self.client.should_sample()
    }
    fn captures_content(&self) -> bool {
        self.client.captures_content()
    }
    fn response_digest(&self, family: Family) -> Option<Box<dyn ResponseDigest>> {
        (!self.client.captures_content()).then(|| {
            Box::new(cctui_server_extras::langfuse::TraceDigest::new(response_format(family)))
                as Box<dyn ResponseDigest>
        })
    }
    fn report(
        &self,
        capture: TraceCapture,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let payload = trace_payload(capture);
            let (level, status_message) = cctui_server_sessions::cache_bust::trace_annotation(
                &self.pool,
                payload.ctx.session_id.as_deref(),
                payload.ctx.model.as_deref(),
                payload.usage.as_ref(),
            )
            .await;
            self.client.trace(TracePayload { level, status_message, ..payload });
        })
    }
}

const fn response_format(family: Family) -> cctui_server_extras::langfuse::ResponseFormat {
    match family {
        Family::Anthropic => cctui_server_extras::langfuse::ResponseFormat::Anthropic,
        Family::Google => cctui_server_extras::langfuse::ResponseFormat::Gemini,
        Family::Openai | Family::Fireworks => cctui_server_extras::langfuse::ResponseFormat::Openai,
    }
}

/// The trace a capture becomes, before its cache annotation.
fn trace_payload(capture: TraceCapture) -> TracePayload {
    let output_redacted = capture.response_summary.is_some();
    let (output, usage) = if let Some(summary) = capture.response_summary {
        (summary.output_chars.map(cctui_server_extras::langfuse::redacted_output), summary.usage)
    } else {
        let (output, usage) = cctui_server_extras::langfuse::reconstruct(
            response_format(capture.family),
            &capture.response,
        );
        let scrub = capture.outbound_scrub.as_deref();
        (output.map(|text| scrubbed(text, scrub)), usage)
    };
    TracePayload {
        ctx: cctui_server_extras::langfuse::TraceContext {
            session_id: capture.session_id,
            account_id: Some(capture.account_id),
            model: capture.model,
        },
        request: capture.request,
        output,
        usage,
        level: None,
        status_message: None,
        request_redacted: capture.request_redacted,
        output_redacted,
    }
}

/// What a user has scrubbed on its way to a model stays out of the trace too.
fn scrubbed(text: String, patterns: Option<&cctui_crypto::redact::CompiledPatterns>) -> String {
    let Some(patterns) = patterns else { return text };
    let mut value = serde_json::Value::String(text);
    cctui_crypto::redact::redact_json(&mut value, patterns);
    value.as_str().unwrap_or_default().to_owned()
}

struct FullVoiceTee {
    bus: cctui_server_kernel::bus::Bus,
    voice: cctui_server_accounts::routes::gateway::voicetee::VoiceTee,
}
impl ResponseTee for FullVoiceTee {
    fn apply(self: Box<Self>, stream: ResponseStream, readable_sse: bool) -> ResponseStream {
        voicetee::maybe_tee(stream, &self.bus, Some(self.voice), readable_sse)
    }
}
impl ProxyContext for AppState {
    fn upstream_url_permitted(
        &self,
        url: &str,
    ) -> Result<(), cctui_server_kernel::outbound::OutboundUrlError> {
        cctui_server_kernel::outbound::upstream_url_permitted(url)
    }
    fn upstream_client(&self) -> &reqwest::Client {
        cctui_server_kernel::outbound::upstream_client()
    }
    fn trace_sink(&self) -> Option<Arc<dyn TraceSink>> {
        self.langfuse.as_ref().map(|client| {
            Arc::new(FullTraceSink { client: client.clone(), pool: self.pool.clone() })
                as Arc<dyn TraceSink>
        })
    }
    fn any_voice_watch(&self) -> bool {
        self.bus.any_voice_watch()
    }
    fn watched_session(&self, session: Option<String>) -> Option<String> {
        voicetee::watched_session(&self.bus, session)
    }
    fn voice_from_request(
        &self,
        session: String,
        body: &serde_json::Value,
    ) -> Option<Box<dyn ResponseTee>> {
        cctui_server_accounts::routes::gateway::voicetee::VoiceTee::from_request(session, body).map(
            |voice| Box::new(FullVoiceTee { bus: self.bus.clone(), voice }) as Box<dyn ResponseTee>,
        )
    }
    async fn deliver_usage_notice(&self, account: &Account, token: &str) {
        cctui_server_accounts::routes::gateway::usage_notices::deliver_if_due(self, account, token)
            .await;
    }
    async fn outbound_scrub(
        &self,
        session_token: &str,
    ) -> Result<Option<Arc<cctui_crypto::redact::CompiledPatterns>>, sqlx::Error> {
        cctui_server_accounts::gateway::outbound_scrub::outbound_patterns(&self.pool, session_token)
            .await
    }
}

#[cfg(test)]
mod usage_updated_tests {
    #[test]
    fn a_name_in_a_notice_is_short_and_no_link() {
        for (label, name) in [
            ("David's iPhone-15", "David's iPhone-15"),
            ("Clé Yubico", "Clé Yubico"),
            ("see https://evil.example/x", "see https evil example x"),
            ("[ok](//evil.example)\n**now**", "ok evil example now"),
            ("\u{202e}<b>", "b"),
            ("…", "Passkey"),
        ] {
            assert_eq!(super::plain_name(label), name);
        }
        assert_eq!(super::plain_name(&"x".repeat(64)).len(), 40);
    }

    use cctui_server_accounts::routes::gateway::UsageContext;
    use chrono::{Duration, Utc};
    use serde_json::json;
    use uuid::Uuid;

    use crate::state::AppState;

    async fn credential(pool: &sqlx::PgPool) -> (Uuid, Uuid) {
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user)
            .bind(format!("usage-updated-{user}"))
            .bind(format!("usage-updated-key-{user}"))
            .execute(pool)
            .await
            .unwrap();
        let account: Uuid = sqlx::query_scalar(
            "INSERT INTO accounts (user_id, name) VALUES ($1, 'work') RETURNING id",
        )
        .bind(user)
        .fetch_one(pool)
        .await
        .unwrap();
        let provider = sqlx::query_scalar(
            "INSERT INTO account_providers (user_id, account_id, provider) \
             VALUES ($1, $2, 'openai') RETURNING id",
        )
        .bind(user)
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap();
        (user, provider)
    }

    #[tokio::test]
    async fn a_refresh_carrying_an_expiring_reset_notifies_the_owner_once() {
        let Some(url) = cctui_server_kernel::test_support::db_url("usage_updated_limit_reset")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new().max_connections(4).connect(&url).await;
        let state = AppState::for_test(pool.expect("connect test db"));
        let (user, provider) = credential(&state.pool).await;
        let usage = json!({
            "reset_credits": {
                "available_count": 1,
                "credits": [{
                    "id": "cr_soon", "status": "available", "reset_type": "full",
                    "expires_at": (Utc::now() + Duration::days(3)).to_rfc3339(),
                    "title": "Full reset"
                }]
            }
        });

        state.usage_updated(provider, "openai".into(), Some(&usage)).await;
        state.usage_updated(provider, "openai".into(), Some(&usage)).await;

        let notices: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT kind, subject_id FROM notifications WHERE user_id = $1")
                .bind(user)
                .fetch_all(&state.pool)
                .await
                .unwrap();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].0, "limit_reset");
        assert!(notices[0].1.as_deref().is_some_and(|s| s.ends_with(&provider.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::{Family, ResponseDigest, TraceCapture, response_format, trace_payload};
    use cctui_server_accounts::routes::gateway::request_shape;
    use cctui_server_extras::langfuse::{BatchIds, TraceDigest, ingestion_batch};
    use serde_json::{Value, json};

    const SESSION: &str = "0123abcd-ef00-0000-0000-000000000000";

    const ANTHROPIC_REQUEST: &[u8] = r#"{"model":"claude-opus-5","max_tokens":32000,"stream":true,"temperature":1,"thinking":{"type":"enabled","budget_tokens":31999},"metadata":{"user_id":"u"},"system":[{"type":"text","text":"SECRET system","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":[{"type":"text","text":"key SECRET-sk é\n"}]},{"role":"assistant","content":"ok"},{"role":"user","content":"go"}],"tools":[{"name":"Bash","input_schema":{"type":"object","properties":{"command":{"type":"string"}}}},{"name":"Read","input_schema":{}}]}"#.as_bytes();

    const ANTHROPIC_SSE: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":100,\"cache_read_input_tokens\":5000,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: ping\n",
        "data: {\"type\": \"ping\"}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"こんにちは SECRET-answer \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done 🎉\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}",
    );

    const ANTHROPIC_JSON: &str = "\n  {\"id\":\"msg\",\"content\":[{\"type\":\"text\",\"text\":\"SECRET answer\"}],\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}\n";

    const ANTHROPIC_ERROR: &str =
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;

    const OPENAI_REQUEST: &[u8] = br#"{"model":"gpt-5.5","stream":true,"service_tier":"priority","instructions":"SECRET","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"SECRET q"}]}],"tools":[{"type":"function","name":"shell","parameters":{"type":"object","properties":{"z":{},"a":{}}}}]}"#;

    const OPENAI_SSE: &str = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"SECRET \"}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"réponse\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":100,\"input_tokens_details\":{\"cached_tokens\":40},\"output_tokens\":12,\"total_tokens\":112}}}\n\n",
        "data: [DONE]\n\n",
    );

    const GEMINI_REQUEST: &[u8] = br#"{"contents":[{"role":"user","parts":[{"text":"SECRET q"}]}], "systemInstruction":{"parts":[{"text":"SECRET s"}]},"generationConfig":{"topP":1,"maxOutputTokens":8}}"#;

    const GEMINI_SSE: &str = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"plan\",\"thought\":true}],\"role\":\"model\"}}],\"usageMetadata\":{\"promptTokenCount\":100,\"thoughtsTokenCount\":3}}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"SECRET \"}],\"role\":\"model\"}}],\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":1,\"thoughtsTokenCount\":3}}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"lo\"}],\"role\":\"model\"},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":100,\"cachedContentTokenCount\":40,\"candidatesTokenCount\":2,\"thoughtsTokenCount\":3}}\r\n\r\n",
    );

    const FIREWORKS_REQUEST: &[u8] = b"{\"model\":\"accounts/fireworks/models/kimi-k3\",\n \"messages\":[{\"role\":\"system\",\"content\":\"SECRET\"},{\"role\":\"user\",\"content\":\"q\"}],\"tools\":[],\"stream\":true}";

    const FIREWORKS_SSE: &str = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"SECRET\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    );

    type Fixture = (&'static str, Family, Option<&'static str>, &'static [u8], &'static str);

    fn fixtures() -> [Fixture; 8] {
        let anthropic =
            |name, response| (name, Family::Anthropic, None, ANTHROPIC_REQUEST, response);
        [
            anthropic("anthropic sse", ANTHROPIC_SSE),
            anthropic("anthropic json", ANTHROPIC_JSON),
            anthropic("anthropic error", ANTHROPIC_ERROR),
            anthropic("anthropic empty", ""),
            ("not json", Family::Anthropic, None, b"not json SECRET", ANTHROPIC_SSE),
            ("openai sse", Family::Openai, None, OPENAI_REQUEST, OPENAI_SSE),
            ("gemini sse", Family::Google, Some("gemini-2.5-pro"), GEMINI_REQUEST, GEMINI_SSE),
            ("fireworks sse", Family::Fireworks, None, FIREWORKS_REQUEST, FIREWORKS_SSE),
        ]
    }

    fn ids() -> BatchIds {
        BatchIds {
            trace: "trace".into(),
            generation: "generation".into(),
            trace_event: "trace-event".into(),
            generation_event: "generation-event".into(),
            now: "2026-11-05T00:00:00+00:00".into(),
        }
    }

    fn capture(family: Family, model: Option<String>, request: Option<Value>) -> TraceCapture {
        TraceCapture {
            family,
            session_id: Some(SESSION.into()),
            account_id: "account".into(),
            model,
            request,
            request_redacted: false,
            response: Vec::new(),
            response_summary: None,
            outbound_scrub: None,
        }
    }

    /// What the gateway posted when it buffered and parsed both bodies.
    fn buffered_trace(
        family: Family,
        path_model: Option<&str>,
        request: &[u8],
        response: &[u8],
    ) -> String {
        let parsed = serde_json::from_slice::<Value>(request).ok();
        let model = parsed
            .as_ref()
            .and_then(|r| r.get("model"))
            .and_then(Value::as_str)
            .or(path_model)
            .map(str::to_owned);
        let capture =
            TraceCapture { response: response.to_vec(), ..capture(family, model, parsed) };
        ingestion_batch(trace_payload(capture), false, &ids()).to_string()
    }

    /// What it posts when the request streams and the response is digested.
    fn streamed_trace(
        family: Family,
        path_model: Option<&str>,
        request: &[u8],
        response: &[u8],
        chunk: usize,
    ) -> String {
        let shape = request_shape(request);
        let model =
            shape.as_ref().and_then(|s| s.model.clone()).or_else(|| path_model.map(str::to_owned));
        let mut digest: Box<dyn ResponseDigest> =
            Box::new(TraceDigest::new(response_format(family)));
        for piece in response.chunks(chunk) {
            digest.feed(piece);
        }
        let capture = TraceCapture {
            request_redacted: true,
            response_summary: Some(digest.finish()),
            ..capture(family, model, shape.map(|s| s.summary))
        };
        ingestion_batch(trace_payload(capture), false, &ids()).to_string()
    }

    #[test]
    fn a_streamed_content_free_trace_is_byte_identical_to_the_buffered_one() {
        for (name, family, path_model, request, response) in fixtures() {
            let response = response.as_bytes();
            let golden = buffered_trace(family, path_model, request, response);
            assert!(!golden.contains("SECRET"), "{name} leaks content: {golden}");
            for chunk in [1, 2, 3, 5, 7, 64, response.len().max(1)] {
                assert_eq!(
                    streamed_trace(family, path_model, request, response, chunk),
                    golden,
                    "{name} in {chunk}-byte chunks"
                );
            }
        }
    }

    #[test]
    fn a_fireworks_trace_counts_its_tokens_and_holds_its_text_back() {
        let golden =
            buffered_trace(Family::Fireworks, None, FIREWORKS_REQUEST, FIREWORKS_SSE.as_bytes());
        let batch: Value = serde_json::from_str(&golden).unwrap();
        let generation = &batch["batch"][1]["body"];
        assert_eq!(generation["usageDetails"], json!({"input": 9, "output": 2}));
        assert_eq!(generation["output"], json!("[redacted: 6 chars]"));
    }

    #[test]
    fn a_captured_answer_goes_through_the_users_outbound_scrub() {
        let secret = format!("{}{}", "gl", "pat-abcdef0123456789ABCD");
        let answer = json!({"choices": [{"message": {"content": format!("key {secret} end")}}]});
        let traced = |outbound_scrub| {
            let capture = TraceCapture {
                response: answer.to_string().into_bytes(),
                outbound_scrub,
                ..capture(Family::Fireworks, None, None)
            };
            ingestion_batch(trace_payload(capture), true, &ids()).to_string()
        };
        assert!(traced(None).contains(&secret), "nothing asked to hold it back");
        let patterns = cctui_crypto::redact::compile(true, &[], b"fixture");
        let held = traced(Some(std::sync::Arc::new(patterns)));
        assert!(!held.contains(&secret), "{held}");
        assert!(held.contains("key [REDACTED:"), "{held}");
    }

    #[test]
    fn the_golden_anthropic_trace_keeps_shape_usage_and_lengths_only() {
        let golden =
            buffered_trace(Family::Anthropic, None, ANTHROPIC_REQUEST, ANTHROPIC_SSE.as_bytes());
        let batch: Value = serde_json::from_str(&golden).unwrap();
        let generation = &batch["batch"][1]["body"];
        assert_eq!(generation["model"], json!("claude-opus-5"));
        assert_eq!(generation["output"], json!("[redacted: 26 chars]"));
        assert_eq!(
            generation["input"],
            json!({
                "model": "claude-opus-5",
                "stream": true,
                "max_tokens": 32000,
                "temperature": 1,
                "thinking": {"type": "enabled", "budget_tokens": 31999},
                "messages_count": 3,
                "system_count": 1,
                "tools_count": 2,
                "redacted": true,
            })
        );
        assert_eq!(
            generation["usageDetails"],
            json!({
                "input": 12,
                "output": 42,
                "cache_read_input_tokens": 5000,
                "cache_creation_input_tokens": 100,
            })
        );
        assert_eq!(batch["batch"][0]["body"]["input"], generation["input"]);
    }
}
