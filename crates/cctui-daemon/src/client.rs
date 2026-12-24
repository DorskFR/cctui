//! HTTP + WS client to a cctui-server.

use cctui_proto::api::{
    DaemonAuthRequest, DaemonAuthResponse, GatewayEnvResponse, SessionImageUploadResponse,
    TokenValidResponse,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::counters::{BandwidthCounters, Subsystem};

#[derive(Debug, Clone)]
pub struct ServerClient {
    base_url: String,
    http: reqwest::Client,
    counters: BandwidthCounters,
}

#[derive(Debug, Serialize)]
struct EnrollBody<'a> {
    hostname: &'a str,
    /// Machine kind. Omitted for `persistent` so older servers that
    /// don't know the field are unaffected; sent as `ephemeral` for worker pods.
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    permanent: bool,
}

#[derive(Debug, Deserialize)]
pub struct EnrollResponse {
    pub machine_id: Uuid,
    pub machine_key: String,
    #[serde(default)]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// `GET /api/v1/machines/{id}/status`: connectivity snapshot used
/// by remote enroll to verify the freshly installed daemon actually joined
/// the fleet.
#[derive(Debug, Deserialize)]
pub struct MachineStatus {
    pub machine_id: Uuid,
    pub name: String,
    pub connected: bool,
    pub liveness: String,
    pub revoked: bool,
}

/// `daemon_auth` rejected with 401/403: the machine key is bad or revoked,
/// so retrying can never succeed. Every other failure is transient.
#[derive(Debug)]
pub struct AuthRejected {
    pub status: reqwest::StatusCode,
    pub body: String,
}

impl std::fmt::Display for AuthRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "daemon_auth rejected ({}): {}", self.status, self.body)
    }
}

impl std::error::Error for AuthRejected {}

/// The limits endpoint refused to answer.
#[derive(Debug)]
pub struct LimitsUnavailable {
    pub status: reqwest::StatusCode,
    pub reason: String,
}

impl LimitsUnavailable {
    /// The server does not know the session yet: its registration is still
    /// in flight.
    #[must_use]
    pub fn unregistered(&self) -> bool {
        self.status == reqwest::StatusCode::NOT_FOUND && self.reason == "calling session not found"
    }
}

impl std::fmt::Display for LimitsUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CctuiUsage unavailable ({}): {}", self.status, self.reason)
    }
}

impl std::error::Error for LimitsUnavailable {}

/// Bounds every server call so a stalled server or network fails the call
/// instead of parking its caller forever (a launch would never be accepted or
/// refused).
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Uploads and blob fetches move up to tens of MiB over slow links.
pub const TRANSFER_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(10);
/// Voice notes wait on server-side speech synthesis.
const SPEAK_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(2);

impl ServerClient {
    #[must_use]
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_timeouts(base_url, CONNECT_TIMEOUT, REQUEST_TIMEOUT)
    }

    /// [`Self::new`] with explicit bounds; `request` is the whole-call default
    /// that long transfers override per request.
    #[must_use]
    pub fn with_timeouts(
        base_url: impl Into<String>,
        connect: std::time::Duration,
        request: std::time::Duration,
    ) -> Self {
        crate::install_crypto_provider();
        let http = reqwest::Client::builder()
            .connect_timeout(connect)
            .timeout(request)
            .build()
            .expect("daemon http client");
        Self { base_url: base_url.into(), http, counters: BandwidthCounters::new() }
    }

    /// Attach shared bandwidth counters so blob/image PUT bodies are accounted
    /// under [`Subsystem::BlobPut`].
    #[must_use]
    pub fn with_counters(mut self, counters: BandwidthCounters) -> Self {
        self.counters = counters;
        self
    }

    #[must_use]
    pub fn counters(&self) -> BandwidthCounters {
        self.counters.clone()
    }

    /// The server this daemon is enrolled with, without its trailing slash.
    /// The update hook needs it to build its own health-probe and report URLs.
    #[must_use]
    pub fn base_url(&self) -> &str {
        self.base_url.trim_end_matches('/')
    }

    /// A clone of the pooled HTTP client, for callers that need to issue their
    /// own requests to the server (the update hook's probe/report loop).
    #[must_use]
    pub fn http(&self) -> reqwest::Client {
        self.http.clone()
    }

    pub async fn enroll(
        &self,
        user_token: &str,
        hostname: &str,
        kind: Option<&str>,
        permanent: bool,
    ) -> anyhow::Result<EnrollResponse> {
        let url = format!("{}/api/v1/enroll", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(user_token)
            .json(&EnrollBody { hostname, kind, permanent })
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if permanent && status == reqwest::StatusCode::FORBIDDEN {
                anyhow::bail!("the server refused a permanent key ({status}): {text}");
            }
            anyhow::bail!("enroll failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn machine_status(
        &self,
        user_token: &str,
        machine_id: Uuid,
    ) -> anyhow::Result<MachineStatus> {
        let url =
            format!("{}/api/v1/machines/{machine_id}/status", self.base_url.trim_end_matches('/'));
        let resp = self.http.get(&url).bearer_auth(user_token).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("machine_status failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn daemon_auth(&self, machine_key: &str) -> anyhow::Result<DaemonAuthResponse> {
        let url = format!("{}/api/v1/daemon/auth", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .json(&DaemonAuthRequest { machine_key: machine_key.into() })
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN)
            {
                return Err(AuthRejected { status, body: text }.into());
            }
            anyhow::bail!("daemon_auth failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    /// Pull a session's gateway-routing env from the server's durable
    /// `sessions.account_id` binding. Called by the claude adapter's
    /// launch chokepoint on every worker (re)launch so the gateway credential is
    /// re-derived from the DB rather than relying on volatile process/in-memory
    /// state surviving a daemon / claude-daemon restart or a session-id rotation.
    pub async fn gateway_env(
        &self,
        machine_key: &str,
        session_id: &str,
    ) -> anyhow::Result<GatewayEnvResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/gateway-env?rules=true",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.get(&url).bearer_auth(machine_key).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("gateway_env failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    pub async fn launch_context(
        &self,
        machine_key: &str,
        session_id: &str,
    ) -> anyhow::Result<cctui_proto::api::LaunchContextResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/context?rules=true",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.get(&url).bearer_auth(machine_key).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("launch_context failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    /// Ask the server to spawn a `CctuiAgent` child of `session_id`. The server
    /// decides whether the calling session is permitted to spawn it; a refusal
    /// comes back as a non-2xx whose body is the reason to show the model.
    pub async fn spawn_child(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::SpawnChildRequest,
    ) -> anyhow::Result<cctui_proto::api::SpawnChildResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/spawn-child",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("CctuiAgent refused: {reason}");
        }
        Ok(resp.json().await?)
    }

    /// `GET /api/v1/daemon/sessions/{id}/peers` — the `CctuiPeers` roster.
    pub async fn peers(
        &self,
        machine_key: &str,
        session_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/peers",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.get(&url).bearer_auth(machine_key).send().await?;
        Self::peer_json(resp, "CctuiPeers").await
    }

    /// `POST /api/v1/daemon/sessions/{id}/message-peer` — the `CctuiSend` relay.
    pub async fn message_peer(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::PeerMessageRequest,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/message-peer",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        Self::peer_json(resp, "CctuiSend").await
    }

    /// `POST /api/v1/daemon/sessions/{id}/room` — the `CctuiRoom` relay.
    pub async fn room(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::RoomToolRequest,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/room",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        Self::peer_json(resp, "CctuiRoom").await
    }

    /// `GET /api/v1/daemon/sessions/{id}/peer-conversation` — `CctuiHistory`.
    pub async fn peer_conversation(
        &self,
        machine_key: &str,
        session_id: &str,
        query: &[(&str, String)],
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/peer-conversation",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.get(&url).bearer_auth(machine_key).query(query).send().await?;
        Self::peer_json(resp, "CctuiHistory").await
    }

    /// The server's `{"error": …}` body is the refusal reason the model must
    /// see; anything else is passed through verbatim.
    async fn peer_json(resp: reqwest::Response, tool: &str) -> anyhow::Result<serde_json::Value> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp.json().await?);
        }
        let text = resp.text().await.unwrap_or_default();
        let reason = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
            .unwrap_or(text);
        anyhow::bail!("{tool} refused ({status}): {reason}");
    }

    /// `Some`: the message was held, with the text that tells the caller why.
    pub async fn message_child(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::MessageChildRequest,
    ) -> anyhow::Result<Option<String>> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/message-child",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("CctuiAgent refused: {reason}");
        }
        let reply: serde_json::Value = resp.json().await.unwrap_or_default();
        Ok(reply.get("held").and_then(serde_json::Value::as_str).map(str::to_owned))
    }

    pub async fn archive_child(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::ArchiveChildRequest,
    ) -> anyhow::Result<cctui_proto::api::ArchiveChildResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/archive-child",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        Ok(serde_json::from_value(Self::peer_json(resp, "CctuiAgentArchive").await?)?)
    }

    pub async fn answer_child(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::AnswerChildRequest,
    ) -> anyhow::Result<()> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/answer-child",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        Self::peer_json(resp, "CctuiAgentAnswer").await.map(|_| ())
    }

    pub async fn detach_child(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::DetachChildRequest,
    ) -> anyhow::Result<()> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/detach-child",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        Self::peer_json(resp, "CctuiAgentDetach").await.map(|_| ())
    }

    /// `POST /api/v1/daemon/sessions/{child}/child-completion` — hand a child's
    /// finished turn to its parent as a turn of its own. `Err` is transient and
    /// worth a retry; a refusal (`Ok(Some(reason))`) never will succeed.
    pub async fn child_completion(
        &self,
        machine_key: &str,
        child_id: &str,
        text: &str,
    ) -> anyhow::Result<Option<String>> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/child-completion",
            self.base_url.trim_end_matches('/'),
            child_id,
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(machine_key)
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(None);
        }
        let reason = resp.text().await.unwrap_or_default();
        if status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Ok(Some(format!("{status}: {reason}")));
        }
        anyhow::bail!("child completion not delivered ({status}): {reason}");
    }

    /// The limits that apply to `session_id` itself: its pinned account, that
    /// account's usage windows, the caps in force (including the session's own
    /// `CctuiAgent` dollar budget) and a per-model allow decision.
    ///
    /// Returned as raw JSON so the daemon does not have to track the server's
    /// soft-limit types. Fails soft server-side: an empty usage cache yields
    /// `stale: true` and an allowing decision rather than an error.
    pub async fn session_limits(
        &self,
        machine_key: &str,
        session_id: &str,
        model: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/limits",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let mut req = self.http.get(&url).bearer_auth(machine_key);
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
            req = req.query(&[("model", model)]);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            return Err(LimitsUnavailable { status, reason }.into());
        }
        Ok(resp.json().await?)
    }

    /// Synthesize `text` into a voice note posted in the session's conversation.
    pub async fn speak(
        &self,
        machine_key: &str,
        session_id: &str,
        text: &str,
        voice: Option<&str>,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/voice-notes",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(machine_key)
            .json(&serde_json::json!({ "text": text, "voice": voice }))
            .timeout(SPEAK_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("CctuiSpeak failed ({status}): {reason}");
        }
        Ok(resp.json().await?)
    }

    /// Add one item to the session's user-action list, or tick one by id.
    ///
    /// The server answers the whole list either way — including a rejection,
    /// which arrives as `UserActionResult::error` rather than an HTTP failure, so
    /// the model always sees the true state.
    pub async fn user_action_call(
        &self,
        machine_key: &str,
        session_id: &str,
        path: &str,
        body: &serde_json::Value,
    ) -> anyhow::Result<cctui_proto::api::UserActionResult> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/user-actions{}",
            self.base_url.trim_end_matches('/'),
            session_id,
            path,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("user action list unavailable ({status}): {reason}");
        }
        Ok(resp.json().await?)
    }

    /// A refused timer is the reply's `error`, not an HTTP failure.
    pub async fn timer_call(
        &self,
        machine_key: &str,
        session_id: &str,
        body: &serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/timer",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("timer not set ({status}): {reason}");
        }
        Ok(resp.json().await?)
    }

    /// A refused declaration is `DeclareOutcomeResult::error`, not an HTTP failure.
    pub async fn outcome_call(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::outcome::DeclareOutcomeRequest,
    ) -> anyhow::Result<cctui_proto::api::outcome::DeclareOutcomeResult> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/outcome",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("outcome not recorded ({status}): {reason}");
        }
        Ok(resp.json().await?)
    }

    /// Relay one `CctuiContext` call; the server acts as the session's owner.
    pub async fn context_call(
        &self,
        machine_key: &str,
        session_id: &str,
        req: &cctui_proto::api::context::ContextToolRequest,
    ) -> anyhow::Result<cctui_proto::api::context::ContextToolResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/context",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self.http.post(&url).bearer_auth(machine_key).json(req).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let reason = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned))
                .unwrap_or(text);
            anyhow::bail!("context unavailable ({status}): {reason}");
        }
        Ok(resp.json().await?)
    }

    /// Ask whether the session token a trusted worker was launched with still
    /// resolves at the gateway. `token_hash` is the sha256 hex of the
    /// token — the token itself never travels on this call. `Err` covers both
    /// network failures and non-200 responses; the caller MUST treat `Err` as
    /// "unknown" (no heal), never as invalid — the heal kill is destructive.
    pub async fn session_token_valid(
        &self,
        machine_key: &str,
        session_id: &str,
        token_hash: &str,
    ) -> anyhow::Result<TokenValidResponse> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/token-valid",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let resp = self
            .http
            .get(&url)
            .query(&[("hash", token_hash)])
            .bearer_auth(machine_key)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("session_token_valid failed ({status}): {text}");
        }
        Ok(resp.json().await?)
    }

    /// Upload an agent-posted image blob the daemon detected as a
    /// marker in an assistant message. Raw bytes body; the server sniffs the
    /// media type from magic bytes and dedups by sha256. Returns the stored blob
    /// id the caller rewrites into a `cctui-img://<id>` marker.
    pub async fn upload_session_image(
        &self,
        machine_key: &str,
        session_id: &str,
        bytes: Vec<u8>,
        media_type: &str,
    ) -> anyhow::Result<String> {
        let url = format!(
            "{}/api/v1/daemon/sessions/{}/images",
            self.base_url.trim_end_matches('/'),
            session_id,
        );
        let len = bytes.len() as u64;
        let resp = self
            .http
            .post(&url)
            .bearer_auth(machine_key)
            .header(reqwest::header::CONTENT_TYPE, media_type)
            .body(bytes)
            .timeout(TRANSFER_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("upload_session_image failed ({status}): {text}");
        }
        self.counters.add(Subsystem::BlobPut, len);
        let parsed: SessionImageUploadResponse = resp.json().await?;
        Ok(parsed.image_id)
    }

    /// Upload a content-addressed blob: raw bytes keyed by their
    /// sha256 hex. Idempotent — a re-PUT of an already-stored hash is a cheap
    /// 200/204. `media_type` sets the `Content-Type` when known.
    pub async fn put_blob(
        &self,
        machine_key: &str,
        hash: &str,
        bytes: Vec<u8>,
        media_type: Option<&str>,
    ) -> anyhow::Result<()> {
        let url = format!("{}/api/v1/daemon/blobs/{}", self.base_url.trim_end_matches('/'), hash);
        let len = bytes.len() as u64;
        let mut req =
            self.http.put(&url).bearer_auth(machine_key).body(bytes).timeout(TRANSFER_TIMEOUT);
        if let Some(mt) = media_type {
            req = req.header(reqwest::header::CONTENT_TYPE, mt);
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("put_blob failed ({status}): {text}");
        }
        self.counters.add(Subsystem::BlobPut, len);
        Ok(())
    }

    /// Daemon WS URL. The machine key rides an `Authorization: Bearer` header
    /// ([`daemon_ws_request`]), not the query string, to keep it out of
    /// proxy/ingress access logs.
    #[must_use]
    pub fn daemon_ws_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        let ws_base = base.replacen("http://", "ws://", 1).replacen("https://", "wss://", 1);
        format!("{ws_base}/api/v1/daemon/ws")
    }
}

/// `scheme://host[:port]` of `url`, safe to log when the path carries a token.
#[must_use]
pub fn url_origin(url: &str) -> &str {
    let host_start = url.find("://").map_or(0, |i| i + 3);
    url[host_start..].find('/').map_or(url, |i| &url[..host_start + i])
}

/// WS client request carrying the machine key in the `Authorization` header.
pub fn daemon_ws_request(
    url: &str,
    machine_key: &str,
) -> anyhow::Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = url.into_client_request()?;
    let bearer = format!("Bearer {machine_key}");
    request.headers_mut().insert(reqwest::header::AUTHORIZATION, bearer.parse()?);
    Ok(request)
}

/// Head start each connection attempt gets before the next address is tried.
const DIAL_STAGGER: std::time::Duration = std::time::Duration::from_millis(250);

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsRequest = tokio_tungstenite::tungstenite::handshake::client::Request;

/// Opens the WS of `request` over a TCP stream raced across every resolved
/// address: an address family that resolves but blackholes must not hold the
/// connect until the OS timeout.
pub async fn connect_ws(request: WsRequest) -> anyhow::Result<WsStream> {
    let uri = request.uri();
    let host = uri.host().ok_or_else(|| anyhow::anyhow!("daemon WS url has no host"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_owned();
    let port = uri
        .port_u16()
        .or_else(|| match uri.scheme_str() {
            Some("wss") => Some(443),
            Some("ws") => Some(80),
            _ => None,
        })
        .ok_or_else(|| anyhow::anyhow!("daemon WS url has no usable scheme"))?;
    let addrs: Vec<std::net::SocketAddr> =
        tokio::net::lookup_host((host.as_str(), port)).await?.collect();
    let stream = race_connect(interleave_families(addrs), DIAL_STAGGER).await?;
    let (ws, _) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, None, None).await?;
    Ok(ws)
}

/// Alternates address families, starting with the resolver's first choice.
fn interleave_families(addrs: Vec<std::net::SocketAddr>) -> Vec<std::net::SocketAddr> {
    let first_v6 = addrs.first().is_some_and(std::net::SocketAddr::is_ipv6);
    let (v6, v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(std::net::SocketAddr::is_ipv6);
    let (mut first, mut second) =
        if first_v6 { (v6.into_iter(), v4.into_iter()) } else { (v4.into_iter(), v6.into_iter()) };
    let mut out = Vec::with_capacity(first.len() + second.len());
    loop {
        match (first.next(), second.next()) {
            (None, None) => return out,
            (a, b) => out.extend(a.into_iter().chain(b)),
        }
    }
}

/// Connects to the first of `addrs` that answers. A new attempt starts every
/// `stagger`, or at once when one fails; earlier attempts keep running.
async fn race_connect(
    addrs: Vec<std::net::SocketAddr>,
    stagger: std::time::Duration,
) -> std::io::Result<tokio::net::TcpStream> {
    use futures_util::StreamExt as _;
    use futures_util::stream::FuturesUnordered;
    let mut pending = addrs.into_iter();
    let mut attempts = FuturesUnordered::new();
    let mut last_err = None;
    loop {
        if attempts.is_empty() {
            let Some(addr) = pending.next() else {
                return Err(last_err.unwrap_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, "no address resolved")
                }));
            };
            attempts.push(tokio::net::TcpStream::connect(addr));
        }
        tokio::select! {
            Some(res) = attempts.next() => match res {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    last_err = Some(err);
                    if let Some(addr) = pending.next() {
                        attempts.push(tokio::net::TcpStream::connect(addr));
                    }
                }
            },
            () = tokio::time::sleep(stagger), if !pending.as_slice().is_empty() => {
                if let Some(addr) = pending.next() {
                    attempts.push(tokio::net::TcpStream::connect(addr));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_enroll_reply_reads_the_key_expiry_and_tolerates_an_older_server() {
        let id = "00000000-0000-0000-0000-000000000001";
        let old = format!(r#"{{"machine_id":"{id}","machine_key":"k","server_version":"x"}}"#);
        let parsed: EnrollResponse = serde_json::from_str(&old).unwrap();
        assert_eq!(parsed.expires_at, None);
        let new = format!(
            r#"{{"machine_id":"{id}","machine_key":"k","expires_at":"2027-01-02T03:04:05Z"}}"#
        );
        let parsed: EnrollResponse = serde_json::from_str(&new).unwrap();
        assert_eq!(parsed.expires_at.map(|at| at.timestamp()), Some(1_798_859_045));
    }

    fn addr(s: &str) -> std::net::SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn families_alternate_from_the_resolvers_first_choice() {
        let got = interleave_families(vec![
            addr("[2001:db8::1]:443"),
            addr("[2001:db8::2]:443"),
            addr("192.0.2.1:443"),
        ]);
        assert_eq!(
            got,
            [addr("[2001:db8::1]:443"), addr("192.0.2.1:443"), addr("[2001:db8::2]:443")]
        );
        let v4_first = interleave_families(vec![addr("192.0.2.1:443"), addr("[2001:db8::1]:443")]);
        assert_eq!(v4_first, [addr("192.0.2.1:443"), addr("[2001:db8::1]:443")]);
    }

    #[tokio::test]
    async fn a_blackholed_first_address_falls_back_to_the_next() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        let started = std::time::Instant::now();
        let stream = race_connect(
            vec![addr("[100::1]:9"), addr("192.0.2.1:9"), live],
            std::time::Duration::from_millis(50),
        )
        .await
        .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), live);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_refused_address_moves_on_without_waiting_for_the_stagger() {
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused = dead.local_addr().unwrap();
        drop(dead);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        let stream =
            race_connect(vec![refused, live], std::time::Duration::from_mins(1)).await.unwrap();
        assert_eq!(stream.peer_addr().unwrap(), live);
    }

    #[tokio::test]
    async fn every_address_failing_reports_the_last_error() {
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused = dead.local_addr().unwrap();
        drop(dead);
        assert!(race_connect(vec![refused], std::time::Duration::from_millis(10)).await.is_err());
        assert!(race_connect(Vec::new(), std::time::Duration::from_millis(10)).await.is_err());
    }

    async fn serve_put(status: &'static str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(status.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });
        format!("http://{addr}")
    }

    #[test]
    fn daemon_ws_url_has_no_token_query() {
        let client = ServerClient::new("https://cctui.example.com/");
        let url = client.daemon_ws_url();
        assert_eq!(url, "wss://cctui.example.com/api/v1/daemon/ws");
        assert!(!url.contains("token"));
    }

    #[test]
    fn url_origin_drops_the_path() {
        assert_eq!(url_origin("wss://guard:15003/tok3n/api/v1/daemon/ws"), "wss://guard:15003");
        assert_eq!(url_origin("https://cctui.example.com"), "https://cctui.example.com");
        assert_eq!(url_origin("guard:15003/tok3n"), "guard:15003");
    }

    #[test]
    fn daemon_ws_request_carries_bearer_machine_key() {
        let request =
            daemon_ws_request("wss://cctui.example.com/api/v1/daemon/ws", "mkey-123").unwrap();
        let auth = request.headers().get(reqwest::header::AUTHORIZATION).unwrap();
        assert_eq!(auth, "Bearer mkey-123");
    }

    #[tokio::test]
    async fn put_blob_accounts_body_bytes_under_blob_put() {
        let url = serve_put("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
        let counters = BandwidthCounters::new();
        let client = ServerClient::new(url).with_counters(counters.clone());
        client.put_blob("mkey", "abc123", vec![7u8; 512], Some("image/png")).await.unwrap();
        assert_eq!(counters.summary().blob_put, 512);
    }
}
