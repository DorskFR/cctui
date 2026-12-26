//! Pluggable execution targets for prepared dispatches.
//!
//! Enrolled executors receive correlated WebSocket frames. The HTTP implementation
//! forwards to the existing operator-configured external endpoint.

use async_trait::async_trait;

pub mod enrolled;
pub mod http;

#[derive(Debug, Clone)]
pub struct DispatchHandle {
    pub handle: String,
    pub namespace: Option<String>,
    /// `None` falls back to `"dispatched"`. Also `deduplicated` (an in-flight
    /// Job will call back) and `redispatched` (a terminal Job was recreated).
    pub status: Option<String>,
    /// 1-based place in the dispatcher's queue while held back.
    pub queue_position: Option<u32>,
    pub exposure: Option<cctui_proto::api::DispatchExposure>,
}

/// Built by the route from a [`cctui_proto::api::DispatchRequest`].
pub struct DispatchSpec<'a> {
    pub session_id: &'a str,
    pub timeout_minutes: Option<u32>,
    /// A bearer capability; do not log.
    pub reply_url: Option<&'a str>,
    /// Hashed into the worker Job name; `None` ⇒ derived from `session_id`.
    pub dedup_key: Option<&'a str>,
    /// Forwarded verbatim to the runtime.
    pub payload: &'a serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("unknown dispatcher: {0}")]
    UnknownDispatcher(String),
    #[error("intent validation failed: {0}")]
    InvalidIntent(String),
    #[error("backend error: {0}")]
    Backend(String),
    /// The dispatcher received the dispatch but its reply never came: the
    /// worker may or may not start.
    #[error("dispatch outcome unknown: {0}")]
    Unconfirmed(String),
    #[error("operation not supported by dispatcher: {0}")]
    Unsupported(String),
}

/// No impl reports a live status yet (the webhook treats `Unsupported` as `Wait`).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum HandleStatus {
    Running,
    /// Created but held back: by the dispatcher's concurrency cap, or for what
    /// the text names.
    Queued(Option<String>),
    Complete,
    /// Carries the dispatcher's human reason, surfaced in the webhook `error`.
    Failed(Option<String>),
    /// Already GC'd or never created.
    Gone,
}

#[async_trait]
pub trait Dispatcher: Send + Sync {
    /// Matches `DispatchRequest::dispatcher`.
    fn id(&self) -> &str;

    /// The returned handle is opaque and persisted beside the session row.
    async fn dispatch(&self, spec: &DispatchSpec<'_>) -> Result<DispatchHandle, DispatchError>;

    /// [`Self::dispatch`] sent under `request_id`, the key a late or replayed
    /// reply is reconciled by.
    async fn dispatch_tracked(
        &self,
        spec: &DispatchSpec<'_>,
        _request_id: uuid::Uuid,
    ) -> Result<DispatchHandle, DispatchError> {
        self.dispatch(spec).await
    }

    #[allow(dead_code)]
    async fn status(&self, handle: &str) -> Result<HandleStatus, DispatchError> {
        Err(DispatchError::Unsupported(format!("status({handle})")))
    }

    /// [`Self::status`] plus how a failed worker's container ended, where
    /// the dispatcher reports it.
    async fn status_detail(
        &self,
        handle: &str,
    ) -> Result<(HandleStatus, Option<cctui_proto::api::WorkerExit>), DispatchError> {
        Ok((self.status(handle).await?, None))
    }

    #[allow(dead_code)]
    async fn cancel(&self, handle: &str) -> Result<(), DispatchError> {
        Err(DispatchError::Unsupported(format!("cancel({handle})")))
    }
}

/// Resolves dispatcher id strings to the env-configured in-process impls.
pub struct Registry {
    dispatchers: std::collections::HashMap<String, std::sync::Arc<dyn Dispatcher>>,
    hold: std::time::Duration,
}

impl Registry {
    #[must_use]
    pub fn new() -> Self {
        Self { dispatchers: std::collections::HashMap::new(), hold: enrolled::DISPATCH_HOLD }
    }

    #[must_use]
    pub fn with(mut self, d: std::sync::Arc<dyn Dispatcher>) -> Self {
        self.dispatchers.insert(d.id().to_owned(), d);
        self
    }

    /// How long an enrolled dispatcher's dispatch waits for it to reconnect.
    #[must_use]
    pub const fn with_hold(mut self, hold: std::time::Duration) -> Self {
        self.hold = hold;
        self
    }

    #[must_use]
    pub const fn hold(&self) -> std::time::Duration {
        self.hold
    }

    pub fn get(&self, id: &str) -> Result<std::sync::Arc<dyn Dispatcher>, DispatchError> {
        self.dispatchers
            .get(id)
            .cloned()
            .ok_or_else(|| DispatchError::UnknownDispatcher(id.to_owned()))
    }

    #[must_use]
    pub fn ids(&self) -> Vec<String> {
        self.dispatchers.keys().cloned().collect()
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}
