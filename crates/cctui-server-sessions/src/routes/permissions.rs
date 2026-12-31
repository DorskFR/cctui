use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};
use cctui_proto::ws::ServerEvent;
use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::RwLock;

use crate::auth::AuthContext;
use crate::context::SessionsContext;

// --- Permission store (in-memory) ---

#[derive(Debug, Clone)]
pub struct PendingPermission {
    pub session_id: String,
    pub request_id: String,
    pub tool_name: String,
    pub description: String,
    pub input_preview: String,
    pub options: Vec<cctui_proto::adapter::PermissionChoice>,
    pub received_at: DateTime<Utc>,
}

/// A live `AskUserQuestion` the agent is currently blocked on.
///
/// Held authoritatively per session so it can be replayed to any client that
/// (re)subscribes — unlike the original fire-and-forget broadcast, which was
/// lost forever if no client happened to be listening when it went out.
#[derive(Debug, Clone)]
pub struct PendingAsk {
    pub session_id: String,
    pub question: String,
    pub questions: Option<serde_json::Value>,
    pub preamble: Option<String>,
    pub prompt_id: Option<String>,
    pub received_at: DateTime<Utc>,
}

/// A live `ExitPlanMode` plan-approval prompt the agent is blocked on.
/// Held authoritatively per session so it can be replayed to a
/// (re)subscribing client, exactly like [`PendingAsk`].
#[derive(Debug, Clone)]
pub struct PendingPlan {
    pub session_id: String,
    pub plan: String,
    pub preamble: Option<String>,
    pub prompt_id: Option<String>,
    pub received_at: DateTime<Utc>,
}

/// Outcome of [`PermissionStore::record_session_decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDecision {
    Recorded,
    /// No permission with this ID is pending in the named session.
    Unknown,
    /// The request belongs to a different session; nothing was recorded.
    Foreign,
}

/// `(session_id, request_id)`: agents pick their own request ids, so two
/// sessions can use the same one.
type RequestKey = (String, String);

pub struct PermissionStore {
    /// Pending requests waiting for TUI decision: `request_id` → entry.
    /// Populated by the daemon-WS path when an adapter forwards a
    /// `PermissionRequest`; consumed by `record_decision` when a client
    /// responds via the TUI WS.
    pending: HashMap<RequestKey, PendingPermission>,
    dispatching: HashSet<RequestKey>,
    /// Live `AskUserQuestion` prompts, keyed by `session_id` (a session has at
    /// most one open ask form). Populated on `AskQuestion`, dropped on
    /// `AskResolved`; replayed to (re)subscribing clients so a prompt is never
    /// lost to a momentary unsubscribe.
    asks: HashMap<String, PendingAsk>,
    /// Live `ExitPlanMode` plan prompts, keyed by `session_id`.
    /// Populated on `PlanRequest`, dropped on `PlanResolved`; replayed to
    /// (re)subscribing clients like `asks`.
    plans: HashMap<String, PendingPlan>,
    /// When each answered request was settled, kept until the database has
    /// caught up.
    decisions: HashMap<RequestKey, DateTime<Utc>>,
}

impl PermissionStore {
    #[must_use]
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            dispatching: HashSet::new(),
            asks: HashMap::new(),
            plans: HashMap::new(),
            decisions: HashMap::new(),
        }
    }

    #[must_use]
    pub fn shared() -> SharedPermissionStore {
        Arc::new(RwLock::new(Self::new()))
    }

    /// Insert a fresh pending request. Called by the daemon-WS path when an
    /// adapter forwards an `AdapterEvent::PermissionRequest`.
    pub fn insert_request(&mut self, req: PendingPermission) {
        let key = (req.session_id.clone(), req.request_id.clone());
        if !self.dispatching.contains(&key) {
            self.pending.insert(key, req);
        }
    }

    /// Claim a request while the decision is being delivered.
    pub fn claim(&mut self, session_id: &str, request_id: &str) {
        self.record_decision(session_id, request_id);
        self.dispatching.insert((session_id.to_owned(), request_id.to_owned()));
    }

    /// Settle a request; one that is not pending is only remembered.
    pub fn record_decision(&mut self, session_id: &str, request_id: &str) {
        let key = (session_id.to_owned(), request_id.to_owned());
        self.pending.remove(&key);
        self.dispatching.remove(&key);
        self.decisions.insert(key, Utc::now());
    }

    /// The request was answered here within the last [`SETTLE_SECS`].
    #[must_use]
    pub fn is_settled(&self, session_id: &str, request_id: &str) -> bool {
        self.decisions.contains_key(&(session_id.to_owned(), request_id.to_owned()))
    }

    #[must_use]
    pub fn find(&self, session_id: &str, request_id: &str) -> Option<PendingPermission> {
        self.pending.get(&(session_id.to_owned(), request_id.to_owned())).cloned()
    }

    /// Put back a request whose answer did not reach the agent.
    pub fn restore(&mut self, request: PendingPermission) -> bool {
        let key = (request.session_id.clone(), request.request_id.clone());
        if !self.dispatching.remove(&key) {
            return false;
        }
        self.decisions.remove(&key);
        self.insert_request(request);
        true
    }

    /// The request is pending for another session and not for this one.
    #[must_use]
    pub fn is_foreign(&self, session_id: &str, request_id: &str) -> bool {
        !self.pending.contains_key(&(session_id.to_owned(), request_id.to_owned()))
            && self.pending.keys().any(|(_, request)| request == request_id)
    }

    /// Record a client decision only if `request_id` is pending for
    /// `session_id`. A request parked for another session is left untouched, so
    /// a principal authorized for one session can never resolve another's.
    pub fn record_session_decision(
        &mut self,
        session_id: &str,
        request_id: &str,
    ) -> SessionDecision {
        if self.is_foreign(session_id, request_id) {
            return SessionDecision::Foreign;
        }
        let known = self.pending.contains_key(&(session_id.to_owned(), request_id.to_owned()));
        if known {
            self.record_decision(session_id, request_id);
            SessionDecision::Recorded
        } else {
            SessionDecision::Unknown
        }
    }

    #[must_use]
    pub fn list_pending(&self) -> Vec<PendingPermission> {
        self.pending.values().cloned().collect()
    }

    /// Record the live `AskUserQuestion` for a session. A newer ask
    /// for the same session replaces the prior one.
    pub fn insert_ask(&mut self, ask: PendingAsk) {
        self.asks.insert(ask.session_id.clone(), ask);
    }

    /// Drop the live ask for a session once it resolves (answered anywhere, or
    /// dismissed). Idempotent.
    pub fn remove_ask(&mut self, session_id: &str) {
        self.asks.remove(session_id);
    }

    /// The session's currently-open ask, if any — used to replay the prompt to
    /// a (re)subscribing client.
    #[must_use]
    pub fn pending_ask(&self, session_id: &str) -> Option<PendingAsk> {
        self.asks.get(session_id).cloned()
    }

    #[must_use]
    pub fn list_asks(&self) -> Vec<PendingAsk> {
        self.asks.values().cloned().collect()
    }

    #[must_use]
    pub fn list_plans(&self) -> Vec<PendingPlan> {
        self.plans.values().cloned().collect()
    }

    /// Record the live plan prompt for a session. A newer plan for
    /// the same session replaces the prior one.
    pub fn insert_plan(&mut self, plan: PendingPlan) {
        self.plans.insert(plan.session_id.clone(), plan);
    }

    /// Drop the live plan for a session once it resolves. Idempotent.
    pub fn remove_plan(&mut self, session_id: &str) {
        self.plans.remove(session_id);
    }

    /// The session's currently-open plan prompt, if any — replayed to a
    /// (re)subscribing client.
    #[must_use]
    pub fn pending_plan(&self, session_id: &str) -> Option<PendingPlan> {
        self.plans.get(session_id).cloned()
    }

    /// Mirror a prompt event; other events change nothing.
    pub fn apply(&mut self, event: &ServerEvent, at: DateTime<Utc>) {
        match event.clone() {
            ServerEvent::PermissionRequest {
                session_id,
                request_id,
                tool_name,
                description,
                input_preview,
                options,
            } => self.insert_request(PendingPermission {
                session_id,
                request_id,
                tool_name,
                description,
                input_preview,
                options,
                received_at: at,
            }),
            ServerEvent::PermissionResolved { session_id, request_id } => {
                self.record_decision(&session_id, &request_id);
            }
            ServerEvent::AskQuestion { session_id, question, questions, preamble, prompt_id } => {
                self.insert_ask(PendingAsk {
                    session_id,
                    question,
                    questions,
                    preamble,
                    received_at: at,
                    prompt_id,
                });
            }
            ServerEvent::AskResolved { session_id } => self.remove_ask(&session_id),
            ServerEvent::PlanRequest { session_id, plan, preamble, prompt_id } => {
                self.insert_plan(PendingPlan {
                    session_id,
                    plan,
                    preamble,
                    received_at: at,
                    prompt_id,
                });
            }
            ServerEvent::PlanResolved { session_id } => self.remove_plan(&session_id),
            _ => {}
        }
    }

    /// Match the prompts open in the database at `asked`. A change on its way
    /// between pods is left alone for [`SETTLE_SECS`] on either side.
    pub fn follow(&mut self, open: &[(ServerEvent, DateTime<Utc>)], asked: DateTime<Utc>) {
        let settled = asked - chrono::Duration::seconds(SETTLE_SECS);
        let mut held = Self::new();
        for (event, at) in open {
            held.apply(event, *at);
        }
        self.pending.retain(|id, p| held.pending.contains_key(id) || p.received_at > settled);
        self.asks.retain(|id, a| held.asks.contains_key(id) || a.received_at > settled);
        self.plans.retain(|id, p| held.plans.contains_key(id) || p.received_at > settled);
        for (id, p) in held.pending {
            if !self.decisions.contains_key(&id) {
                self.pending.entry(id).or_insert(p);
            }
        }
        for (id, a) in held.asks {
            self.asks.entry(id).or_insert(a);
        }
        for (id, p) in held.plans {
            self.plans.entry(id).or_insert(p);
        }
        self.decisions.retain(|_, at| *at > settled);
    }
}

/// Longer than a prompt event takes from one pod to the other.
const SETTLE_SECS: i64 = 60;

pub type SharedPermissionStore = Arc<RwLock<PermissionStore>>;

#[derive(Debug, Serialize)]
pub struct PendingPermissionView {
    pub session_id: String,
    pub request_id: String,
    pub tool_name: String,
    pub description: String,
    pub input_preview: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<cctui_proto::adapter::PermissionChoice>,
}

/// List all currently-pending permission requests (for web client
/// reconciliation on (re)connect).
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_pending<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Json<Vec<PendingPermissionView>> {
    let pending = {
        let store = state.permission_store().read().await;
        store.list_pending()
    };

    // Scope pending prompts to sessions the caller owns (admin sees all),
    // resolving ownership via each item's session_id. One batched
    // `machine_uuid -> machines.user_id` lookup over the distinct session ids.
    let pending: Vec<PendingPermission> = if ctx.is_admin() {
        pending
    } else {
        let session_ids: Vec<String> = pending
            .iter()
            .map(|p| p.session_id.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        let owned: std::collections::HashSet<String> =
            crate::store::sessions::visible_session_ids(state.pool(), &session_ids, ctx.user_id)
                .await
                .unwrap_or_else(|e| {
                    tracing::error!("db error (pending permissions authz): {e}");
                    Vec::new()
                })
                .into_iter()
                .collect();
        pending.into_iter().filter(|p| owned.contains(&p.session_id)).collect()
    };

    Json(
        pending
            .into_iter()
            .map(|p| PendingPermissionView {
                session_id: p.session_id,
                request_id: p.request_id,
                tool_name: p.tool_name,
                description: p.description,
                input_preview: p.input_preview,
                options: p.options,
            })
            .collect(),
    )
}

// --- Handlers ---

// --- Tests ---

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_sessions_may_use_the_same_request_id() {
        let now = Utc::now();
        let mut store = PermissionStore::new();
        store.apply(&request("s1", "call_1"), now);
        store.apply(&request("s2", "call_1"), now);
        assert_eq!(store.list_pending().len(), 2);
        assert_eq!(store.record_session_decision("s1", "call_1"), SessionDecision::Recorded);
        let left: Vec<_> = store.list_pending().into_iter().map(|p| p.session_id).collect();
        assert_eq!(left, ["s2"]);
    }

    #[test]
    fn session_decision_refuses_another_sessions_request() {
        let mut store = PermissionStore::new();
        store.insert_request(PendingPermission {
            session_id: "victim".into(),
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            description: "rm -rf".into(),
            input_preview: "rm -rf /".into(),
            options: Vec::new(),
            received_at: Utc::now(),
        });
        assert_eq!(store.record_session_decision("attacker", "r1"), SessionDecision::Foreign);
        assert_eq!(store.list_pending().len(), 1);
        assert!(store.decisions.is_empty());

        assert_eq!(store.record_session_decision("victim", "r1"), SessionDecision::Recorded);
        assert!(store.list_pending().is_empty());
        assert_eq!(store.record_session_decision("victim", "r1"), SessionDecision::Unknown);
    }

    #[test]
    fn ask_store_insert_get_remove() {
        let mut store = PermissionStore::new();
        assert!(store.pending_ask("s1").is_none());
        store.insert_ask(PendingAsk {
            session_id: "s1".into(),
            question: "pick one".into(),
            questions: Some(serde_json::json!([{ "question": "pick one", "options": [] }])),
            preamble: Some("context".into()),
            received_at: Utc::now(),
            prompt_id: None,
        });
        let got = store.pending_ask("s1").expect("ask present");
        assert_eq!(got.question, "pick one");
        assert_eq!(got.preamble.as_deref(), Some("context"));
        // A newer ask for the same session replaces the prior one.
        store.insert_ask(PendingAsk {
            session_id: "s1".into(),
            question: "now this".into(),
            questions: None,
            preamble: None,
            received_at: Utc::now(),
            prompt_id: None,
        });
        assert_eq!(store.pending_ask("s1").unwrap().question, "now this");
        store.remove_ask("s1");
        assert!(store.pending_ask("s1").is_none());
        // Removing an absent ask is a harmless no-op.
        store.remove_ask("s1");
    }

    fn request(session: &str, id: &str) -> ServerEvent {
        ServerEvent::PermissionRequest {
            session_id: session.into(),
            request_id: id.into(),
            tool_name: "Bash".into(),
            description: "Bash".into(),
            input_preview: String::new(),
            options: Vec::new(),
        }
    }

    fn ask(session: &str) -> ServerEvent {
        ServerEvent::AskQuestion {
            session_id: session.into(),
            question: "q".into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        }
    }

    #[test]
    fn following_keeps_what_is_open_however_old_and_drops_the_rest() {
        let now = Utc::now();
        let hours_ago = now - chrono::Duration::hours(9);
        let mut store = PermissionStore::new();
        store.apply(&request("s1", "open"), hours_ago);
        store.apply(&request("s1", "gone"), hours_ago);
        store.apply(&ask("s2"), hours_ago);
        store.follow(&[(request("s1", "open"), hours_ago), (ask("s3"), hours_ago)], now);
        let ids: Vec<_> = store.list_pending().into_iter().map(|p| p.request_id).collect();
        assert_eq!(ids, ["open"]);
        assert!(store.pending_ask("s2").is_none());
        assert!(store.pending_ask("s3").is_some(), "a restarted pod learns the open prompt");
    }

    #[test]
    fn following_never_undoes_a_change_still_on_its_way() {
        let now = Utc::now();
        let mut store = PermissionStore::new();
        store.apply(&request("s1", "just-raised"), now);
        store.apply(&request("s1", "just-answered"), now);
        store.record_decision("s1", "just-answered");
        store.follow(&[(request("s1", "just-answered"), now)], now);
        let ids: Vec<_> = store.list_pending().into_iter().map(|p| p.request_id).collect();
        assert_eq!(ids, ["just-raised"]);
    }
}
