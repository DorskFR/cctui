//! Persistent headless `attach` to `claude daemon` workers.
//!
//! A worker PTY stays parked and never reads its seeded prompt until a client
//! sends `op:"attach"`, which focuses it, resets its idle-retire timer and
//! blocks idle teardown. For every live, user-visible session we hold an
//! attach socket open, discarding the raw PTY bytes that follow the JSON ack;
//! no heartbeat is needed. A dropped connection is retried with backoff until
//! the driver reports the session gone.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use cctui_proto::backoff::Backoff;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

use super::discovery::Discovery;
use super::trust_prompt::TrustPromptDetector;

/// PTY geometry reported on attach. The worker only cares that *some* attacher
/// exists; the dispatch path uses the same 120x40, so we match it.
const ATTACH_COLS: u32 = 120;
const ATTACH_ROWS: u32 = 40;

/// Reconnect backoff bounds. Reset to `MIN` on every successful attach.
const BACKOFF_MIN: Duration = Duration::from_millis(500);
const BACKOFF_MAX: Duration = Duration::from_secs(10);

/// How often a held attach actively probes its worker's liveness.
///
/// Holding the socket open is normally sufficient to keep the worker focused
/// and the idle-retire timer reset, but that assumption is unverified: if the
/// worker idle-retires anyway, or the held socket half-opens (peer stops
/// sending and never FINs), the drain loop blocks reading PTY bytes forever
/// over a worker that already slept and cctui never notices (liveness was
/// otherwise purely time-derived server-side). So while we hold, we periodically
/// ask the daemon `has` whether the short we *believe* held is still alive.
const LIVENESS_PROBE_INTERVAL: Duration = Duration::from_secs(20);

/// Maximum quiet period on a held attach's read side before we treat the socket
/// as half-open. A healthy idle worker still gets a liveness probe at
/// `LIVENESS_PROBE_INTERVAL`, so a read that stalls well past it (without the
/// probe having reconnected us) means the peer wedged — map that to a `Retry`
/// reconnect rather than blocking on `read` indefinitely.
const READ_STALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Window over which the drain loop's bytes/min rate is computed; older byte
/// counts are dropped so the rate reflects recent output.
const BYTES_RATE_WINDOW: Duration = Duration::from_mins(1);

/// Minimum PTY quiet before a probe tick counts as an idle confirmation — a
/// worker that just emitted bytes is not idle.
const IDLE_OUTPUT_QUIET: Duration = Duration::from_secs(5);

/// Count of held attaches found dead by the periodic liveness probe.
/// The daemon has no metrics exporter, so this process-local counter is surfaced
/// in the `warn!` it accompanies, making the prod frequency of
/// held-but-dead workers visible in journald without new infra.
static HELD_ATTACH_FOUND_DEAD: AtomicU64 = AtomicU64::new(0);

/// Observable keep-alive state for one held short, surfaced by the session
/// diagnose report. Updated by the attach task as it cycles.
#[derive(Debug, Clone, Default)]
pub(super) struct AttachSnapshot {
    /// `connecting` (no cycle finished yet), `held`, or `reconnecting`.
    pub phase: String,
    /// Current reconnect backoff, when `phase == "reconnecting"`.
    pub backoff: Option<Duration>,
    /// Outcome + time of the last liveness `has` probe.
    pub last_probe_alive: Option<bool>,
    pub last_probe_at: Option<SystemTime>,
    /// When the drain loop last read PTY bytes for this short. The
    /// activity signal state derivation weighs against hook freshness.
    pub last_output_at: Option<SystemTime>,
    /// Start of the current bytes/min rate window.
    pub window_start: Option<SystemTime>,
    /// Bytes read since `window_start`.
    pub window_bytes: u64,
    /// Consecutive probe ticks observed with the PTY quiet — hysteresis input
    /// before state derivation flips the session to idle.
    pub idle_confirmations: u32,
    /// The folder-trust dialog is on the worker's screen.
    pub trust_prompt: bool,
    /// The keys that accept that dialog.
    pub trust_keys: super::trust_prompt::Keys,
    /// The session is past its startup, so the folder-trust dialog cannot
    /// appear any more and the PTY stream is no longer searched for it.
    pub trust_disarmed: bool,
    /// Sign-in URLs printed on the worker's screen, until the poll takes them.
    pub sign_in_urls: Vec<String>,
    /// When the current/most recent state was recorded.
    pub updated_at: Option<SystemTime>,
}

impl AttachSnapshot {
    /// Recent PTY throughput in bytes/min over the rolling window, or `None`
    /// when no output window is open.
    pub(super) fn bytes_per_min(&self, now: SystemTime) -> Option<f64> {
        let start = self.window_start?;
        let secs = now.duration_since(start).ok()?.as_secs_f64();
        if secs <= 0.0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        Some(self.window_bytes as f64 / secs * 60.0)
    }
}

/// Shared `short → AttachSnapshot` map: written by the attach tasks, read by
/// the diagnose path.
type AttachStatusMap = Arc<Mutex<HashMap<String, AttachSnapshot>>>;

/// Owns one persistent-attach task per live session `short`, reconciled
/// against the `list` snapshot on every poll tick.
pub(super) struct AttachManager {
    discovery: Discovery,
    /// Parent token: every per-session task is cancelled when this fires.
    shutdown: CancellationToken,
    /// `short` → child cancellation token for that session's attach task.
    tasks: HashMap<String, CancellationToken>,
    /// Keep-alive observability for diagnose.
    status: AttachStatusMap,
}

impl AttachManager {
    pub(super) fn new(discovery: Discovery, shutdown: CancellationToken) -> Self {
        Self { discovery, shutdown, tasks: HashMap::new(), status: AttachStatusMap::default() }
    }

    /// The current keep-alive snapshot for `short`, when an attach task is
    /// (or recently was) running for it.
    pub(super) fn snapshot(&self, short: &str) -> Option<AttachSnapshot> {
        self.status.lock().ok().and_then(|m| m.get(short).cloned())
    }

    pub(super) fn take_sign_in_urls(&self, short: &str) -> Vec<String> {
        self.status
            .lock()
            .ok()
            .and_then(|mut m| m.get_mut(short).map(|s| std::mem::take(&mut s.sign_in_urls)))
            .unwrap_or_default()
    }

    /// Stop looking for the folder-trust dialog on `short` for as long as it
    /// stays live, and drop a dialog already seen.
    pub(super) fn disarm_trust(&self, short: &str) {
        if let Ok(mut m) = self.status.lock()
            && let Some(s) = m.get_mut(short)
            && !s.trust_disarmed
        {
            tracing::debug!(%short, "folder-trust detection disarmed");
            s.trust_disarmed = true;
            s.trust_prompt = false;
        }
    }

    #[cfg(test)]
    pub(super) fn set_trust_prompt(&self, short: &str, visible: bool) {
        if let Ok(mut m) = self.status.lock() {
            m.entry(short.to_owned()).or_default().trust_prompt = visible;
        }
    }

    /// Spawn attach tasks for newly-seen shorts and cancel tasks for shorts
    /// that have left the live roster. Idempotent — safe to call every poll.
    pub(super) fn reconcile<'a, I>(&mut self, live: I)
    where
        I: IntoIterator<Item = &'a str>,
    {
        let live: std::collections::HashSet<&str> = live.into_iter().collect();

        // Drop tasks whose session is gone (cancellation closes the socket,
        // which detaches us server-side — focus-out is then emitted only if we
        // were the last attacher).
        self.tasks.retain(|short, cancel| {
            let keep = live.contains(short.as_str());
            if !keep {
                cancel.cancel();
                if let Ok(mut m) = self.status.lock() {
                    m.remove(short);
                }
            }
            keep
        });

        // Start tasks for sessions we aren't yet holding open.
        for short in live {
            if self.tasks.contains_key(short) {
                continue;
            }
            let cancel = self.shutdown.child_token();
            if let Ok(mut m) = self.status.lock() {
                m.insert(
                    short.to_owned(),
                    AttachSnapshot {
                        phase: "connecting".to_owned(),
                        updated_at: Some(SystemTime::now()),
                        ..AttachSnapshot::default()
                    },
                );
            }
            let task = AttachTask {
                discovery: self.discovery.clone(),
                short: short.to_owned(),
                cancel: cancel.clone(),
                status: self.status.clone(),
            };
            tokio::spawn(task.run());
            self.tasks.insert(short.to_owned(), cancel);
        }
    }

    /// Cancel every attach task — used on roster flush when the daemon goes
    /// away, so we don't keep dialing a dead socket.
    pub(super) fn cancel_all(&mut self) {
        for (_, cancel) in self.tasks.drain() {
            cancel.cancel();
        }
        if let Ok(mut m) = self.status.lock() {
            m.clear();
        }
    }
}

struct AttachTask {
    discovery: Discovery,
    short: String,
    cancel: CancellationToken,
    status: AttachStatusMap,
}

impl AttachTask {
    /// Record an observability update for this short. Best-effort;
    /// a poisoned lock just drops the update.
    fn note(&self, f: impl FnOnce(&mut AttachSnapshot)) {
        if let Ok(mut m) = self.status.lock() {
            let snap = m.entry(self.short.clone()).or_default();
            f(snap);
            snap.updated_at = Some(SystemTime::now());
        }
    }

    /// Record `n` PTY bytes read by the drain loop: stamp
    /// `last_output_at`, roll/extend the bytes/min window, and clear the idle
    /// hysteresis counter — output means the worker is not idle.
    fn note_output(&self, n: usize) {
        if n == 0 {
            return;
        }
        if let Ok(mut m) = self.status.lock() {
            let snap = m.entry(self.short.clone()).or_default();
            let now = SystemTime::now();
            let roll = snap
                .window_start
                .is_none_or(|ws| now.duration_since(ws).is_ok_and(|d| d > BYTES_RATE_WINDOW));
            if roll {
                snap.window_start = Some(now);
                snap.window_bytes = 0;
            }
            snap.window_bytes = snap.window_bytes.saturating_add(n as u64);
            snap.last_output_at = Some(now);
            snap.idle_confirmations = 0;
            snap.updated_at = Some(now);
        }
    }

    fn note_trust_prompt(&self, detector: &mut TrustPromptDetector, bytes: &[u8]) {
        let disarmed = self
            .status
            .lock()
            .ok()
            .is_some_and(|m| m.get(&self.short).is_some_and(|s| s.trust_disarmed));
        if disarmed {
            return;
        }
        let Some(visible) = detector.feed(bytes) else { return };
        tracing::info!(short = %self.short, visible, "folder-trust dialog");
        let keys = detector.accept_keys();
        self.note(|s| {
            s.trust_prompt = visible;
            s.trust_keys = keys;
            s.trust_disarmed = !visible;
        });
    }

    fn note_sign_in(&self, scanner: &mut crate::signin_link::Scanner, bytes: &[u8]) {
        let urls = scanner.scan(&String::from_utf8_lossy(bytes));
        if urls.is_empty() {
            return;
        }
        self.note(|s| {
            for url in urls {
                if !s.sign_in_urls.contains(&url) {
                    s.sign_in_urls.push(url);
                }
            }
        });
    }

    /// Count one idle confirmation for the hysteresis gate: a probe
    /// tick that found the PTY quiet for at least `IDLE_OUTPUT_QUIET`. Output
    /// resets the counter; state derivation only flips to idle after several.
    fn note_idle_tick(&self) {
        if let Ok(mut m) = self.status.lock()
            && let Some(snap) = m.get_mut(&self.short)
        {
            let quiet = snap.last_output_at.is_none_or(|t| {
                SystemTime::now().duration_since(t).is_ok_and(|d| d >= IDLE_OUTPUT_QUIET)
            });
            if quiet {
                snap.idle_confirmations = snap.idle_confirmations.saturating_add(1);
                snap.updated_at = Some(SystemTime::now());
            }
        }
    }

    async fn run(self) {
        let mut backoff = Backoff::new(BACKOFF_MIN, BACKOFF_MAX);
        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            match self.attach_once().await {
                AttachOutcome::Detached => {
                    // Clean detach (settle / kick / respawn): reconnect quickly
                    // in case the worker came back under the same short.
                    backoff.reset();
                }
                AttachOutcome::HeldDead => {
                    // Keep-alive FAILED: the liveness probe found the
                    // short we believe held no longer alive (idle-retired despite
                    // the held attacher), or the held socket stalled half-open.
                    // Reconnect promptly — a fresh `attach` re-seeds focus and
                    // re-registers the attacher if the worker is reachable; if it
                    // is truly gone the reject will downgrade us to Gone and the
                    // next poll drops us from the roster (where `resume_worker`
                    // can revive a still-revivable session).
                    backoff.reset();
                }
                AttachOutcome::Gone => {
                    // ENOJOB / EUNVERIFIED: the worker is unrecoverable under
                    // this short. The next poll will drop us from the roster
                    // and cancel this task; back off hard meanwhile so we don't
                    // hammer the socket.
                    backoff.saturate();
                }
                AttachOutcome::Unauthorized => {
                    // EAUTH: the control key is missing/rotated/wrong, so every
                    // attach will fail the same way until it's fixed. Back off
                    // hard like `Gone` so we don't hammer the socket, but unlike
                    // `Gone` the roster won't drop us — keep retrying so a
                    // regenerated key (re-read fresh each cycle) is picked up.
                    backoff.saturate();
                }
                AttachOutcome::Retry => {}
            }
            self.note(|s| {
                "reconnecting".clone_into(&mut s.phase);
                s.backoff = Some(backoff.peek());
            });
            if !backoff.sleep(&self.cancel).await {
                return;
            }
        }
    }

    /// One connect → attach → hold-until-EOF cycle. Returns how to proceed.
    async fn attach_once(&self) -> AttachOutcome {
        let Some(sock) = self.discovery.locate_live().await else {
            return AttachOutcome::Retry;
        };
        match self.dial_and_hold(&sock).await {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::debug!(short = %self.short, %err, "attach cycle failed");
                AttachOutcome::Retry
            }
        }
    }

    #[allow(clippy::cognitive_complexity)]
    async fn dial_and_hold(&self, sock: &Path) -> anyhow::Result<AttachOutcome> {
        let stream = UnixStream::connect(sock).await?;
        let (read_half, mut write_half) = stream.into_split();

        let attach_id = uuid::Uuid::new_v4().simple().to_string();
        let req = attach_request(&self.short, &attach_id);
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        write_half.write_all(line.as_bytes()).await?;
        write_half.flush().await?;

        // Read the single newline-delimited JSON ack.
        let mut reader = BufReader::new(read_half);
        let mut ack = String::new();
        let n = reader.read_line(&mut ack).await?;
        if n == 0 {
            // EOF before any ack — treat as a transient drop.
            return Ok(AttachOutcome::Retry);
        }
        let ack: Value = serde_json::from_str(ack.trim())?;
        if ack.get("ok") == Some(&Value::Bool(false)) {
            let code = ack.get("code").and_then(Value::as_str).unwrap_or("?");
            let outcome = classify_reject(code);
            // EAUTH means the control key is missing/rotated/wrong, so
            // keep-alive is globally broken — not a transient blip. Warn loud.
            if outcome == AttachOutcome::Unauthorized {
                tracing::warn!(
                    short = %self.short,
                    %code,
                    "attach unauthorized — daemon control key missing/rotated/wrong; \
                     keep-alive is broken until the key is fixed"
                );
            } else {
                tracing::debug!(short = %self.short, %code, "attach rejected");
            }
            return Ok(outcome);
        }

        tracing::debug!(short = %self.short, "attached (holding open to keep worker awake)");
        self.note(|s| {
            "held".clone_into(&mut s.phase);
            s.backoff = None;
        });

        // Attached. Drain the raw PTY byte stream, watching only for the
        // folder-trust dialog and sign-in URLs, until the server closes the connection
        // (detach/settle) or we're cancelled. We never write to the socket —
        // any bytes written would be injected as keys.
        //
        // Holding open is not trusted blind. A periodic `has`
        // probe verifies the worker we believe held is actually alive, and a
        // read-stall timeout catches a half-open socket whose peer wedged
        // without a FIN — either maps to a `HeldDead` reconnect instead of
        // blocking on `read` forever over a worker that already slept.
        let mut buf = [0_u8; 8192];
        let mut trust = TrustPromptDetector::default();
        let mut sign_in = crate::signin_link::Scanner::default();
        let mut probe = tokio::time::interval(LIVENESS_PROBE_INTERVAL);
        // First tick fires immediately; skip it so we don't probe a worker we
        // just confirmed reachable by attaching.
        probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        probe.tick().await;
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => {
                    // Dropping the socket detaches us server-side.
                    return Ok(AttachOutcome::Detached);
                }
                _ = probe.tick() => {
                    if let Some(outcome) = self.probe_liveness(sock).await {
                        return Ok(outcome);
                    }
                    self.note_idle_tick();
                }
                read = tokio::time::timeout(READ_STALL_TIMEOUT, reader.read(&mut buf)) => {
                    match read {
                        Ok(Ok(0)) => return Ok(AttachOutcome::Detached), // server FIN
                        Ok(Ok(n)) => {
                            self.note_output(n);
                            self.note_trust_prompt(&mut trust, &buf[..n]);
                            self.note_sign_in(&mut sign_in, &buf[..n]);
                        }
                        Ok(Err(err)) => {
                            tracing::debug!(short = %self.short, %err, "attach stream read error");
                            return Ok(AttachOutcome::Retry);
                        }
                        Err(_elapsed) => {
                            // Half-open: no bytes AND no FIN for far longer than
                            // the probe interval. Verify before bailing so a
                            // genuinely-idle-but-alive worker isn't churned.
                            if let Some(outcome) = self.probe_liveness(sock).await {
                                return Ok(outcome);
                            }
                            tracing::warn!(
                                short = %self.short,
                                timeout_s = READ_STALL_TIMEOUT.as_secs(),
                                "held attach read stalled past timeout but worker still alive — \
                                 reconnecting to clear a possibly half-open socket"
                            );
                            return Ok(AttachOutcome::HeldDead);
                        }
                    }
                }
            }
        }
    }

    /// Liveness probe for a held attach: ask the daemon `has` whether
    /// the short we believe held is still alive. Returns `Some(HeldDead)` when the
    /// worker reports not-alive — keep-alive has failed and the caller should
    /// reconnect/re-dispatch — or `None` when it is alive (or the probe couldn't
    /// be run, e.g. the socket is momentarily gone) so the hold continues.
    async fn probe_liveness(&self, sock: &Path) -> Option<AttachOutcome> {
        let req = json!({"proto": 1, "op": "has", "short": self.short});
        match super::socket::one_shot(sock, &req).await {
            Ok(resp) => {
                let alive = has_reports_alive(&resp);
                self.note(|s| {
                    s.last_probe_alive = Some(alive);
                    s.last_probe_at = Some(SystemTime::now());
                });
                if alive {
                    return None;
                }
                let count = HELD_ATTACH_FOUND_DEAD.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(
                    short = %self.short,
                    held_attach_found_dead_total = count,
                    "held attach found dead — worker idle-retired despite the keep-alive \
                     attacher; reconnecting to re-seed focus / let the poll revive it"
                );
                Some(AttachOutcome::HeldDead)
            }
            // Probe couldn't run (socket gone / transient). Don't tear down a
            // possibly-healthy hold on a probe blip — the read side or the next
            // probe tick will catch a real death.
            Err(err) => {
                tracing::debug!(short = %self.short, %err, "liveness probe failed; holding");
                None
            }
        }
    }
}

/// Build the `attach` request the daemon validates (zod
/// `discriminatedUnion("op")`): `proto` must be the integer `1`, `short` an
/// 8-char hex id, `cols`/`rows` ints in `1..=10000`. `caps` is optional but
/// when present `terminal`/`mux`/`ssh` are its required members.
pub(super) fn attach_request(short: &str, attach_id: &str) -> Value {
    let mut req = json!({
        "proto": 1,
        "op": "attach",
        "short": short,
        "cols": ATTACH_COLS,
        "rows": ATTACH_ROWS,
        "attachId": attach_id,
        "caps": { "terminal": Value::Null, "mux": Value::Null, "ssh": false },
    });
    // Claude Code ≥2.1.168 gates `attach` behind the daemon control key;
    // echo it back when present, or the daemon rejects with EAUTH.
    if let (Some(obj), Some(key)) = (req.as_object_mut(), super::socket::control_key()) {
        obj.insert("auth".to_owned(), Value::String(key));
    }
    req
}

/// Interpret a daemon `has` response: the worker is alive only when
/// the daemon explicitly says so. A missing/non-bool `alive` field, or a
/// `{ok:false}` ack, is treated as NOT alive — the conservative reading for a
/// keep-alive liveness check, so an ambiguous answer triggers a reconnect rather
/// than masking a dead worker.
fn has_reports_alive(resp: &Value) -> bool {
    if resp.get("ok") == Some(&Value::Bool(false)) {
        return false;
    }
    resp.get("alive").and_then(Value::as_bool).unwrap_or(false)
}

/// Map an attach-reject `code` (the daemon's `{ok:false, code}` ack) to the
/// reconnect outcome. EAUTH is auth-class (Claude Code ≥2.1.168 gates `attach`
/// behind the control key): keep-alive is globally broken until the key
/// is fixed, so it must NOT fall into the silent transient-retry bucket.
fn classify_reject(code: &str) -> AttachOutcome {
    match code {
        // Worker is dead / unverifiable under this short — stop dialing.
        "ENOJOB" | "EUNVERIFIED" => AttachOutcome::Gone,
        // Control key missing/rotated/wrong — back off hard but keep retrying so
        // a regenerated key (re-read fresh each cycle) is picked up.
        "EAUTH" => AttachOutcome::Unauthorized,
        // Respawning / starting — retry with backoff.
        _ => AttachOutcome::Retry,
    }
}

/// What an attach cycle tells the reconnect loop to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachOutcome {
    /// Clean detach (server FIN / cancel) — reconnect promptly.
    Detached,
    /// Keep-alive verification FAILED: the periodic liveness probe
    /// found the held short not-alive (idle-retired despite the attacher), or the
    /// held socket stalled half-open. Reconnect promptly to re-seed focus / let
    /// the poll revive the session, rather than blocking on a dead hold.
    HeldDead,
    /// Worker unrecoverable under this short — back off hard, await roster drop.
    Gone,
    /// Daemon control key missing/rotated/wrong (EAUTH) — keep-alive is globally
    /// broken. Back off hard like `Gone`, but keep retrying so a regenerated key
    /// is picked up on the next cycle.
    Unauthorized,
    /// Transient failure — exponential backoff.
    Retry,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire format the daemon's zod schema accepts — guards against a
    /// silent drift that would make every attach 400 with `EPROTO`/`EUNKNOWN`.
    #[test]
    fn attach_request_matches_schema() {
        let req = attach_request("a1b2c3d4", "deadbeef");
        assert_eq!(req["proto"], json!(1)); // integer, not "1"
        assert_eq!(req["op"], json!("attach"));
        assert_eq!(req["short"], json!("a1b2c3d4"));
        assert!(req["cols"].as_u64().is_some_and(|c| (1..=10_000).contains(&c)));
        assert!(req["rows"].as_u64().is_some_and(|r| (1..=10_000).contains(&r)));
        assert_eq!(req["attachId"], json!("deadbeef"));
        // caps: terminal/mux/ssh are the required members.
        assert_eq!(req["caps"]["terminal"], Value::Null);
        assert_eq!(req["caps"]["mux"], Value::Null);
        assert_eq!(req["caps"]["ssh"], json!(false));
    }

    /// EAUTH (control key missing/rotated/wrong) must map to `Unauthorized`, not
    /// the silent `Retry` bucket — otherwise keep-alive loops forever at debug
    /// level and every session crosses the 60s idle-retire.
    #[test]
    fn eauth_maps_to_unauthorized_not_retry() {
        assert_eq!(classify_reject("EAUTH"), AttachOutcome::Unauthorized);
        assert_ne!(classify_reject("EAUTH"), AttachOutcome::Retry);
        // The dead-worker codes still stop dialing.
        assert_eq!(classify_reject("ENOJOB"), AttachOutcome::Gone);
        assert_eq!(classify_reject("EUNVERIFIED"), AttachOutcome::Gone);
        // Unknown / transient codes still retry.
        assert_eq!(classify_reject("ERESPAWN"), AttachOutcome::Retry);
        assert_eq!(classify_reject("?"), AttachOutcome::Retry);
    }

    /// The liveness probe treats only an explicit `alive:true` as
    /// alive; anything ambiguous (missing field, ok:false, non-bool) is dead, so
    /// a held-but-dead worker is never masked into a quiet hold.
    #[test]
    fn has_reports_alive_is_conservative() {
        assert!(has_reports_alive(&json!({"ok": true, "alive": true})));
        assert!(!has_reports_alive(&json!({"ok": true, "alive": false})));
        // Idle-retired / unknown short: no `alive` field → not alive.
        assert!(!has_reports_alive(&json!({"ok": true})));
        // Rejected probe → not alive.
        assert!(!has_reports_alive(&json!({"ok": false, "code": "ENOJOB"})));
        // Defensive: a non-bool `alive` must not read as alive.
        assert!(!has_reports_alive(&json!({"alive": "yes"})));
    }

    /// A tracked short's drain loop records PTY output (last-seen + bytes/min
    /// window) and idle confirmations, and output resets the idle counter — the
    /// raw activity signal feeds into state derivation.
    #[test]
    fn note_output_and_idle_track_activity() {
        let status = AttachStatusMap::default();
        let task = AttachTask {
            discovery: Discovery::with_base(std::env::temp_dir()),
            short: "aaaaaaaa".to_owned(),
            cancel: CancellationToken::new(),
            status: status.clone(),
        };
        // Mirrors reconcile's seeding: ticks only count for seeded shorts.
        status.lock().unwrap().insert("aaaaaaaa".to_owned(), AttachSnapshot::default());

        // No output yet: idle ticks accumulate for the hysteresis gate.
        task.note_idle_tick();
        task.note_idle_tick();
        assert_eq!(status.lock().unwrap()["aaaaaaaa"].idle_confirmations, 2);

        // Output stamps last_output_at, opens a byte window, and resets idle.
        task.note_output(4096);
        let snap = status.lock().unwrap()["aaaaaaaa"].clone();
        assert_eq!(snap.idle_confirmations, 0);
        assert!(snap.last_output_at.is_some());
        assert_eq!(snap.window_bytes, 4096);
        let bpm = snap.bytes_per_min(SystemTime::now()).unwrap();
        assert!(bpm > 0.0, "flowing bytes → positive rate, got {bpm}");

        // A zero-length read is not output; counters unchanged.
        task.note_output(0);
        assert_eq!(status.lock().unwrap()["aaaaaaaa"].window_bytes, 4096);
    }

    #[test]
    fn a_sign_in_url_in_the_held_stream_is_handed_over_once() {
        let mut mgr = AttachManager::new(
            Discovery::with_base(std::env::temp_dir()),
            CancellationToken::new(),
        );
        mgr.tasks.insert("aaaaaaaa".to_owned(), CancellationToken::new());
        let task = AttachTask {
            discovery: Discovery::with_base(std::env::temp_dir()),
            short: "aaaaaaaa".to_owned(),
            cancel: CancellationToken::new(),
            status: mgr.status.clone(),
        };
        let url = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&state=Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1Ua";
        let frame =
            format!("Use the URL below to sign in:\r\n{url}\r\nPaste code here if prompted >");
        let mut scanner = crate::signin_link::Scanner::default();
        let (head, tail) = frame.as_bytes().split_at(70);
        task.note_sign_in(&mut scanner, head);
        assert!(mgr.take_sign_in_urls("aaaaaaaa").is_empty());
        task.note_sign_in(&mut scanner, tail);
        assert_eq!(mgr.take_sign_in_urls("aaaaaaaa"), [url]);
        assert!(mgr.take_sign_in_urls("aaaaaaaa").is_empty());
    }

    #[test]
    fn note_trust_prompt_flags_the_snapshot() {
        let status = AttachStatusMap::default();
        let task = AttachTask {
            discovery: Discovery::with_base(std::env::temp_dir()),
            short: "aaaaaaaa".to_owned(),
            cancel: CancellationToken::new(),
            status: status.clone(),
        };
        let mut detector = TrustPromptDetector::default();
        let frame = "Is this a project you created or one\x1b[1Cyou trust?\r\n\
                     \x1b[36m❯ 1. Yes, I\x1b[1Ctrust this folder\x1b[39m\r\n  2. No, exit\r\n";
        task.note_trust_prompt(&mut detector, frame.as_bytes());
        assert!(status.lock().unwrap()["aaaaaaaa"].trust_prompt);
        assert_eq!(status.lock().unwrap()["aaaaaaaa"].trust_keys, [b"\r".as_slice()]);
        task.note_trust_prompt(&mut detector, "─".repeat(200).as_bytes());
        assert!(!status.lock().unwrap()["aaaaaaaa"].trust_prompt);
    }

    fn trust_task(status: &AttachStatusMap) -> AttachTask {
        AttachTask {
            discovery: Discovery::with_base(std::env::temp_dir()),
            short: "aaaaaaaa".to_owned(),
            cancel: CancellationToken::new(),
            status: status.clone(),
        }
    }

    #[test]
    fn recorded_startup_dialog_flags_the_snapshot() {
        let status = AttachStatusMap::default();
        let task = trust_task(&status);
        let mut detector = TrustPromptDetector::default();
        task.note_trust_prompt(&mut detector, include_bytes!("fixtures/trust_dialog_2.1.345.bin"));
        let snap = status.lock().unwrap()["aaaaaaaa"].clone();
        assert!(snap.trust_prompt && !snap.trust_disarmed);
        assert_eq!(snap.trust_keys, [b"\x1b[B".as_slice(), b"\r"]);
    }

    #[test]
    fn spoofed_dialog_after_startup_is_ignored_across_reconnects() {
        let status = AttachStatusMap::default();
        let task = trust_task(&status);
        let mut detector = TrustPromptDetector::default();
        task.note_trust_prompt(&mut detector, "\u{2500}".repeat(9000).as_bytes());
        assert!(status.lock().unwrap()["aaaaaaaa"].trust_disarmed);

        let mut reconnected = TrustPromptDetector::default();
        let spoof = super::super::trust_prompt::spoofed_permission_frame();
        task.note_trust_prompt(&mut reconnected, &spoof);
        assert!(!status.lock().unwrap()["aaaaaaaa"].trust_prompt);
    }

    #[test]
    fn disarm_trust_drops_a_seen_dialog() {
        let mgr = AttachManager::new(
            Discovery::with_base(std::env::temp_dir()),
            CancellationToken::new(),
        );
        mgr.set_trust_prompt("aaaaaaaa", true);
        mgr.disarm_trust("aaaaaaaa");
        let snap = mgr.snapshot("aaaaaaaa").unwrap();
        assert!(snap.trust_disarmed && !snap.trust_prompt);
    }

    /// Reconcile spawns one task per live short and cancels tasks whose session
    /// has left the roster. Discovery points at an empty base, so the spawned
    /// tasks just spin on `locate_live() == None` (harmless) — we only assert
    /// the bookkeeping here.
    #[tokio::test]
    async fn reconcile_tracks_live_shorts() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = Discovery::with_base(dir.path().to_path_buf());
        let shutdown = CancellationToken::new();
        let mut mgr = AttachManager::new(discovery, shutdown.clone());

        mgr.reconcile(["aaaaaaaa", "bbbbbbbb"]);
        assert_eq!(mgr.tasks.len(), 2);
        let token_a = mgr.tasks["aaaaaaaa"].clone();
        // Diagnose observability: a tracked short has a snapshot.
        assert!(mgr.snapshot("aaaaaaaa").is_some());

        // Drop one, keep one, add one.
        mgr.reconcile(["bbbbbbbb", "cccccccc"]);
        assert_eq!(mgr.tasks.len(), 2);
        assert!(token_a.is_cancelled(), "dropped short's task must be cancelled");
        assert!(mgr.tasks.contains_key("bbbbbbbb"));
        assert!(mgr.tasks.contains_key("cccccccc"));
        assert!(mgr.snapshot("aaaaaaaa").is_none(), "dropped short's snapshot must be removed");

        mgr.cancel_all();
        assert!(mgr.tasks.is_empty());
        assert!(mgr.snapshot("bbbbbbbb").is_none());
        shutdown.cancel();
    }
}
