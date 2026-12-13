//! Opt-in periodic harness updates (`claude update`, `codex update`, each
//! ACP agent row's own command), then cycle the harness process when idle.
//!
//! Claude's cycle is left to its adapter, which already cycles a `claude
//! daemon` older than the CLI; codex is cycled from here. Both go through
//! [`crate::adapters::version_gate`].
//!
//! Never restarts `cctui-daemon` or touches its unit. Worker pods report
//! `managed-by-image` and never update: their harness is the baked image.
//! A failure waits for the next interval like a success does.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use cctui_proto::harness::{
    HARNESS_CLAUDE_CODE, HARNESS_CODEX, HarnessOutcome, HarnessReport, HarnessUpdatePolicy,
    HarnessVersion, HarnessVersions,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::adapters::claude_code::version_gate as claude_gate;
use crate::adapters::codex::{codex_version_gate as codex_gate, sandbox_probe};
use crate::adapters::version_gate::{self as gate, Decision, VersionGate};

const TICK: Duration = Duration::from_mins(1);
const UPDATE_TIMEOUT: Duration = Duration::from_mins(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const STATE_FILE: &str = "harness-update.json";
const OUTCOME_MAX_CHARS: usize = 300;

static POLICY: LazyLock<watch::Sender<Option<HarnessUpdatePolicy>>> =
    LazyLock::new(|| watch::Sender::new(None));

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::load()));

/// Bumped whenever [`report`] would change, so the supervisor sends a
/// heartbeat at once instead of at the next ping.
static REVISION: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

const VERSION_REFRESH: Duration = Duration::from_mins(5);

pub fn set_policy(policy: HarnessUpdatePolicy) {
    let policy = policy.normalized();
    POLICY.send_if_modified(|held| {
        if held.as_ref() == Some(&policy) {
            return false;
        }
        tracing::info!(?policy, "harness auto-update policy received");
        *held = Some(policy);
        true
    });
}

#[must_use]
pub fn report() -> HarnessReport {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    HarnessReport {
        policy: POLICY.borrow().clone(),
        versions: state.versions.clone(),
        outcomes: state.outcomes.values().cloned().collect(),
        managed_by_image: in_worker_pod(),
        codex_sandbox: sandbox_probe::last(),
        binaries: crate::adapter_probe::report(),
        health: crate::machine_health::last(),
    }
}

pub fn bump_revision() {
    REVISION.send_modify(|r| *r += 1);
}

/// Changes whenever [`report`] does.
#[must_use]
pub fn changes() -> watch::Receiver<u64> {
    REVISION.subscribe()
}

/// `CCTUI_HARNESS_AUTOUPDATE=0` forces the feature off on this machine,
/// whatever the server says.
#[must_use]
pub fn kill_switch() -> bool {
    std::env::var("CCTUI_HARNESS_AUTOUPDATE").is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
    })
}

/// A dispatched worker: its machine key comes from the environment, or it
/// runs under Kubernetes.
#[must_use]
pub fn in_worker_pod() -> bool {
    let set = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty());
    crate::harden::startup_var("CCTUI_MACHINE_KEY").is_some_and(|v| !v.is_empty())
        || set("KUBERNETES_SERVICE_HOST")
}

/// The harness update policy this daemon acts on.
///
/// Off when any of these holds, in order: the env kill switch, a worker pod,
/// a server without `self_update`, no policy received. Otherwise the server's
/// machine-over-instance resolved policy.
#[must_use]
pub fn local_policy(
    server: Option<&HarnessUpdatePolicy>,
    kill_switch: bool,
    worker_pod: bool,
    features: cctui_proto::features::FeatureSet,
) -> Option<HarnessUpdatePolicy> {
    if kill_switch || worker_pod || !features.contains(cctui_proto::features::Feature::SelfUpdate) {
        return None;
    }
    server.filter(|p| p.enabled).cloned()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    last_run: BTreeMap<String, DateTime<Utc>>,
    #[serde(default)]
    outcomes: BTreeMap<String, HarnessOutcome>,
    #[serde(default)]
    versions: HarnessVersions,
}

impl State {
    /// Whether the recorded version changed.
    fn record_version(&mut self, harness: &str, version: HarnessVersion) -> bool {
        if self.versions.get(harness) == Some(&version) {
            return false;
        }
        self.versions.insert(harness, version);
        true
    }
}

/// Unit tests never touch the state file the machine's live daemon reads.
fn state_paths() -> Vec<std::path::PathBuf> {
    if cfg!(test) {
        return Vec::new();
    }
    crate::runtime::state_candidates(STATE_FILE)
}

impl State {
    fn load() -> Self {
        state_paths()
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn persist(&self) {
        let Ok(json) = serde_json::to_string_pretty(self) else { return };
        if crate::runtime::record_at(&state_paths(), &json).is_none() {
            tracing::debug!("failed to persist harness update state");
        }
    }
}

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let out = f(&mut state);
    state.persist();
    out
}

fn record(harness: &str, outcome: String) {
    tracing::info!(harness, %outcome, "harness auto-update");
    with_state(|s| {
        s.outcomes.insert(
            harness.to_owned(),
            HarnessOutcome { harness: harness.to_owned(), outcome, at: Utc::now() },
        );
    });
    bump_revision();
}

/// Record what a harness reports about itself: the updater after a run, an
/// ACP session after `initialize`, the periodic version refresh. Only a
/// change bumps the report revision.
pub fn record_version(harness: &str, version: HarnessVersion) {
    let recheck = with_state(|s| {
        let recheck = local_network_recheck_due(harness, s.versions.get(harness), &version);
        s.record_version(harness, version).then_some(recheck)
    });
    let Some(recheck) = recheck else { return };
    bump_revision();
    if recheck
        && cfg!(target_os = "macos")
        && let Ok(rt) = tokio::runtime::Handle::try_current()
    {
        rt.spawn(crate::doctor::recheck_local_network());
    }
}

/// macOS keys claude's Local Network rule on its Mach-O UUID, which every
/// new claude CLI changes.
fn local_network_recheck_due(
    harness: &str,
    previous: Option<&HarnessVersion>,
    next: &HarnessVersion,
) -> bool {
    harness == HARNESS_CLAUDE_CODE
        && next.cli.is_some()
        && previous.is_some_and(|p| p.cli.is_some() && p.cli != next.cli)
}

#[must_use]
pub fn due(last: Option<DateTime<Utc>>, now: DateTime<Utc>, interval_hours: u32) -> bool {
    last.is_none_or(|t| now - t >= chrono::Duration::hours(i64::from(interval_hours)))
}

/// Outcome of one updater run, from the CLI version before and after and the
/// process result. The version comparison decides; the output only explains
/// a failure.
#[must_use]
pub fn classify(
    before: Option<&str>,
    after: Option<&str>,
    success: bool,
    stdout: &str,
    stderr: &str,
) -> String {
    if !success {
        return format!(
            "failed: {}",
            last_line(stderr).or_else(|| last_line(stdout)).unwrap_or("updater exited non-zero")
        );
    }
    match (before, after) {
        (Some(a), Some(b)) if a != b => format!("updated {a}→{b}"),
        (_, Some(_)) => "up to date".to_owned(),
        (_, None) => "failed: version unreadable after update".to_owned(),
    }
}

fn last_line(text: &str) -> Option<&str> {
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    Some(line.char_indices().nth(OUTCOME_MAX_CHARS).map_or(line, |(i, _)| &line[..i]))
}

pub type BusyProbe =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = gate::Busy> + Send>> + Send + Sync>;

pub struct Runner {
    claude_bin: String,
    codex_bin: String,
    codex_busy: BusyProbe,
    codex_gate: VersionGate,
}

impl Runner {
    #[must_use]
    pub fn new(claude_bin: String, codex_bin: String, codex_busy: BusyProbe) -> Self {
        Self { claude_bin, codex_bin, codex_busy, codex_gate: VersionGate::default() }
    }

    fn bin(&self, harness: &str) -> Option<&str> {
        match harness {
            HARNESS_CLAUDE_CODE => Some(&self.claude_bin),
            HARNESS_CODEX => Some(&self.codex_bin),
            other => crate::adapters::acp::rows::row(other).map(|r| r.bin),
        }
    }

    /// The command that updates `harness` in place, or `None` for a harness
    /// with no updater. Never another harness's command.
    fn update_command(&self, harness: &str) -> Option<(String, Vec<String>)> {
        match harness {
            HARNESS_CLAUDE_CODE => Some((self.claude_bin.clone(), vec!["update".to_owned()])),
            HARNESS_CODEX => Some((self.codex_bin.clone(), vec!["update".to_owned()])),
            other => {
                let command = crate::adapters::acp::rows::row(other)?.update?;
                let (bin, rest) = command.split_first()?;
                Some(((*bin).to_owned(), rest.iter().map(|a| (*a).to_owned()).collect()))
            }
        }
    }

    /// One pass: update every due harness in turn (never two at once), then
    /// give the codex gate a chance to cycle a stale app-server.
    pub async fn tick(&mut self, policy: &HarnessUpdatePolicy) {
        for harness in &policy.harnesses {
            let last =
                STATE.lock().unwrap_or_else(PoisonError::into_inner).last_run.get(harness).copied();
            if !due(last, Utc::now(), policy.interval_hours) {
                continue;
            }
            with_state(|s| s.last_run.insert(harness.clone(), Utc::now()));
            self.update(harness).await;
        }
        if policy.covers(HARNESS_CODEX) {
            self.cycle_codex().await;
        }
    }

    async fn cli_version(&self, harness: &str) -> Option<String> {
        let out = run(self.bin(harness)?, &["--version"], PROBE_TIMEOUT).await.ok()?;
        gate::parse_cli_version(&String::from_utf8_lossy(&out.stdout))
    }

    async fn update(&self, harness: &str) {
        let Some((bin, args)) = self.update_command(harness) else {
            record(harness, "unsupported harness".to_owned());
            return;
        };
        let Some(before) = self.cli_version(harness).await else {
            record(harness, "not installed".to_owned());
            return;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = match run(&bin, &args, UPDATE_TIMEOUT).await {
            Ok(out) => {
                let after = self.cli_version(harness).await;
                classify(
                    Some(&before),
                    after.as_deref(),
                    out.status.success(),
                    &String::from_utf8_lossy(&out.stdout),
                    &String::from_utf8_lossy(&out.stderr),
                )
            }
            Err(err) => format!("failed: {err}"),
        };
        record(harness, outcome);
        self.refresh_versions(harness).await;
        if harness == HARNESS_CODEX {
            // An update moves the binary, which is the only thing that can
            // change the verdict; the probe is cached against its realpath.
            sandbox_probe::refresh(&self.codex_bin).await;
        }
        crate::machine_health::refresh().await;
    }

    /// Re-probe every known harness so the report tracks a CLI auto-update
    /// or a `claude daemon` relaunch that happened outside cctui.
    pub async fn refresh_all_versions(&self) {
        for harness in [HARNESS_CLAUDE_CODE, HARNESS_CODEX] {
            self.refresh_versions(harness).await;
        }
    }

    /// A harness with no CLI on disk records nothing: an absent entry, not a
    /// blank one, is how the report says "not installed".
    async fn refresh_versions(&self, harness: &str) {
        let version = match harness {
            HARNESS_CODEX => {
                let v = codex_gate::probe_versions(&self.codex_bin).await;
                HarnessVersion { cli: v.cli, daemon: v.app_server }
            }
            HARNESS_CLAUDE_CODE => {
                let daemon = run(&self.claude_bin, &["daemon", "status"], PROBE_TIMEOUT)
                    .await
                    .ok()
                    .and_then(|o| {
                        claude_gate::parse_daemon_status(&String::from_utf8_lossy(&o.stdout))
                            .version
                    });
                HarnessVersion { cli: self.cli_version(harness).await, daemon }
            }
            _ => HarnessVersion { cli: self.cli_version(harness).await, daemon: None },
        };
        if version.cli.is_some() {
            record_version(harness, version);
        }
    }

    async fn cycle_codex(&mut self) {
        let versions = codex_gate::probe_versions(&self.codex_bin).await;
        if versions.cli.is_none() || versions.cli == versions.app_server {
            return;
        }
        let busy = (self.codex_busy)().await;
        match codex_gate::check(&mut self.codex_gate, &versions, busy, std::time::Instant::now()) {
            Decision::Nothing => {}
            Decision::Deferred { .. } => {
                let already = STATE
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .outcomes
                    .get(HARNESS_CODEX)
                    .is_some_and(|o| o.outcome == "deferred: busy");
                if !already {
                    record(HARNESS_CODEX, "deferred: busy".to_owned());
                }
            }
            Decision::Cycle { running, local, escalated } => {
                tracing::info!(%running, %local, escalated, "cycling idle codex app-server onto the new CLI");
                let outcome = match codex_gate::restart(&self.codex_bin).await {
                    Ok(()) => format!("updated {running}→{local}"),
                    Err(err) => format!("failed: {err}"),
                };
                record(HARNESS_CODEX, outcome);
                self.refresh_versions(HARNESS_CODEX).await;
            }
        }
    }
}

async fn run(bin: &str, args: &[&str], timeout: Duration) -> anyhow::Result<std::process::Output> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("PATH", crate::childenv::child_path())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::childenv::ScrubChildEnv::scrub_child_env(&mut cmd);
    tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("`{bin} {}` timed out", args.join(" ")))?
        .map_err(Into::into)
}

/// Background ticker.
///
/// Versions are refreshed at start and every [`VERSION_REFRESH`] whatever the
/// policy; updates run only once an enabled policy arrives. Worker pods
/// refresh nothing: their image fixes the versions.
pub fn spawn_loop(shutdown: CancellationToken) {
    let busy: BusyProbe = Arc::new(|| Box::pin(crate::adapters::codex::turns_in_flight()));
    let mut runner = Runner::new("claude".to_owned(), "codex".to_owned(), busy);
    let mut policy_rx = POLICY.subscribe();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut versions_at: Option<std::time::Instant> = None;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => {}
                _ = policy_rx.changed() => {}
            }
            let now = std::time::Instant::now();
            if !in_worker_pod()
                && versions_at.is_none_or(|t| now.duration_since(t) >= VERSION_REFRESH)
            {
                versions_at = Some(now);
                runner.refresh_all_versions().await;
            }
            let server = policy_rx.borrow_and_update().clone();
            let features = crate::serverfeatures::current();
            let Some(policy) =
                local_policy(server.as_ref(), kill_switch(), in_worker_pod(), features)
            else {
                continue;
            };
            runner.tick(&policy).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLAUDE_UPDATED: &str = "\
Current version: 2.1.279
Checking for updates to latest version...
Successfully updated from 2.1.279 to version 2.1.280
";
    const CLAUDE_LATEST: &str = "\
Current version: 2.1.280
Checking for updates to latest version...
Claude Code is up to date (2.1.280)
";
    const CLAUDE_ERROR: &str = "\
Error: Failed to install update
Check permissions on /home/you/.local/share/claude
";
    const CODEX_UPDATED: &str =
        "Updating Codex via `npm install -g @openai/codex`...\nUpdated codex 0.153.4 -> 0.155.0\n";
    const CODEX_ERROR: &str = "Error: failed to download release: network unreachable\n";

    fn on(harnesses: &[&str]) -> HarnessUpdatePolicy {
        HarnessUpdatePolicy {
            enabled: true,
            interval_hours: 24,
            harnesses: harnesses.iter().map(|h| (*h).to_owned()).collect(),
        }
    }

    #[test]
    fn claude_update_outcomes() {
        assert_eq!(
            classify(Some("2.1.279"), Some("2.1.280"), true, CLAUDE_UPDATED, ""),
            "updated 2.1.279→2.1.280"
        );
        assert_eq!(
            classify(Some("2.1.280"), Some("2.1.280"), true, CLAUDE_LATEST, ""),
            "up to date"
        );
        assert_eq!(
            classify(Some("2.1.280"), Some("2.1.280"), false, "", CLAUDE_ERROR),
            "failed: Check permissions on /home/you/.local/share/claude"
        );
    }

    #[test]
    fn codex_update_outcomes() {
        assert_eq!(
            classify(Some("0.153.4"), Some("0.155.0"), true, CODEX_UPDATED, ""),
            "updated 0.153.4→0.155.0"
        );
        assert_eq!(classify(Some("0.155.0"), Some("0.155.0"), true, "", ""), "up to date");
        assert_eq!(
            classify(Some("0.153.4"), Some("0.153.4"), false, "", CODEX_ERROR),
            "failed: Error: failed to download release: network unreachable"
        );
        assert_eq!(
            classify(Some("0.153.4"), None, true, "", ""),
            "failed: version unreadable after update"
        );
        assert_eq!(classify(None, None, false, "", ""), "failed: updater exited non-zero");
    }

    #[test]
    fn failure_text_is_bounded() {
        let long = "x".repeat(OUTCOME_MAX_CHARS * 2);
        assert_eq!(
            classify(None, None, false, "", &long).len(),
            "failed: ".len() + OUTCOME_MAX_CHARS
        );
    }

    #[test]
    fn policy_precedence() {
        use cctui_proto::features::{Feature, FeatureSet};
        let all = FeatureSet::all();
        let server = on(&["codex"]);
        assert_eq!(local_policy(Some(&server), false, false, all), Some(server.clone()));
        assert_eq!(local_policy(Some(&server), true, false, all), None, "env kill switch wins");
        assert_eq!(
            local_policy(Some(&server), false, true, all),
            None,
            "worker pods never self-update"
        );
        assert_eq!(local_policy(None, false, false, all), None, "off when nothing was received");
        assert_eq!(
            local_policy(Some(&server), false, false, all.without(Feature::SelfUpdate)),
            None,
            "a server without self_update drives no harness updates"
        );
        let off = HarnessUpdatePolicy { enabled: false, ..server };
        assert_eq!(local_policy(Some(&off), false, false, all), None);
        let resolved = HarnessUpdatePolicy::resolve(
            Some(&on(&["codex"])),
            Some(&HarnessUpdatePolicy::default()),
        );
        assert_eq!(
            local_policy(Some(&resolved), false, false, all),
            None,
            "machine override beats instance default"
        );
    }

    #[test]
    fn tests_never_resolve_the_live_state_file() {
        assert!(state_paths().is_empty());
    }

    #[test]
    fn interval_gates_reruns() {
        let t0 = Utc::now();
        assert!(due(None, t0, 24));
        assert!(!due(Some(t0), t0 + chrono::Duration::hours(23), 24));
        assert!(due(Some(t0), t0 + chrono::Duration::hours(24), 24));
    }

    /// Fake `codex` on disk: `update` bumps the CLI version file, `app-server
    /// daemon restart` copies it to the app-server file and logs the call.
    #[cfg(unix)]
    fn fake_codex(dir: &std::path::Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("codex");
        let d = dir.display();
        std::fs::write(dir.join("cli"), "0.153.4").unwrap();
        std::fs::write(dir.join("server"), "0.153.4").unwrap();
        std::fs::write(
            &bin,
            format!(
                r#"#!/bin/sh
case "$*" in
  --version) echo "codex-cli $(cat {d}/cli)" ;;
  update) echo 0.155.0 > {d}/cli; echo "Updated" ;;
  "app-server daemon version") printf '{{"status":"running","cliVersion":"%s","appServerVersion":"%s"}}\n' "$(cat {d}/cli)" "$(cat {d}/server)" ;;
  "app-server daemon restart") cp {d}/cli {d}/server; echo restart >> {d}/log ;;
  *) exit 2 ;;
esac
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "spawns fake harness shims"]
    async fn update_then_cycle_only_when_idle() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_codex(dir.path());
        let busy_flag = Arc::new(AtomicBool::new(true));
        let flag = busy_flag.clone();
        let probe: BusyProbe = Arc::new(move || {
            let busy = flag.load(Ordering::SeqCst);
            Box::pin(async move { Some(busy) })
        });
        let mut runner =
            Runner::new("claude-not-installed".into(), bin.display().to_string(), probe);
        with_state(|s| {
            s.last_run.remove(HARNESS_CODEX);
        });
        let policy = on(&[HARNESS_CODEX]);
        let log = dir.path().join("log");

        runner.tick(&policy).await;
        assert!(!log.exists(), "busy: no restart");
        assert_eq!(
            report().outcomes.iter().find(|o| o.harness == HARNESS_CODEX).unwrap().outcome,
            "deferred: busy"
        );

        busy_flag.store(false, Ordering::SeqCst);
        runner.tick(&policy).await;
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1, "idle: one restart");
        let r = report();
        assert_eq!(
            r.outcomes.iter().find(|o| o.harness == HARNESS_CODEX).unwrap().outcome,
            "updated 0.153.4→0.155.0"
        );
        let codex = r.versions.get(HARNESS_CODEX).cloned().unwrap();
        assert_eq!(codex.cli.as_deref(), Some("0.155.0"));
        assert_eq!(codex.daemon.as_deref(), Some("0.155.0"));

        runner.tick(&policy).await;
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().lines().count(),
            1,
            "not due, in sync: nothing"
        );
    }

    #[test]
    fn version_change_triggers_local_network_recheck() {
        let v = |cli: Option<&str>, daemon: Option<&str>| HarnessVersion {
            cli: cli.map(str::to_owned),
            daemon: daemon.map(str::to_owned),
        };
        let old = v(Some("2.1.0"), Some("2.1.0"));
        let updated = v(Some("2.1.1"), Some("2.1.0"));
        assert!(local_network_recheck_due(HARNESS_CLAUDE_CODE, Some(&old), &updated));
        assert!(
            !local_network_recheck_due(HARNESS_CLAUDE_CODE, Some(&old), &old),
            "same binary: the UUID is unchanged"
        );
        assert!(
            !local_network_recheck_due(
                HARNESS_CLAUDE_CODE,
                Some(&updated),
                &v(Some("2.1.1"), Some("2.1.1"))
            ),
            "a daemon relaunch onto the same CLI ships no new binary"
        );
        assert!(
            !local_network_recheck_due(HARNESS_CLAUDE_CODE, None, &old),
            "the first sighting is not a change"
        );
        assert!(!local_network_recheck_due(HARNESS_CLAUDE_CODE, Some(&old), &v(None, None)));
        assert!(!local_network_recheck_due(HARNESS_CODEX, Some(&old), &updated));
    }

    /// The heartbeat carries `report()` on every ping; the revision is what
    /// makes the supervisor send one at once, so only a real change bumps it.
    #[test]
    fn the_report_revision_moves_only_when_a_version_changes() {
        let mut state = State::default();
        let v1 = HarnessVersion { cli: Some("1.0.0".into()), daemon: Some("0.9.0".into()) };
        assert!(state.record_version("probe", v1.clone()), "a new version is a change");
        assert!(!state.record_version("probe", v1), "the same version is not");
        let relaunched = HarnessVersion { cli: Some("1.0.0".into()), daemon: Some("1.0.0".into()) };
        assert!(state.record_version("probe", relaunched), "a relaunched daemon is");

        let rx = changes();
        assert!(!rx.has_changed().unwrap(), "a fresh subscriber starts caught up");
        record_version(
            "revision-probe",
            HarnessVersion { cli: Some("2.0.0".into()), daemon: Some("2.0.0".into()) },
        );
        assert!(rx.has_changed().unwrap(), "a recorded change wakes the heartbeat");
        assert_eq!(
            report().versions.get("revision-probe").and_then(|v| v.daemon.as_deref()),
            Some("2.0.0")
        );
    }

    #[test]
    fn unknown_harness_has_no_updater() {
        let busy: BusyProbe = Arc::new(|| Box::pin(async { None }));
        let runner = Runner::new("claude".to_owned(), "codex".to_owned(), busy);
        assert_eq!(runner.bin(HARNESS_CLAUDE_CODE), Some("claude"));
        assert_eq!(runner.bin(HARNESS_CODEX), Some("codex"));
        assert_eq!(runner.bin("gemini"), Some("gemini"));
        assert_eq!(runner.bin("opencode"), None);
    }

    /// Each harness updates with its own command; a harness without one gets
    /// none at all, never `claude update`.
    #[test]
    fn update_command_is_per_harness_with_no_claude_fallback() {
        let busy: BusyProbe = Arc::new(|| Box::pin(async { None }));
        let runner = Runner::new("/opt/claude".to_owned(), "codex".to_owned(), busy);
        assert_eq!(
            runner.update_command(HARNESS_CLAUDE_CODE),
            Some(("/opt/claude".to_owned(), vec!["update".to_owned()]))
        );
        assert_eq!(
            runner.update_command(HARNESS_CODEX),
            Some(("codex".to_owned(), vec!["update".to_owned()]))
        );
        assert_eq!(
            runner.update_command("gemini"),
            Some((
                "npm".to_owned(),
                vec!["install".to_owned(), "-g".to_owned(), "@google/gemini-cli@latest".to_owned()]
            ))
        );
        for harness in ["opencode", "nobody", ""] {
            assert_eq!(runner.update_command(harness), None, "{harness}");
        }
        for row in crate::adapters::acp::rows::ROWS {
            let (bin, _) = runner.update_command(row.id).expect(row.id);
            assert_ne!(bin, "/opt/claude", "{}", row.id);
            assert_ne!(bin, "claude", "{}", row.id);
        }
    }

    #[test]
    fn a_recorded_version_lands_under_its_adapter_id() {
        record_version("gemini", HarnessVersion { cli: Some("0.62.0".into()), daemon: None });
        let r = report();
        assert_eq!(r.versions.get("gemini").and_then(|v| v.cli.as_deref()), Some("0.62.0"));
        with_state(|s| {
            s.versions.0.remove("gemini");
        });
    }
}
