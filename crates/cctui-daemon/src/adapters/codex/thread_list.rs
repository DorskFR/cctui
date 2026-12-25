//! Codex `thread/list` inventory.
//!
//! Polls the state-DB-backed `thread/list` to surface every codex session on
//! the machine (CLI, VS Code, `codex exec`, app-server) with its preview,
//! name, cwd, source and status. Thread ids are the rollout `UUIDv7`, shared
//! with the log-tail and the app-server driver.
//!
//! Requests go over the shared [`super::daemon`] connection, whose `thread/*`
//! notifications trigger an immediate refresh; the interval is a safety net.
//! Without a daemon each poll spawns a short-lived stdio `codex app-server`.
//! Threads in the driver's [`SessionRegistry`] are not re-emitted, and the
//! log-tail's `owned` set covers everything surfaced here.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use tokio::sync::Mutex;

use cctui_proto::adapter::{AdapterEvent, SessionMeta};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::app_server::{AppServerConfig, SessionRecord, SessionRegistry, rpc_req, write_json};
use super::daemon::DaemonHandle;
use super::model_list::next_cursor;
use crate::adapters::{StatusFields, message};

/// Set of thread ids the inventory has surfaced (id → last seen
/// `status.type`). Not shared with the log-tail, which keeps tailing rollout
/// JSONL so discovered CLI sessions get a populated conversation.
pub type SeenIds = Arc<Mutex<HashMap<String, Option<String>>>>;

/// One inventory entry parsed from a `thread/list` `data[]` element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEntry {
    /// Rollout `UUIDv7` — the cctui `local_id`.
    pub id: String,
    pub preview: Option<String>,
    pub name: Option<String>,
    pub cwd: Option<String>,
    /// `cli` / `vscode` / `exec` / `appServer` / `subAgent` …
    pub source: Option<String>,
    /// `status.type`: `active` / `idle` / `notLoaded` / `systemError`.
    pub status: Option<String>,
    pub parent_id: Option<String>,
    /// Client that started the thread (`originator`): `cctui` for every thread
    /// the daemon drives, whatever `source` codex records for it.
    pub originator: Option<String>,
    /// Thread `updatedAt` (unix seconds).
    pub updated_at: Option<i64>,
}

/// Canonical `UUIDv7` form (lowercase, hyphenated) for a codex thread id, so
/// identity matches across list discovery, resume, and the session registry.
/// Non-UUID ids fall back to a trimmed lowercase form.
#[must_use]
pub fn canonical_id(raw: &str) -> String {
    Uuid::parse_str(raw.trim())
        .map_or_else(|_| raw.trim().to_lowercase(), |u| u.hyphenated().to_string())
}

/// Reduce a `SessionSource` (bare string, `{custom}`, or `{subAgent}` object)
/// to a stable source label.
#[must_use]
pub fn parse_source(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => map.get("custom").and_then(Value::as_str).map_or_else(
            || {
                // codex >= 0.153 writes the snake_case `subagent` key in rollout
                // `session_meta`; older builds and `thread/list` use `subAgent`.
                if map.contains_key("subAgent") || map.contains_key("subagent") {
                    Some("subAgent".to_owned())
                } else {
                    map.keys().next().cloned()
                }
            },
            |c| Some(c.to_owned()),
        ),
        _ => None,
    }
}

/// Extract the parent thread id of a codex subagent thread, preferring the
/// top-level `parentThreadId` / `parent_thread_id` and falling back to the
/// structured `source.subAgent.thread_spawn.parent_thread_id` (or its `snake_case`
/// `source.subagent` spelling, which codex >= 0.153 writes into rollouts).
/// Canonicalized so it matches the parent's `local_id`. `None` for plain
/// cli/vscode/exec/appServer threads.
#[must_use]
pub fn parse_parent(v: &Value) -> Option<String> {
    let raw = [
        "/parentThreadId",
        "/parent_thread_id",
        "/source/subAgent/thread_spawn/parent_thread_id",
        "/source/subagent/thread_spawn/parent_thread_id",
    ]
    .into_iter()
    .find_map(|p| v.pointer(p).and_then(Value::as_str).filter(|s| !s.is_empty()))?;
    Some(canonical_id(raw))
}

/// Parse a single `thread/list` `data[]` element. Returns `None` for entries
/// without a usable thread id (which cannot be addressed as a session).
#[must_use]
pub fn parse_thread(v: &Value) -> Option<ThreadEntry> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    // `sessionId` is shared by a whole tree of threads.
    let id = v
        .get("id")
        .or_else(|| v.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(canonical_id)?;
    Some(ThreadEntry {
        id,
        preview: s("preview").filter(|p| !p.is_empty()),
        name: s("name").filter(|n| !n.is_empty()),
        cwd: s("cwd"),
        source: v.get("source").and_then(parse_source),
        status: v.pointer("/status/type").and_then(Value::as_str).map(str::to_owned),
        parent_id: parse_parent(v),
        originator: s("originator").filter(|o| !o.is_empty()),
        updated_at: v.get("updatedAt").and_then(Value::as_i64),
    })
}

/// Parse the `result` of a `thread/list` response into entries.
#[must_use]
pub fn parse_thread_list(result: &Value) -> Vec<ThreadEntry> {
    result
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(parse_thread).collect())
        .unwrap_or_default()
}

pub fn initialize_req() -> Value {
    super::daemon::initialize_req(1)
}

/// Every codex `ThreadSourceKind`. Omitting `sourceKinds` makes the app-server
/// default to interactive sources (`cli`/`vscode`), so cctui-owned `appServer`
/// threads never come back and the rediscovery branch misses them after a
/// daemon restart. Request all kinds explicitly.
const SOURCE_KINDS: &[&str] = &[
    "cli",
    "vscode",
    "exec",
    "appServer",
    "subAgent",
    "subAgentReview",
    "subAgentCompact",
    "subAgentThreadSpawn",
    "subAgentOther",
    "unknown",
];

/// Upper bound on pages followed in one poll — a guard against a server that
/// keeps handing back a non-null cursor.
const MAX_PAGES: usize = 100;

/// Omitting `archived` returns exactly the `archived: false` set, so stating
/// it is a no-op today; it is the knob an archived view flips.
#[must_use]
pub fn thread_list_params(limit: u32, cursor: Option<&str>, archived: bool) -> Value {
    let mut params = serde_json::Map::new();
    params.insert("limit".to_owned(), json!(limit));
    params.insert("sourceKinds".to_owned(), json!(SOURCE_KINDS));
    params.insert("archived".to_owned(), json!(archived));
    if let Some(cursor) = cursor {
        params.insert("cursor".to_owned(), json!(cursor));
    }
    Value::Object(params)
}

fn thread_list_req(id: i64, limit: u32, cursor: Option<&str>) -> Value {
    rpc_req(id, "thread/list", thread_list_params(limit, cursor, false))
}

/// String `SubAgentSource`s (`review`/`compact`/`memory_consolidation`) carry
/// no parent id on the wire, so such threads can never nest — skip them.
#[must_use]
pub fn is_orphan_subagent(entry: &ThreadEntry) -> bool {
    entry.parent_id.is_none() && entry.source.as_deref().is_some_and(|s| s.starts_with("subAgent"))
}

/// Build the `SessionStarted` meta for an inventory thread. The preview seeds
/// a first user `Message` separately; here we record cwd + source so the list
/// row renders like a claude-observed session.
fn started_meta(entry: &ThreadEntry) -> SessionMeta {
    let parent_local_id = entry
        .parent_id
        .as_ref()
        .map(|parent| {
            crate::dispatch_codex::dispatch_session_for(parent).unwrap_or_else(|| parent.clone())
        })
        .filter(|parent| *parent != entry.id);
    let mut extra = json!({
        "source": format!("codex-thread-list:{}", entry.source.as_deref().unwrap_or("unknown")),
        "observed_at": entry.updated_at,
    });
    if entry.source.as_deref().is_some_and(|s| s.starts_with("subAgent")) {
        extra["subagent"] = json!(true);
    } else if parent_local_id.is_none()
        && let crate::dispatch_codex::ExecThread::Of(session) =
            crate::dispatch_codex::exec_thread(&entry.id)
    {
        extra["dispatch_session"] = json!(session);
    }
    SessionMeta { working_dir: entry.cwd.clone(), parent_local_id, extra }
}

#[derive(Debug, Clone)]
pub struct ThreadListConfig {
    pub app: AppServerConfig,
    pub poll_interval: Duration,
    pub page_size: u32,
}

impl ThreadListConfig {
    pub fn from_value(v: &Value) -> Self {
        let mut cfg = Self {
            app: AppServerConfig::from_value(v),
            poll_interval: Duration::from_secs(15),
            page_size: 100,
        };
        if let Some(ms) = v.get("inventory_poll_ms").and_then(Value::as_u64) {
            cfg.poll_interval = Duration::from_millis(ms);
        }
        if let Some(n) = v.get("inventory_page_size").and_then(Value::as_u64) {
            cfg.page_size = u32::try_from(n).unwrap_or(100);
        }
        cfg
    }

    /// `false` disables the inventory poll entirely (`inventory = false` in the
    /// adapter config). Enabled by default.
    pub fn enabled(v: &Value) -> bool {
        v.get("inventory").and_then(Value::as_bool).unwrap_or(true)
    }
}

/// Polls `codex app-server`'s `thread/list` and emits `SessionStarted` (+ a
/// seed `Message` from the preview, + a coarse `Status`) for every machine
/// session, deduping against the live app-server-owned registry and its own
/// already-emitted set.
pub struct ThreadListInventory {
    cfg: ThreadListConfig,
    events: mpsc::Sender<AdapterEvent>,
    shutdown: CancellationToken,
    /// Threads cctui itself drives via the app-server — skip them so the live
    /// driver stays the single source of their events.
    owned: SessionRegistry,
    /// Threads this poll has already surfaced (id → last seen status), so we
    /// emit `SessionStarted` once and only re-emit `Status` on change. Shared
    /// with the log-tail so it skips these files.
    seen: SeenIds,
    /// Threads whose structured history has been emitted; shared with the
    /// log-tail so it does not re-ingest them from the rollout JSONL.
    served: super::thread_read::ServedIds,
    daemon: Option<super::daemon::SharedDaemon>,
}

/// Notifications that can change what `thread/list` would return.
fn changes_inventory(method: &str) -> bool {
    matches!(
        method,
        "thread/started"
            | "thread/status/changed"
            | "thread/archived"
            | "thread/unarchived"
            | "thread/name/updated"
            | "thread/deleted"
    )
}

const PUSH_DEBOUNCE: Duration = Duration::from_millis(250);

impl ThreadListInventory {
    pub const fn new(
        cfg: ThreadListConfig,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
        owned: SessionRegistry,
        seen: SeenIds,
        served: super::thread_read::ServedIds,
        daemon: Option<super::daemon::SharedDaemon>,
    ) -> Self {
        Self { cfg, events, shutdown, owned, seen, served, daemon }
    }

    pub async fn run(self) {
        let mut tick = tokio::time::interval(self.cfg.poll_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut events = match self.daemon.as_ref() {
            Some(shared) => shared.handle().await.map(|h| h.subscribe()),
            None => None,
        };
        loop {
            let mut pushed = false;
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                _ = tick.tick() => {}
                notice = async {
                    match events.as_mut() {
                        Some(rx) => rx.recv().await.ok(),
                        // No daemon: park so the tick arm drives the loop.
                        None => std::future::pending().await,
                    }
                } => {
                    match notice {
                        Some(super::daemon::DaemonEvent::Notification { method, .. }) => {
                            if !changes_inventory(&method) {
                                continue;
                            }
                            pushed = true;
                        }
                        Some(super::daemon::DaemonEvent::Disconnected { .. }) => continue,
                        // A reconnect (or a lagged/closed receiver) delivered
                        // nothing while it was down; only a fresh snapshot can
                        // close the gap.
                        Some(super::daemon::DaemonEvent::Connected { .. }) | None => pushed = true,
                    }
                }
            }
            if pushed {
                tokio::time::sleep(PUSH_DEBOUNCE).await;
                if let Some(rx) = events.as_mut() {
                    while rx.try_recv().is_ok() {}
                }
            }
            match self.poll_once().await {
                Ok(entries) => self.reconcile(entries).await,
                Err(err) => {
                    // Probe failures (codex missing, sandbox/userns,
                    // auth) are expected on some hosts — the log-tail
                    // fallback still runs. Log at debug, keep ticking.
                    tracing::debug!(%err, "codex thread/list inventory poll failed");
                }
            }
        }
    }

    /// One `thread/list` over the shared connection, or a short-lived stdio
    /// app-server when no daemon is reachable.
    async fn poll_once(&self) -> anyhow::Result<Vec<ThreadEntry>> {
        poll_threads_any(&self.cfg.app, self.daemon.as_ref(), self.cfg.page_size).await
    }

    async fn reconcile(&self, entries: Vec<ThreadEntry>) {
        let owned: std::collections::HashSet<String> =
            self.owned.lock().await.keys().cloned().collect();
        for entry in entries {
            // cctui drives this thread live — let the driver own its events.
            if owned.contains(&entry.id) {
                continue;
            }
            if is_orphan_subagent(&entry) {
                continue;
            }
            if entry.parent_id.is_none()
                && crate::dispatch_codex::exec_thread(&entry.id)
                    == crate::dispatch_codex::ExecThread::Pending
            {
                continue;
            }
            let prev = self.seen.lock().await.get(&entry.id).cloned();
            match prev {
                None => self.emit_new(&entry).await,
                Some(prev) if prev != entry.status => {
                    self.emit_status(&entry).await;
                }
                Some(_) => continue,
            }
            self.seen.lock().await.insert(entry.id.clone(), entry.status.clone());
        }
    }

    async fn emit_new(&self, entry: &ThreadEntry) {
        let _ = self
            .events
            .send(AdapterEvent::SessionStarted {
                local_id: entry.id.clone(),
                meta: started_meta(entry),
            })
            .await;
        if let Some(name) = entry.name.clone() {
            let status = StatusFields { name: Some(name), ..StatusFields::default() };
            let _ = self.events.send(status.event(&entry.id)).await;
        }
        // A subagent mostly turns up while it runs, and history marks a thread as
        // served, which stops the log-tail: its transcript would end right here.
        if entry.parent_id.is_some() {
            self.emit_status(entry).await;
            return;
        }
        // Structured history is the primary transcript source; the log-tail's
        // JSONL scrape stays the fallback for threads the server won't serve.
        if self.emit_history(entry).await {
            self.emit_status(entry).await;
            return;
        }
        if let Some(preview) = entry.preview.clone() {
            // Emit the preview as a codex-native `userMessage` so it survives
            // the server's `normalize::for_client("codex","message",…)` (which
            // keys off the codex `type` discriminant and drops payloads without
            // one). A claude-style `{role,text}` payload would render on the
            // list card but vanish in the conversation drawer.
            let payload = json!({
                "type": "userMessage",
                "content": [{"type": "text", "text": preview}],
            });
            let _ = self.events.send(message(&entry.id, payload)).await;
        }
        self.emit_status(entry).await;
    }

    /// Replay a thread's history from `thread/read` + `thread/turns/list`.
    /// Returns `true` only when real items were emitted — an empty or failed
    /// read leaves the thread to the preview seed and the log-tail.
    async fn emit_history(&self, entry: &ThreadEntry) -> bool {
        let items = match super::thread_read::read_history_any(
            &self.cfg.app,
            self.daemon.as_ref(),
            &entry.id,
        )
        .await
        {
            Ok((_, items)) => items,
            Err(err) => {
                tracing::debug!(%err, thread = %entry.id, "codex: structured history unavailable, falling back to the rollout tail");
                return false;
            }
        };
        if items.is_empty() {
            return false;
        }
        let count = items.len();
        for evt in super::thread_read::history_events(&entry.id, &items) {
            let _ = self.events.send(evt).await;
        }
        self.served.lock().await.insert(entry.id.clone());
        tracing::info!(thread = %entry.id, count, "codex: history from thread/turns/list");
        true
    }

    async fn emit_status(&self, entry: &ThreadEntry) {
        if let Some(evt) = status_event(&entry.id, entry.status.as_deref()) {
            let _ = self.events.send(evt).await;
        }
    }
}

/// Paginate `thread/list` over the shared daemon connection, falling back to a
/// short-lived stdio child when no daemon is reachable.
pub async fn poll_threads_any(
    app: &AppServerConfig,
    daemon: Option<&super::daemon::SharedDaemon>,
    limit: u32,
) -> anyhow::Result<Vec<ThreadEntry>> {
    if let Some(shared) = daemon
        && let Some(handle) = shared.handle().await
    {
        match list_threads(&mut Peer::Shared(&handle), limit).await {
            Ok(entries) => return Ok(entries),
            Err(err) => tracing::debug!(%err, "codex: shared thread/list failed, using stdio"),
        }
    }
    let mut child = OneShot::spawn(app)?;
    let entries = tokio::time::timeout(Duration::from_secs(30), async {
        child.send(&initialize_req()).await?;
        list_threads(&mut Peer::Child(&mut child), limit).await
    })
    .await;
    child.close().await;
    entries.map_err(|_| anyhow::anyhow!("thread/list timed out"))?
}

async fn list_threads(peer: &mut Peer<'_>, limit: u32) -> anyhow::Result<Vec<ThreadEntry>> {
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    for id in (2..).take(MAX_PAGES) {
        let result = peer.request(thread_list_req(id, limit, cursor.as_deref())).await?;
        entries.extend(parse_thread_list(&result));
        cursor = next_cursor(&result);
        if cursor.is_none() {
            break;
        }
    }
    Ok(entries)
}

/// Who answers a one-off request.
pub enum Peer<'a> {
    Shared(&'a DaemonHandle),
    Child(&'a mut OneShot),
}

impl Peer<'_> {
    /// Send a request frame and wait for its `result`. The shared connection
    /// numbers the request itself.
    pub async fn request(&mut self, mut req: Value) -> anyhow::Result<Value> {
        let method = req["method"].as_str().unwrap_or_default().to_owned();
        match self {
            Self::Shared(handle) => handle.request(&method, req["params"].take()).await,
            Self::Child(child) => {
                child.send(&req).await?;
                let id = req["id"].as_i64().unwrap_or_default();
                read_response_for(&mut child.lines, id, &method).await
            }
        }
    }
}

/// A short-lived stdio `codex app-server`, for when no shared daemon is
/// reachable. [`Self::close`] it however the exchange went.
pub struct OneShot {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl OneShot {
    pub fn spawn(app: &AppServerConfig) -> anyhow::Result<Self> {
        let mut cmd = Command::new(&app.bin);
        cmd.arg("app-server")
            // No turn is started, so sandbox mode only matters because codex
            // refuses to boot when it cannot create the bwrap namespace on
            // some kernels — pass the configured (host-default) mode through.
            // Never `approval_policy` here: `"untrusted"` as config aborts
            // startup.
            .arg("-c")
            .arg(format!("sandbox_mode=\"{}\"", app.sandbox_mode))
            .env("PATH", crate::childenv::child_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().context("codex app-server stdin missing")?;
        let stdout = child.stdout.take().context("codex app-server stdout missing")?;
        Ok(Self { child, stdin, lines: BufReader::new(stdout).lines() })
    }

    pub async fn send(&mut self, frame: &Value) -> anyhow::Result<()> {
        write_json(&mut self.stdin, frame).await
    }

    /// The whole response envelope with `id`; `None` at EOF.
    pub async fn response(&mut self, id: i64) -> anyhow::Result<Option<Value>> {
        next_response(&mut self.lines, id).await
    }

    /// Close stdin and reap the process.
    pub async fn close(mut self) {
        drop(self.stdin);
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

#[cfg(test)]
async fn read_response<R: AsyncBufRead + Unpin>(
    lines: &mut Lines<R>,
    id: i64,
) -> anyhow::Result<Value> {
    read_response_for(lines, id, "thread/list").await
}

/// The `result` of the response with `id`. `label` names the method in the
/// error paths. Errors on a JSON-RPC `error` object.
async fn read_response_for<R: AsyncBufRead + Unpin>(
    lines: &mut Lines<R>,
    id: i64,
    label: &str,
) -> anyhow::Result<Value> {
    let Some(v) = next_response(lines, id).await? else {
        anyhow::bail!("{label} response {id} not received before EOF");
    };
    if let Some(err) = v.get("error") {
        anyhow::bail!("{label} error: {err}");
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// Read until the JSON-RPC response with `id` arrives, skipping notifications
/// and unrelated responses. `None` at EOF.
async fn next_response<R: AsyncBufRead + Unpin>(
    lines: &mut Lines<R>,
    id: i64,
) -> anyhow::Result<Option<Value>> {
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if v.get("id").and_then(Value::as_i64) == Some(id) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// The client name cctui announces in `initialize`; codex stamps it into
/// every thread it starts for us as `originator`.
const CCTUI_ORIGINATOR: &str = "cctui";

/// Whether cctui itself drove this thread. Codex used to record such threads
/// as `appServer`-source; over the shared control socket (codex >= 0.16x)
/// they come back as `vscode`, so the stamped `originator` is the reliable
/// mark. A thread matching neither is a CLI/IDE session that is not ours to
/// resume.
#[must_use]
pub fn is_cctui_owned(entry: &ThreadEntry) -> bool {
    entry.source.as_deref() == Some("appServer")
        || entry.originator.as_deref() == Some(CCTUI_ORIGINATOR)
}

/// `appServer`-source threads from a `thread/list` snapshot are the ones cctui
/// itself drove before the daemon restarted. Re-seed the durable
/// [`SessionRegistry`] with a [`SessionRecord`] for each so a later command
/// (send/rename/set-model) revives the thread via `thread/resume` instead of
/// reporting `Missing`. Picks `cfg`/cwd from the resolved entry so the
/// resume relaunches in the right directory under the daemon's current config.
///
/// Subagents stay out although they carry our `originator`: codex drives them,
/// and a record here would hide them from the inventory and the log-tail. A
/// message to one still finds it through [`recover_record`].
#[must_use]
pub fn owned_records(
    entries: &[ThreadEntry],
    app: &AppServerConfig,
) -> Vec<(String, SessionRecord)> {
    entries
        .iter()
        .filter(|e| e.parent_id.is_none() && is_cctui_owned(e))
        .map(|e| (e.id.clone(), record_from_entry(e, app)))
        .collect()
}

/// On adapter startup, rediscover cctui-owned (`appServer`-source) codex threads
/// from `thread/list` and seed the durable registry so in-flight sessions stay
/// drivable across a daemon restart / self-update. Best-effort: a
/// probe failure (codex missing, sandbox/userns, auth) just leaves the registry
/// empty, exactly as before this change.
pub async fn rediscover_owned(
    cfg: &ThreadListConfig,
    daemon: Option<&super::daemon::SharedDaemon>,
    registry: &SessionRegistry,
) {
    let entries = match poll_threads_any(&cfg.app, daemon, cfg.page_size).await {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(%err, "codex: startup thread rediscovery probe failed — hibernated threads stay unresumable until a poll succeeds");
            return;
        }
    };
    let records = owned_records(&entries, &cfg.app).into_iter().collect();
    let count = super::persist::merge(registry, records).await;
    tracing::info!(count, "codex: rediscovered owned threads, seeded for resume");
}

/// Build a [`SessionRecord`] for one specific thread out of a `thread/list`
/// snapshot. Only cctui-owned threads ([`is_cctui_owned`]) are ours to resume.
#[must_use]
pub fn record_for(
    entries: &[ThreadEntry],
    app: &AppServerConfig,
    local_id: &str,
) -> Option<SessionRecord> {
    let id = canonical_id(local_id);
    let entry = entries.iter().find(|e| e.id == id && is_cctui_owned(e))?;
    Some(record_from_entry(entry, app))
}

/// Codex's on-disk thread state holds no gateway env and no hook rules, so the
/// record starts without them and its first resume pulls both.
fn record_from_entry(entry: &ThreadEntry, app: &AppServerConfig) -> SessionRecord {
    SessionRecord {
        cfg: app.clone(),
        cwd: entry.cwd.clone().unwrap_or_default(),
        name: entry.name.clone(),
        env: std::collections::BTreeMap::new(),
        spawn_relay: false,
        started_at_ms: None,
    }
}

/// Build a [`SessionRecord`] from a `thread/read` result (`{"thread": {...}}`),
/// when that thread is cctui-owned and its id is the one asked for.
#[must_use]
pub fn record_from_read(
    result: &Value,
    app: &AppServerConfig,
    local_id: &str,
) -> Option<SessionRecord> {
    let entry = parse_thread(result.get("thread").unwrap_or(result))?;
    (entry.id == canonical_id(local_id) && is_cctui_owned(&entry))
        .then(|| record_from_entry(&entry, app))
}

const RECOVER_PAGE_LIMIT: u32 = 100;

/// On-demand recovery for a thread that went Missing: a bounded `thread/list`
/// probe, then a direct `thread/read` of that one id — `thread/list` pages
/// hold only the most recent threads and, under codex >= 0.16x, leave out the
/// `vscode`-source threads cctui starts — to reconstruct its
/// [`SessionRecord`] so the command can take the Resume path.
pub async fn recover_record(
    app: &AppServerConfig,
    daemon: Option<&super::daemon::SharedDaemon>,
    local_id: &str,
) -> Option<SessionRecord> {
    match poll_threads_any(app, daemon, RECOVER_PAGE_LIMIT).await {
        Ok(entries) => {
            if let Some(record) = record_for(&entries, app, local_id) {
                return Some(record);
            }
        }
        Err(err) => {
            tracing::warn!(%local_id, %err, "codex: on-demand thread/list recovery probe failed");
        }
    }
    match read_thread_any(app, daemon, local_id).await {
        Ok(result) => {
            let record = record_from_read(&result, app, local_id);
            if record.is_none() {
                tracing::warn!(%local_id, "codex: thread/read found no cctui-owned thread to recover");
            }
            record
        }
        Err(err) => {
            tracing::warn!(%local_id, %err, "codex: on-demand thread/read recovery probe failed");
            None
        }
    }
}

/// `thread/read` (metadata only) over the shared daemon connection, falling
/// back to a short-lived stdio child when no daemon is reachable.
async fn read_thread_any(
    app: &AppServerConfig,
    daemon: Option<&super::daemon::SharedDaemon>,
    thread_id: &str,
) -> anyhow::Result<Value> {
    if let Some(shared) = daemon
        && let Some(handle) = shared.handle().await
    {
        match handle
            .request("thread/read", json!({"threadId": thread_id, "includeTurns": false}))
            .await
        {
            Ok(result) => return Ok(result),
            Err(err) => {
                tracing::debug!(%err, thread = %thread_id, "codex: shared thread/read failed, using stdio");
            }
        }
    }
    super::thread_read::read_history(app, thread_id).await.map(|(meta, _)| meta)
}

/// Map a `thread/list` `status.type` to a coarse session `Status`. This is the
/// snapshot equivalent of the driver's `thread/status/changed` mapping; a
/// `notLoaded` thread (the common case for an externally-started, idle session)
/// reports `idle` so the row settles rather than spinning.
fn status_event(local_id: &str, status: Option<&str>) -> Option<AdapterEvent> {
    let (tempo, state) = match status {
        Some("active") => (Some("active"), Some("working")),
        Some("idle" | "notLoaded") => (None, Some("idle")),
        Some("systemError") => (None, Some("failed")),
        _ => return None,
    };
    let fields = StatusFields {
        tempo: tempo.map(str::to_owned),
        state: state.map(str::to_owned),
        ..StatusFields::default()
    };
    Some(fields.event(local_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({"data": [
            {
                "id": "019ea66a-cf6e-73b1",
                "sessionId": "019ea66a-cf6e-73b1",
                "preview": "Implement EX-3 end to end please.",
                "name": "EX-3",
                "cwd": "/home/u/proj",
                "source": "vscode",
                "status": {"type": "notLoaded"},
            },
            {
                "id": "no-session-id-but-id",
                "preview": "",
                "cwd": "/tmp",
                "source": "cli",
                "status": {"type": "active"},
            },
            { "preview": "unaddressable", "status": {"type": "idle"} },
        ], "nextCursor": null})
    }

    /// A subagent carries its parent's `sessionId`, as in the rollouts of codex 0.153.
    #[test]
    fn a_subagent_is_listed_under_its_own_id() {
        let entry = parse_thread(&json!({
            "id": "child", "sessionId": "parent", "parentThreadId": "parent",
            "source": { "subAgent": { "thread_spawn": { "parent_thread_id": "parent", "depth": 1 } } },
        }))
        .unwrap();
        assert_eq!((entry.id.as_str(), entry.parent_id.as_deref()), ("child", Some("parent")));
    }

    #[test]
    fn parses_threads_and_skips_idless() {
        let entries = parse_thread_list(&sample());
        assert_eq!(entries.len(), 2);
        let first = &entries[0];
        assert_eq!(first.id, "019ea66a-cf6e-73b1");
        assert_eq!(first.preview.as_deref(), Some("Implement EX-3 end to end please."));
        assert_eq!(first.name.as_deref(), Some("EX-3"));
        assert_eq!(first.cwd.as_deref(), Some("/home/u/proj"));
        assert_eq!(first.source.as_deref(), Some("vscode"));
        assert_eq!(first.status.as_deref(), Some("notLoaded"));
        // Empty preview is dropped.
        assert_eq!(entries[1].id, "no-session-id-but-id");
        assert_eq!(entries[1].preview, None);
    }

    #[test]
    fn missing_data_is_empty() {
        assert!(parse_thread_list(&json!({})).is_empty());
        assert!(parse_thread_list(&Value::Null).is_empty());
    }

    #[test]
    fn request_builders_shape() {
        assert_eq!(initialize_req()["method"], "initialize");
        let lr = thread_list_req(2, 42, None);
        assert_eq!(lr["method"], "thread/list");
        assert_eq!(lr["id"], 2);
        // paginate with `limit`, never the removed `pageSize`.
        assert_eq!(lr["params"]["limit"], 42);
        assert!(lr["params"].get("pageSize").is_none());
        assert!(lr["params"].get("cursor").is_none());
    }

    #[test]
    fn thread_list_req_asks_for_all_source_kinds() {
        // Omitting `sourceKinds` defaults to cli/vscode, hiding cctui's own
        // appServer threads. Every ThreadSourceKind must be requested.
        let lr = thread_list_req(2, 100, None);
        let kinds: Vec<&str> = lr["params"]["sourceKinds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for expected in [
            "cli",
            "vscode",
            "exec",
            "appServer",
            "subAgent",
            "subAgentReview",
            "subAgentCompact",
            "subAgentThreadSpawn",
            "subAgentOther",
            "unknown",
        ] {
            assert!(kinds.contains(&expected), "missing source kind {expected}");
        }
    }

    #[test]
    fn thread_list_req_carries_cursor_when_paginating() {
        let lr = thread_list_req(3, 100, Some("CUR-2"));
        assert_eq!(lr["id"], 3);
        assert_eq!(lr["params"]["cursor"], "CUR-2");
    }

    #[test]
    fn next_cursor_follows_until_null() {
        assert_eq!(next_cursor(&json!({"nextCursor": "abc"})).as_deref(), Some("abc"));
        assert_eq!(next_cursor(&json!({"nextCursor": ""})), None);
        assert_eq!(next_cursor(&json!({"nextCursor": Value::Null})), None);
        assert_eq!(next_cursor(&json!({})), None);
    }

    #[tokio::test]
    async fn read_response_paginates_to_exhaustion() {
        // Two `thread/list` pages (ids 2, 3) with a notification and the
        // initialize reply interleaved; the reader must skip non-matching lines
        // and follow the cursor until `nextCursor` is null.
        let stream = concat!(
            r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"thread/status/changed","params":{}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"result":{"data":[{"id":"019ea66a-cf6e-73b1-8000-000000000001","sessionId":"019ea66a-cf6e-73b1-8000-000000000001"}],"nextCursor":"p2"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"result":{"data":[{"id":"019ea66a-cf6e-73b1-8000-000000000002","sessionId":"019ea66a-cf6e-73b1-8000-000000000002"}],"nextCursor":null}}"#,
            "\n",
        );
        let mut lines = BufReader::new(stream.as_bytes()).lines();

        let mut entries = Vec::new();
        let mut cursor: Option<String> = None;
        for page in 0..MAX_PAGES {
            let req_id = 2 + i64::try_from(page).unwrap();
            let result = read_response(&mut lines, req_id).await.unwrap();
            entries.extend(parse_thread_list(&result));
            match next_cursor(&result) {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(cursor.as_deref(), Some("p2"));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "019ea66a-cf6e-73b1-8000-000000000001");
        assert_eq!(entries[1].id, "019ea66a-cf6e-73b1-8000-000000000002");
    }

    #[tokio::test]
    async fn read_response_surfaces_jsonrpc_error() {
        let stream =
            concat!(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"boom"}}"#, "\n",);
        let mut lines = BufReader::new(stream.as_bytes()).lines();
        assert!(read_response(&mut lines, 2).await.is_err());
    }

    #[test]
    fn canonical_id_normalizes_uuids() {
        assert_eq!(
            canonical_id("019EA66A-CF6E-73B1-8000-0000000000AB"),
            "019ea66a-cf6e-73b1-8000-0000000000ab"
        );
        // Non-UUID ids stay addressable, just lowercased/trimmed.
        assert_eq!(canonical_id("  Weird-ID  "), "weird-id");
    }

    #[test]
    fn parse_source_handles_string_and_object_variants() {
        assert_eq!(parse_source(&json!("appServer")).as_deref(), Some("appServer"));
        assert_eq!(parse_source(&json!({"custom": "cctui"})).as_deref(), Some("cctui"));
        assert_eq!(
            parse_source(&json!({"subAgent": {"thread_spawn": {"depth": 1}}})).as_deref(),
            Some("subAgent")
        );
        assert_eq!(parse_source(&json!({"subAgent": "review"})).as_deref(), Some("subAgent"));
        assert_eq!(parse_source(&Value::Null), None);
    }

    #[test]
    fn parse_thread_canonicalizes_and_reads_structured_source() {
        let entry = parse_thread(&json!({
            "id": "019EA66A-CF6E-73B1-8000-0000000000AB",
            "sessionId": "019EA66A-CF6E-73B1-8000-0000000000AB",
            "source": {"subAgent": {"thread_spawn": {"depth": 2}}},
            "status": {"type": "active"},
        }))
        .unwrap();
        assert_eq!(entry.id, "019ea66a-cf6e-73b1-8000-0000000000ab");
        assert_eq!(entry.source.as_deref(), Some("subAgent"));
    }

    #[test]
    fn a_subagent_keeps_its_own_id_and_is_never_its_own_parent() {
        let root = "019ea66a-cf6e-73b1-8000-000000000001";
        let kid = "019ea66a-cf6e-73b1-8000-000000000002";
        let entry = parse_thread(&json!({
            "id": kid,
            "sessionId": root,
            "source": {"subAgent": {"thread_spawn": {"depth": 1, "parent_thread_id": root}}},
        }))
        .unwrap();
        assert_eq!(entry.id, kid);
        assert_eq!(started_meta(&entry).parent_local_id.as_deref(), Some(root));

        let looped = ThreadEntry { id: root.to_owned(), ..entry };
        assert_eq!(started_meta(&looped).parent_local_id, None);
    }

    #[test]
    fn parse_parent_prefers_top_level_field() {
        let entry = parse_thread(&json!({
            "id": "child",
            "sessionId": "child",
            "source": {"subAgent": "review"},
            "parentThreadId": "019EA66A-CF6E-73B1-8000-0000000000AB",
        }))
        .unwrap();
        assert_eq!(entry.parent_id.as_deref(), Some("019ea66a-cf6e-73b1-8000-0000000000ab"));
    }

    #[test]
    fn parse_parent_falls_back_to_structured_source() {
        let entry = parse_thread(&json!({
            "id": "child",
            "sessionId": "child",
            "source": {"subAgent": {"thread_spawn": {
                "depth": 1,
                "parent_thread_id": "019EA66A-CF6E-73B1-8000-000000000ABC",
            }}},
        }))
        .unwrap();
        assert_eq!(entry.parent_id.as_deref(), Some("019ea66a-cf6e-73b1-8000-000000000abc"));
    }

    #[test]
    fn parse_parent_reads_snake_case_subagent_source() {
        // codex 0.153 rollout `session_meta`: `source.subagent` + top-level
        // `parent_thread_id`, no camelCase anywhere.
        let entry = parse_thread(&json!({
            "id": "01A09A80-8A73-7051-82D5-68E3C0B97770",
            "parent_thread_id": "01A09A6A-A692-72E1-BDEF-BE54A77174B2",
            "source": {"subagent": {"thread_spawn": {
                "parent_thread_id": "01A09A6A-A692-72E1-BDEF-BE54A77174B2",
                "depth": 1,
                "agent_nickname": "Ohm",
            }}},
        }))
        .unwrap();
        assert_eq!(entry.source.as_deref(), Some("subAgent"));
        assert_eq!(entry.parent_id.as_deref(), Some("01a09a6a-a692-72e1-bdef-be54a77174b2"));
        assert!(!is_orphan_subagent(&entry));
        // Structured-only (no top-level field) still resolves.
        let entry = parse_thread(&json!({
            "id": "c",
            "source": {"subagent": {"thread_spawn": {"parent_thread_id": "p", "depth": 1}}},
        }))
        .unwrap();
        assert_eq!(entry.parent_id.as_deref(), Some("p"));
    }

    #[test]
    fn parse_parent_none_for_plain_threads() {
        for src in [json!("cli"), json!("appServer"), json!({"custom": "cctui"})] {
            let entry = parse_thread(&json!({"id": "t", "sessionId": "t", "source": src})).unwrap();
            assert_eq!(entry.parent_id, None);
        }
    }

    #[test]
    fn status_mapping() {
        let active = status_event("t", Some("active")).unwrap();
        let AdapterEvent::Status { tempo, state, .. } = active else { panic!() };
        assert_eq!(tempo.as_deref(), Some("active"));
        assert_eq!(state.as_deref(), Some("working"));

        let not_loaded = status_event("t", Some("notLoaded")).unwrap();
        let AdapterEvent::Status { tempo, state, .. } = not_loaded else { panic!() };
        assert_eq!(tempo, None);
        assert_eq!(state.as_deref(), Some("idle"));

        assert!(status_event("t", Some("weird")).is_none());
        assert!(status_event("t", None).is_none());
    }

    #[test]
    fn started_meta_carries_cwd_and_source() {
        let entry = ThreadEntry {
            id: "x".into(),
            parent_id: None,
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: Some("/repo".into()),
            source: Some("exec".into()),
            status: None,
        };
        let meta = started_meta(&entry);
        assert_eq!(meta.working_dir.as_deref(), Some("/repo"));
        assert_eq!(meta.extra["source"], "codex-thread-list:exec");
        assert_eq!(meta.parent_local_id, None);
        assert!(meta.extra["observed_at"].is_null());
    }

    #[test]
    fn started_meta_names_the_dispatch_of_its_exec_thread() {
        let exec = "019f832c-6301-7053-8000-0000000000d2";
        crate::dispatch_codex::register_dispatch_thread(exec, "DISPATCH-SESS-2");
        let entry = ThreadEntry {
            id: exec.into(),
            parent_id: None,
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: None,
            source: Some("exec".into()),
            status: None,
        };
        let meta = started_meta(&entry);
        assert_eq!(meta.parent_local_id, None);
        assert_eq!(meta.extra["dispatch_session"], json!("DISPATCH-SESS-2"));
    }

    #[test]
    fn started_meta_carries_observed_at() {
        let entry = ThreadEntry {
            id: "x".into(),
            parent_id: None,
            originator: None,
            updated_at: Some(1_762_000_000),
            preview: None,
            name: None,
            cwd: None,
            source: Some("cli".into()),
            status: None,
        };
        assert_eq!(started_meta(&entry).extra["observed_at"], 1_762_000_000_i64);
    }

    #[test]
    fn orphan_subagents_are_skipped_linked_ones_are_not() {
        let mut entry = ThreadEntry {
            id: "x".into(),
            parent_id: None,
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: None,
            source: Some("subAgent".into()),
            status: None,
        };
        assert!(is_orphan_subagent(&entry));
        entry.parent_id = Some("p".into());
        assert!(!is_orphan_subagent(&entry));
        entry.parent_id = None;
        entry.source = Some("cli".into());
        assert!(!is_orphan_subagent(&entry));
        entry.source = None;
        assert!(!is_orphan_subagent(&entry));
    }

    #[test]
    fn started_meta_remaps_dispatched_parent_and_flags_subagent() {
        let exec = "019f832c-6301-7053-8000-0000000000d1";
        crate::dispatch_codex::register_dispatch_thread(exec, "DISPATCH-SESS-1");
        let entry = ThreadEntry {
            id: "child".into(),
            parent_id: Some(exec.into()),
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: Some("/repo".into()),
            source: Some("subAgent".into()),
            status: None,
        };
        let meta = started_meta(&entry);
        assert_eq!(meta.parent_local_id.as_deref(), Some("DISPATCH-SESS-1"));
        assert_eq!(meta.extra["subagent"], json!(true));
    }

    #[test]
    fn started_meta_propagates_parent_link() {
        let entry = ThreadEntry {
            id: "child".into(),
            parent_id: Some("parent".into()),
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: Some("/repo".into()),
            source: Some("subAgent".into()),
            status: None,
        };
        let meta = started_meta(&entry);
        assert_eq!(meta.parent_local_id.as_deref(), Some("parent"));
    }

    #[test]
    fn config_from_value_defaults_and_overrides() {
        let cfg = ThreadListConfig::from_value(&json!({}));
        assert_eq!(cfg.poll_interval, Duration::from_secs(15));
        assert_eq!(cfg.page_size, 100);
        assert!(ThreadListConfig::enabled(&json!({})));

        let cfg = ThreadListConfig::from_value(&json!({
            "inventory_poll_ms": 5000, "inventory_page_size": 25,
        }));
        assert_eq!(cfg.poll_interval, Duration::from_secs(5));
        assert_eq!(cfg.page_size, 25);
        assert!(!ThreadListConfig::enabled(&json!({"inventory": false})));
    }

    #[tokio::test]
    async fn reconcile_emits_started_once_then_status_on_change() {
        let (tx, mut rx) = mpsc::channel(64);
        let owned = SessionRegistry::default();
        let inv = ThreadListInventory::new(
            ThreadListConfig::from_value(&json!({})),
            tx,
            CancellationToken::new(),
            owned,
            SeenIds::default(),
            crate::adapters::codex::thread_read::ServedIds::default(),
            None,
        );
        let entry = ThreadEntry {
            id: "t1".into(),
            parent_id: None,
            originator: None,
            updated_at: None,
            preview: Some("hello".into()),
            name: Some("nm".into()),
            cwd: Some("/w".into()),
            source: Some("cli".into()),
            status: Some("notLoaded".into()),
        };
        inv.reconcile(vec![entry.clone()]).await;
        // SessionStarted, Status(name), Message(preview), Status(idle).
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::SessionStarted { .. }));
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::Status { name: Some(_), .. }));
        // the preview is emitted as a codex-native `userMessage` so it
        // survives `normalize::for_client("codex","message",…)` server-side.
        let AdapterEvent::Message { payload, .. } = rx.recv().await.unwrap() else {
            panic!("expected preview Message")
        };
        assert_eq!(payload["type"], "userMessage");
        assert_eq!(payload["content"][0]["type"], "text");
        assert_eq!(payload["content"][0]["text"], "hello");
        assert!(matches!(rx.recv().await.unwrap(), AdapterEvent::Status { .. }));

        // Same status again → nothing new.
        inv.reconcile(vec![entry.clone()]).await;
        assert!(rx.try_recv().is_err());

        // Status change → one Status event, no re-Started.
        let mut active = entry;
        active.status = Some("active".into());
        inv.reconcile(vec![active]).await;
        let evt = rx.recv().await.unwrap();
        assert!(matches!(evt, AdapterEvent::Status { state: Some(s), .. } if s == "working"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn reconcile_emits_started_with_parent_link_for_subagent() {
        let (tx, mut rx) = mpsc::channel(64);
        let inv = ThreadListInventory::new(
            ThreadListConfig::from_value(&json!({})),
            tx,
            CancellationToken::new(),
            SessionRegistry::default(),
            SeenIds::default(),
            crate::adapters::codex::thread_read::ServedIds::default(),
            None,
        );
        let entry = ThreadEntry {
            id: "child".into(),
            parent_id: Some("parent".into()),
            originator: None,
            updated_at: None,
            preview: None,
            name: None,
            cwd: Some("/w".into()),
            source: Some("subAgent".into()),
            status: Some("active".into()),
        };
        inv.reconcile(vec![entry]).await;
        let AdapterEvent::SessionStarted { local_id, meta } = rx.recv().await.unwrap() else {
            panic!("expected SessionStarted")
        };
        assert_eq!(local_id, "child");
        assert_eq!(meta.parent_local_id.as_deref(), Some("parent"));
    }

    /// The log-tail skips every served thread, so serving a subagent that still
    /// runs would end its transcript.
    #[tokio::test]
    async fn a_subagent_is_announced_and_left_to_the_log_tail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("app-server.sock");
        let _srv = super::super::daemon::testserver::spawn(&sock, |method, _| match method {
            "thread/turns/list" => json!({"data": [{"items": [
                {"type": "userMessage", "id": "i", "content": [{"type": "text", "text": "go"}]},
            ]}], "nextCursor": null}),
            _ => json!({"thread": {"id": "t"}}),
        });
        let shutdown = CancellationToken::new();
        let shared = super::super::daemon::SharedDaemon::from_endpoint(
            super::super::daemon::DaemonEndpoint { socket: sock },
            shutdown.clone(),
        );
        let mut cfg = ThreadListConfig::from_value(&json!({}));
        cfg.app.bin = "/nonexistent/codex-must-not-be-spawned".to_owned();
        let served = crate::adapters::codex::thread_read::ServedIds::default();
        let (tx, mut rx) = mpsc::channel(64);
        let inv = ThreadListInventory::new(
            cfg,
            tx,
            shutdown.clone(),
            SessionRegistry::default(),
            SeenIds::default(),
            served.clone(),
            Some(shared),
        );
        let threads = json!({"data": [
            {"id": "child", "sessionId": "root", "parentThreadId": "root", "preview": "go",
             "source": {"subAgent": {"thread_spawn": {"parent_thread_id": "root", "depth": 1}}},
             "status": {"type": "active"}},
            {"id": "root", "sessionId": "root", "source": "cli", "status": {"type": "active"}},
        ]});
        inv.reconcile(parse_thread_list(&threads)).await;
        let mut started = Vec::new();
        let mut spoke = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                AdapterEvent::SessionStarted { local_id, .. } => started.push(local_id),
                AdapterEvent::Status { .. } => {}
                other => spoke.push(serde_json::to_value(other).unwrap()["local_id"].clone()),
            }
        }
        assert_eq!(started, ["child", "root"]);
        assert_eq!(spoke, ["root"]);
        let served: Vec<String> = served.lock().await.iter().cloned().collect();
        assert_eq!(served, ["root"]);
        shutdown.cancel();
    }

    /// A record would keep the log-tail and the inventory away from it.
    #[test]
    fn a_subagent_of_ours_is_not_seeded_but_can_be_recovered() {
        let threads = parse_thread_list(&json!({"data": [
            {"id": "child", "sessionId": "root", "parentThreadId": "root", "cwd": "/child",
             "source": {"subAgent": {"thread_spawn": {"parent_thread_id": "root", "depth": 1}}},
             "originator": "cctui"},
            {"id": "root", "sessionId": "root", "cwd": "/root", "source": "vscode",
             "originator": "cctui"},
        ]}));
        let app = AppServerConfig::default();
        let seeded: Vec<(String, String)> =
            owned_records(&threads, &app).into_iter().map(|(id, r)| (id, r.cwd)).collect();
        assert_eq!(seeded, [("root".to_owned(), "/root".to_owned())]);
        assert_eq!(record_for(&threads, &app, "child").map(|r| r.cwd).as_deref(), Some("/child"));
    }

    #[test]
    fn owned_records_seeds_only_app_server_threads() {
        // startup rediscovery re-seeds the durable registry from the
        // `thread/list` snapshot, but only for cctui-driven (`appServer`-source)
        // threads — CLI/vscode/exec sessions are not ours to resume.
        let entries = vec![
            ThreadEntry {
                id: "mine".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: Some("nm".into()),
                cwd: Some("/repo".into()),
                source: Some("appServer".into()),
                status: Some("idle".into()),
            },
            ThreadEntry {
                id: "cli-one".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: None,
                cwd: Some("/elsewhere".into()),
                source: Some("cli".into()),
                status: Some("active".into()),
            },
        ];
        let recs = owned_records(&entries, &AppServerConfig::default());
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, "mine");
        assert_eq!(recs[0].1.cwd, "/repo");
        assert_eq!(recs[0].1.name.as_deref(), Some("nm"));
    }

    #[test]
    fn record_for_recovers_only_app_server_threads() {
        let entries = vec![
            ThreadEntry {
                id: "019ea66a-cf6e-73b1-8000-0000000000ab".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: Some("nm".into()),
                cwd: Some("/repo".into()),
                source: Some("appServer".into()),
                status: None,
            },
            ThreadEntry {
                id: "cli-thread".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: None,
                cwd: Some("/tmp".into()),
                source: Some("cli".into()),
                status: None,
            },
        ];
        let app = AppServerConfig::default();
        let rec = record_for(&entries, &app, "019EA66A-CF6E-73B1-8000-0000000000AB")
            .expect("appServer thread is recoverable, id canonicalized");
        assert_eq!(rec.cwd, "/repo");
        assert_eq!(rec.name.as_deref(), Some("nm"));
        assert!(rec.env.is_empty());
        assert!(record_for(&entries, &app, "cli-thread").is_none());
        assert!(record_for(&entries, &app, "unknown").is_none());
    }

    /// codex >= 0.16x records the threads cctui starts over the shared control
    /// socket as `vscode`-source with `originator: "cctui"`; they must still be
    /// seeded at startup, while a plain IDE thread stays out.
    #[test]
    fn cctui_originator_marks_a_vscode_thread_as_owned() {
        let ours = parse_thread(&json!({
            "id": "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69",
            "cwd": "/home/u",
            "source": "vscode",
            "originator": "cctui",
        }))
        .unwrap();
        let ide = parse_thread(&json!({
            "id": "01a19cfc-f34c-7ef3-87f4-0288c6c8ab70",
            "source": "vscode",
            "originator": "codex_vscode",
        }))
        .unwrap();
        assert_eq!(ours.originator.as_deref(), Some("cctui"));
        assert!(is_cctui_owned(&ours));
        assert!(!is_cctui_owned(&ide));
        let recs = owned_records(&[ours, ide], &AppServerConfig::default());
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69");
        assert_eq!(recs[0].1.cwd, "/home/u");
    }

    #[test]
    fn record_from_read_recovers_a_cctui_thread_by_id() {
        let app = AppServerConfig::default();
        let read = json!({"thread": {
            "id": "01A19CFC-F34C-7EF3-87F4-0288C6C8AB69",
            "cwd": "/home/u/github",
            "name": "nm",
            "source": "vscode",
            "originator": "cctui",
            "status": {"type": "notLoaded"},
        }});
        let rec = record_from_read(&read, &app, "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69")
            .expect("cctui thread recoverable from thread/read");
        assert_eq!(rec.cwd, "/home/u/github");
        assert_eq!(rec.name.as_deref(), Some("nm"));
        // Another id, or a thread cctui did not start, is not recovered.
        assert!(record_from_read(&read, &app, "01a19cfc-0000-7000-8000-000000000000").is_none());
        let cli = json!({"thread": {"id": "t", "source": "cli", "originator": "codex_cli_rs"}});
        assert!(record_from_read(&cli, &app, "t").is_none());
    }

    /// `thread/list` leaves the thread out (as codex 0.166 does for
    /// `vscode`-source threads); recovery must still find it via `thread/read`.
    #[tokio::test]
    async fn recover_record_falls_back_to_thread_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("app-server.sock");
        let _srv = super::super::daemon::testserver::spawn(&sock, |method, params| match method {
            "thread/list" => json!({"data": [], "nextCursor": null}),
            "thread/read" => {
                assert_eq!(params["threadId"], "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69");
                json!({"thread": {
                    "id": "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69",
                    "cwd": "/home/u/github",
                    "source": "vscode",
                    "originator": "cctui",
                }})
            }
            other => panic!("unexpected {other}"),
        });
        let shutdown = CancellationToken::new();
        let shared = super::super::daemon::SharedDaemon::from_endpoint(
            super::super::daemon::DaemonEndpoint { socket: sock },
            shutdown.clone(),
        );
        let mut app = AppServerConfig::from_value(&json!({}));
        app.bin = "/nonexistent/codex-must-not-be-spawned".to_owned();
        let rec = recover_record(&app, Some(&shared), "01a19cfc-f34c-7ef3-87f4-0288c6c8ab69")
            .await
            .expect("recovered through thread/read");
        assert_eq!(rec.cwd, "/home/u/github");
        shutdown.cancel();
    }

    #[tokio::test]
    async fn rediscover_seeds_registry_without_clobbering_live() {
        use super::super::app_server::SessionRecord;
        let registry = SessionRegistry::default();
        // A live session already registered this id with a name; rediscovery
        // must not overwrite it.
        registry.lock().await.insert(
            "live".into(),
            SessionRecord {
                cfg: AppServerConfig::default(),
                cwd: "/live".into(),
                name: Some("keep-me".into()),
                env: std::collections::BTreeMap::new(),
                spawn_relay: false,
                started_at_ms: None,
            },
        );
        let entries = vec![
            ThreadEntry {
                id: "live".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: Some("from-inventory".into()),
                cwd: Some("/other".into()),
                source: Some("appServer".into()),
                status: None,
            },
            ThreadEntry {
                id: "rediscovered".into(),
                parent_id: None,
                originator: None,
                updated_at: None,
                preview: None,
                name: None,
                cwd: Some("/repo".into()),
                source: Some("appServer".into()),
                status: None,
            },
        ];
        // Drive the seeding directly (poll_threads needs a real codex binary).
        let mut guard = registry.lock().await;
        for (id, record) in owned_records(&entries, &AppServerConfig::default()) {
            guard.entry(id).or_insert(record);
        }
        drop(guard);
        let (live_name, live_cwd, rediscovered_cwd) = {
            let guard = registry.lock().await;
            (
                guard.get("live").and_then(|r| r.name.clone()),
                guard.get("live").map(|r| r.cwd.clone()),
                guard.get("rediscovered").map(|r| r.cwd.clone()),
            )
        };
        assert_eq!(live_name.as_deref(), Some("keep-me"));
        assert_eq!(live_cwd.as_deref(), Some("/live"));
        assert_eq!(rediscovered_cwd.as_deref(), Some("/repo"));
    }

    #[tokio::test]
    async fn reconcile_skips_app_server_owned_threads() {
        use super::super::app_server::SessionRecord;
        let (tx, mut rx) = mpsc::channel(8);
        let owned = SessionRegistry::default();
        owned.lock().await.insert(
            "owned1".into(),
            SessionRecord {
                cfg: AppServerConfig::default(),
                cwd: "/w".into(),
                name: None,
                env: std::collections::BTreeMap::new(),
                spawn_relay: false,
                started_at_ms: None,
            },
        );
        let inv = ThreadListInventory::new(
            ThreadListConfig::from_value(&json!({})),
            tx,
            CancellationToken::new(),
            owned,
            SeenIds::default(),
            crate::adapters::codex::thread_read::ServedIds::default(),
            None,
        );
        inv.reconcile(vec![ThreadEntry {
            id: "owned1".into(),
            parent_id: None,
            originator: None,
            updated_at: None,
            preview: Some("x".into()),
            name: None,
            cwd: None,
            source: Some("appServer".into()),
            status: Some("active".into()),
        }])
        .await;
        assert!(rx.try_recv().is_err(), "owned thread must not be re-emitted");
    }

    #[test]
    fn stating_archived_false_matches_the_omitted_default() {
        let p = thread_list_params(10, None, false);
        assert_eq!(p["archived"], json!(false));
        assert_eq!(p["limit"], json!(10));
        assert!(p.get("cursor").is_none());
    }

    #[test]
    fn archived_params_flip_for_an_archived_view() {
        assert_eq!(thread_list_params(10, Some("c1"), true)["archived"], json!(true));
        assert_eq!(thread_list_params(10, Some("c1"), true)["cursor"], json!("c1"));
    }

    #[test]
    fn only_thread_notifications_trigger_a_refresh() {
        for m in [
            "thread/started",
            "thread/status/changed",
            "thread/archived",
            "thread/unarchived",
            "thread/name/updated",
            "thread/deleted",
        ] {
            assert!(changes_inventory(m), "{m} should refresh the inventory");
        }
        for m in ["remoteControl/status/changed", "item/completed", "thread/tokenUsage/updated"] {
            assert!(!changes_inventory(m), "{m} must not refresh the inventory");
        }
    }

    /// The 15 s respawn is gone: with a reachable daemon, `thread/list` is
    /// answered over the shared socket even though `codex` does not exist on
    /// PATH, which a fallback spawn could not survive.
    #[tokio::test]
    async fn inventory_never_spawns_a_child_when_the_daemon_answers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("app-server.sock");
        let _srv = super::super::daemon::testserver::spawn(&sock, |method, params| {
            assert_eq!(method, "thread/list");
            assert_eq!(params["archived"], json!(false));
            json!({"data": [{"id": "018f0000-0000-7000-8000-000000000001", "cwd": "/w"}]})
        });

        let shutdown = CancellationToken::new();
        let shared = super::super::daemon::SharedDaemon::from_endpoint(
            super::super::daemon::DaemonEndpoint { socket: sock },
            shutdown.clone(),
        );
        let mut app = AppServerConfig::from_value(&json!({}));
        app.bin = "/nonexistent/codex-must-not-be-spawned".to_owned();

        let entries = poll_threads_any(&app, Some(&shared), 10).await.expect("served over the ws");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].cwd.as_deref(), Some("/w"));
        shutdown.cancel();
    }

    /// Without a daemon the stdio tier is still the one that runs.
    #[tokio::test]
    async fn inventory_falls_back_to_stdio_without_a_daemon() {
        let mut app = AppServerConfig::from_value(&json!({}));
        app.bin = "/nonexistent/codex".to_owned();
        assert!(poll_threads_any(&app, None, 10).await.is_err());
    }
}
