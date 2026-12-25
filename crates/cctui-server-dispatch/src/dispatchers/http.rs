//! Forwards a [`DispatchSpec`] to an external dispatcher endpoint over HTTP.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::{DispatchError, DispatchHandle, DispatchSpec, Dispatcher};

/// The run a dispatch belongs to: equal for repeats of one dispatch, though
/// each carries a fresh `session_id`.
///
/// A header and not a body field, so an endpoint that refuses fields it does
/// not know keeps working.
const DEDUP_HEADER: &str = "X-CCTUI-Dedup-Key";

/// A bearer token read at each dispatch, so a rotation lands on the next one
/// (`cctui_secrets::Secret::subscribe`).
pub type Token = watch::Receiver<Arc<str>>;

pub struct HttpDispatcher {
    id: String,
    url: String,
    token: Option<Token>,
    client: reqwest::Client,
}

#[derive(Serialize)]
struct DispatchBody<'a> {
    session_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_url: Option<&'a str>,
    payload: &'a serde_json::Value,
}

#[derive(Deserialize)]
struct DispatchReply {
    handle: String,
    #[serde(default)]
    namespace: Option<String>,
    /// Dispatch outcome (`dispatched` / `deduplicated` / `redispatched`).
    /// Absent from older dispatchers, so default to `None` and let the route
    /// fall back.
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    queue_position: Option<u32>,
    #[serde(default)]
    exposure: Option<cctui_proto::api::DispatchExposure>,
}

/// Hashed, since the caller's own id may hold bytes a header cannot carry.
fn dedup_value(spec: &DispatchSpec<'_>) -> String {
    let key = spec.dedup_key.filter(|k| !k.is_empty()).unwrap_or(spec.session_id);
    cctui_server_kernel::auth::sha256_hex(key)
}

impl HttpDispatcher {
    /// Only a request that never reached the endpoint placed nothing; after
    /// that the worker may have started, whatever became of the answer.
    fn send_error(&self, e: &reqwest::Error) -> DispatchError {
        let msg = format!("POST {}: {e}", self.url);
        if e.is_connect() || e.is_builder() {
            DispatchError::Backend(msg)
        } else {
            DispatchError::Unconfirmed(msg)
        }
    }

    pub fn new(
        id: impl Into<String>,
        url: impl Into<String>,
        token: Option<String>,
        client: reqwest::Client,
    ) -> Self {
        Self::reloadable(id, url, token.map(|t| watch::channel(Arc::from(t)).1), client)
    }

    #[must_use]
    pub fn reloadable(
        id: impl Into<String>,
        url: impl Into<String>,
        token: Option<Token>,
        client: reqwest::Client,
    ) -> Self {
        Self { id: id.into(), url: url.into(), token, client }
    }
}

#[async_trait]
impl Dispatcher for HttpDispatcher {
    fn id(&self) -> &str {
        &self.id
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %spec.session_id))]
    async fn dispatch(&self, spec: &DispatchSpec<'_>) -> Result<DispatchHandle, DispatchError> {
        let body = DispatchBody {
            session_id: spec.session_id,
            timeout_minutes: spec.timeout_minutes,
            reply_url: spec.reply_url,
            payload: spec.payload,
        };

        let mut builder =
            self.client.post(&self.url).header(DEDUP_HEADER, dedup_value(spec)).json(&body);
        if let Some(token) = &self.token {
            let current = token.borrow().clone();
            builder = builder.bearer_auth(current);
        }
        let resp = builder.send().await.map_err(|e| self.send_error(&e))?;

        let status = resp.status();
        if !status.is_success() {
            let detail = resp.text().await.unwrap_or_default();
            let msg = format!("dispatcher returned {status}: {detail}");
            return Err(match status {
                reqwest::StatusCode::BAD_REQUEST => DispatchError::InvalidIntent(msg),
                reqwest::StatusCode::GATEWAY_TIMEOUT => DispatchError::Unconfirmed(msg),
                _ => DispatchError::Backend(msg),
            });
        }

        let reply: DispatchReply = resp
            .json()
            .await
            .map_err(|e| DispatchError::Unconfirmed(format!("decoding dispatcher reply: {e}")))?;

        Ok(DispatchHandle {
            handle: reply.handle,
            namespace: reply.namespace,
            status: reply.status,
            queue_position: reply.queue_position,
            exposure: reply.exposure,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::http::HeaderMap;
    use cctui_proto::api::{DispatchExposure, HumanGate};

    use super::{DispatchSpec, Dispatcher, HttpDispatcher};

    #[tokio::test]
    async fn a_rotated_token_is_sent_from_the_next_dispatch_on() {
        cctui_server_kernel::client::install_crypto_provider();
        let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel::<String>();
        let app = axum::Router::new().route(
            "/dispatch",
            axum::routing::post(move |headers: HeaderMap| {
                let auth = headers["authorization"].to_str().unwrap_or_default().to_owned();
                seen_tx.send(auth).unwrap();
                async { axum::Json(serde_json::json!({ "handle": "job/w" })) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/dispatch", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (rotate, token) = tokio::sync::watch::channel(Arc::<str>::from("tok-v1"));
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let dispatcher = HttpDispatcher::reloadable("remote", url, Some(token), client);
        let payload = serde_json::json!({});
        let spec = DispatchSpec {
            session_id: "s",
            timeout_minutes: None,
            reply_url: None,
            dedup_key: None,
            payload: &payload,
        };

        dispatcher.dispatch(&spec).await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), "Bearer tok-v1");
        rotate.send_replace(Arc::from("tok-v2"));
        dispatcher.dispatch(&spec).await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), "Bearer tok-v2");
        server.abort();
    }

    #[test]
    fn a_reply_carries_the_profile_exposure_when_the_dispatcher_reports_it() {
        let reply: super::DispatchReply = serde_json::from_value(serde_json::json!({
            "handle": "job/w-1",
            "exposure": {
                "untrusted_input": true,
                "sensitive_data": true,
                "outward": true,
                "human_gate": "outward_held_for_approval"
            }
        }))
        .unwrap();
        assert_eq!(
            reply.exposure,
            Some(DispatchExposure {
                untrusted_input: true,
                sensitive_data: true,
                outward: true,
                human_gate: Some(HumanGate::OutwardHeldForApproval),
            })
        );
        let older: super::DispatchReply =
            serde_json::from_value(serde_json::json!({ "handle": "job/w-1" })).unwrap();
        assert!(older.exposure.is_none());
    }
}
