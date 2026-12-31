//! `cctui-daemon doctor`: the machine-health probe and the harness version
//! split, run in the foreground.
//!
//! `--grant` relaunches the launchd agents so macOS re-asks for the privacy
//! grants their last binary change dropped, and registers `ClaudeCode.app`
//! when macOS cannot attribute `claude` for Local Network.

mod local_network;

use std::path::Path;
use std::time::Duration;

use cctui_proto::harness::{HarnessVersion, MachineHealth, version_skew};

use crate::adapters::claude_code::version_gate::{DaemonStatus, parse_daemon_status};
use crate::adapters::version_gate::parse_cli_version;
use crate::config::Config;
use crate::machine_health;

const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const RELAUNCH_SETTLE: Duration = Duration::from_secs(5);

pub struct Opts {
    pub grant: bool,
    /// Relaunch cctui-daemon too, which ends live codex and opencode sessions.
    pub yes: bool,
    /// Print the folder verdict alone; what `doctor` runs as a launchd job.
    pub folders_only: bool,
}

struct ClaudeVersions {
    version: HarnessVersion,
    /// `None` when `claude daemon status` did not answer.
    status: Option<DaemonStatus>,
}

async fn run(bin: &str, args: &[&str]) -> Option<String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("PATH", crate::childenv::child_path())
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn claude_versions() -> ClaudeVersions {
    let cli = run("claude", &["--version"]).await.and_then(|o| parse_cli_version(&o));
    let status = run("claude", &["daemon", "status"]).await.map(|o| parse_daemon_status(&o));
    ClaudeVersions {
        version: HarnessVersion { cli, daemon: status.as_ref().and_then(|s| s.version.clone()) },
        status,
    }
}

fn in_words(verdict: &MachineHealth) -> String {
    match verdict {
        MachineHealth::Ok => "ok".to_owned(),
        MachineHealth::FolderDenied { detail } => format!("folder access denied ({detail})"),
        MachineHealth::NetworkDenied { detail } => format!("network denied ({detail})"),
    }
}

fn print_health(verdict: &MachineHealth) {
    println!("{FOLDER_VERDICT}{}", in_words(verdict));
}

/// What the running daemon finds when it probes again: that is what refuses a
/// session. `None` when no daemon runs.
async fn ask_the_daemon() -> Option<MachineHealth> {
    crate::runtime::read().filter(|rt| crate::runtime::pid_alive(rt.pid))?;
    let verdict = machine_health::ask_the_daemon().await;
    match &verdict {
        Some(verdict) => println!("the running daemon: {}", in_words(verdict)),
        None => println!(
            "the running daemon: no answer; it checks by itself every 10 minutes, or restart it"
        ),
    }
    verdict
}

/// How to end what the running daemon reports, for good where that is possible.
fn way_out(verdict: &MachineHealth, launcher: Option<(&Path, bool)>) -> Option<String> {
    match (verdict, launcher) {
        (MachineHealth::Ok, _) => None,
        (MachineHealth::NetworkDenied { .. }, _) => Some(
            "allow cctui-daemon and claude under System Settings → Privacy & Security → Local \
             Network"
                .to_owned(),
        ),
        (MachineHealth::FolderDenied { .. }, Some((bundle, installed))) => {
            let install = "every update of the daemon drops this access until the launcher is \
                           there: run `cctui-daemon service install` once, then\n";
            let install = if installed { "" } else { install };
            Some(format!("{install}{}", crate::launcher::full_disk_access_fix(bundle)))
        }
        (MachineHealth::FolderDenied { .. }, None) => Some(
            "allow cctui-daemon under System Settings → Privacy & Security → Files and Folders"
                .to_owned(),
        ),
    }
}

fn print_way_out(verdict: &MachineHealth) {
    let bundle = crate::launcher::bundle_path();
    let launcher = bundle.as_deref().map(|b| (b, crate::launcher::is_current(b)));
    if let Some(steps) = way_out(verdict, launcher) {
        println!("\n{steps}");
    }
}

/// Unknown counts as busy: only a daemon that is not running, or one that
/// reports zero workers, may be relaunched.
fn relaunch_blocked(status: Option<&DaemonStatus>) -> bool {
    status.is_none_or(|s| s.version.is_some() && s.running_workers != Some(0))
}

async fn relaunch_claude_daemon(claude: &ClaudeVersions) {
    if relaunch_blocked(claude.status.as_ref()) {
        let workers = claude
            .status
            .as_ref()
            .and_then(|s| s.running_workers)
            .map_or_else(|| "an unknown number of".to_owned(), |n| n.to_string());
        println!(
            "claude daemon: {workers} live worker(s); not relaunched. Re-run `doctor --grant` \
             once they finish, or ask for a drain restart from the machine card"
        );
        return;
    }
    let res = tokio::task::spawn_blocking(|| {
        crate::adapters::claude_code::claude_service::restart("claude")
    })
    .await;
    match res {
        Ok(Ok(())) => println!("claude daemon: relaunched; accept its permission prompts"),
        Ok(Err(err)) => println!("claude daemon: relaunch failed: {err}"),
        Err(err) => println!("claude daemon: relaunch task failed: {err}"),
    }
}

fn relaunch_self(yes: bool) {
    if !yes {
        println!(
            "cctui-daemon: not relaunched (pass --yes; it ends live codex and opencode sessions \
             on this machine)"
        );
        return;
    }
    match crate::service::restart() {
        Ok(()) => println!("cctui-daemon: relaunched; accept its permission prompts"),
        Err(err) => println!("cctui-daemon: relaunch failed: {err}"),
    }
}

const SERVICE_PROBE_LABEL: &str = "dev.cctui.doctor";
const SERVICE_PROBE_WAIT: Duration = Duration::from_secs(20);
const FOLDER_VERDICT: &str = "machine health: ";

pub async fn daemon_runs_under_the_launcher() -> Option<bool> {
    let daemon = crate::runtime::read().filter(|rt| crate::runtime::pid_alive(rt.pid))?;
    let ppid = run("/bin/ps", &["-o", "ppid=", "-p", &daemon.pid.to_string()]).await?;
    let parent = run("/bin/ps", &["-o", "comm=", "-p", ppid.trim()]).await?;
    Some(parent.trim().ends_with("/cctui-launcher"))
}

/// A terminal has access of its own, so the folder probe is run as launchd
/// would run the daemon: a job of its own, started through the launcher.
async fn folder_verdict_as_the_service(bundle: &Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let launcher = crate::launcher::executable(bundle);
    let out = tempfile::NamedTempFile::new().ok()?;
    let _ = run("/bin/launchctl", &["remove", SERVICE_PROBE_LABEL]).await;
    run(
        "/bin/launchctl",
        &[
            "submit",
            "-l",
            SERVICE_PROBE_LABEL,
            "-o",
            out.path().to_str()?,
            "--",
            launcher.to_str()?,
            exe.to_str()?,
            "doctor",
            "--folders-only",
        ],
    )
    .await?;
    let deadline = tokio::time::Instant::now() + SERVICE_PROBE_WAIT;
    let verdict = loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let text = std::fs::read_to_string(out.path()).unwrap_or_default();
        if let Some(verdict) = folder_verdict(&text) {
            break Some(verdict);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
    };
    let _ = run("/bin/launchctl", &["remove", SERVICE_PROBE_LABEL]).await;
    verdict
}

fn folder_verdict(output: &str) -> Option<String> {
    let (line, _) = output.split_once('\n')?;
    line.strip_prefix(FOLDER_VERDICT).map(str::to_owned)
}

/// Returns what the user has to do about it, if anything.
async fn check_launcher() -> Option<String> {
    let bundle = crate::launcher::bundle_path()?;
    if !crate::launcher::is_current(&bundle) {
        println!(
            "launcher: not installed; every daemon update drops its Full Disk Access. \
             `cctui-daemon service install` sets it up"
        );
        return None;
    }
    match daemon_runs_under_the_launcher().await {
        Some(true) => println!("launcher: the daemon runs under it"),
        Some(false) => println!(
            "launcher: installed, but the daemon was not started by it; run \
             `cctui-daemon service install`"
        ),
        None => println!("launcher: installed, the daemon is not running"),
    }
    match folder_verdict_as_the_service(&bundle).await.as_deref() {
        Some("ok") => {
            println!("folders as the service sees them: ok");
            None
        }
        verdict => {
            println!(
                "folders as the service sees them: {}",
                verdict.unwrap_or("no answer (over SSH launchd may refuse the test)")
            );
            Some(crate::launcher::full_disk_access_fix(&bundle))
        }
    }
}

/// Re-run the Local Network check for a harness whose binary changed.
/// Logs only; does nothing off macOS.
pub async fn recheck_local_network(codex: bool) {
    if codex {
        local_network::recheck_codex(machine_health::server_url()).await;
    } else {
        local_network::recheck(machine_health::server_url()).await;
    }
}

pub async fn run_doctor(config_path: &Path, opts: Opts) -> anyhow::Result<()> {
    if opts.folders_only {
        print_health(&machine_health::probe(machine_health::probe_folders(), None).await);
        // A listing macOS blocks never returns, and a normal exit waits for it.
        std::process::exit(0);
    }
    let server_url = Config::load_from(&config_path.to_path_buf()).ok().map(|c| c.server_url);
    match &server_url {
        Some(url) => println!("server: {url}"),
        None => println!("server: not enrolled (network probe skipped)"),
    }

    let claude = claude_versions().await;
    println!(
        "claude: cli {} / daemon {}",
        claude.version.cli.as_deref().unwrap_or("not found"),
        claude.version.daemon.as_deref().unwrap_or("not running"),
    );
    let mut versions = cctui_proto::harness::HarnessVersions::default();
    versions.insert(cctui_proto::harness::HARNESS_CLAUDE_CODE, claude.version.clone());
    for (harness, cli, daemon) in version_skew(&versions) {
        println!("{harness}: daemon on {daemon}, CLI on {cli}: restart it when idle");
    }

    let folders = machine_health::probe_folders();
    for f in &folders {
        println!("probing folder {}", f.display());
    }
    let verdict = machine_health::probe(folders, server_url.as_deref()).await;
    println!("from this terminal: {}", in_words(&verdict));
    let by_the_daemon = ask_the_daemon().await;
    let left_to_do = check_launcher().await;
    let local_network = local_network::check(server_url.as_deref()).await;
    if let Some(check) = &local_network {
        local_network::print(check);
    }
    local_network::print_codex(server_url.as_deref()).await;
    match (&by_the_daemon, left_to_do) {
        (Some(verdict), _) if !verdict.is_ok() => print_way_out(verdict),
        (_, Some(steps)) => println!("\n{steps}"),
        _ => {}
    }

    if !opts.grant {
        return Ok(());
    }
    if !cfg!(target_os = "macos") {
        println!("--grant is macOS-only: there is no privacy grant to re-request here");
        return Ok(());
    }
    if let Some(check) = &local_network {
        local_network::register(check).await;
    }
    relaunch_claude_daemon(&claude).await;
    relaunch_self(opts.yes);
    tokio::time::sleep(RELAUNCH_SETTLE).await;
    if let Some(after) = ask_the_daemon().await
        && !after.is_ok()
    {
        println!("still denied");
        print_way_out(&after);
    }
    if local_network.is_some()
        && let Some(check) = local_network::check(server_url.as_deref()).await
    {
        local_network::print_after(&check);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(version: Option<&str>, running_workers: Option<usize>) -> DaemonStatus {
        DaemonStatus { version: version.map(str::to_owned), running_workers }
    }

    #[test]
    fn the_folder_verdict_is_read_once_its_line_is_complete() {
        assert_eq!(folder_verdict("machine health: o"), None);
        assert_eq!(folder_verdict("machine health: ok\n").as_deref(), Some("ok"));
        assert_eq!(
            folder_verdict("machine health: folder access denied (x)\nmore").as_deref(),
            Some("folder access denied (x)")
        );
    }

    #[test]
    fn a_blocked_folder_names_the_way_that_outlasts_updates() {
        let folder = MachineHealth::FolderDenied { detail: "list /d: EPERM".into() };
        let bundle = Path::new("/Applications/L.app");
        let missing = way_out(&folder, Some((bundle, false))).unwrap();
        assert!(missing.contains("`cctui-daemon service install` once"), "{missing}");
        assert!(missing.contains("Full Disk Access"), "{missing}");
        let there = way_out(&folder, Some((bundle, true))).unwrap();
        assert!(!there.contains("service install") && there.contains("/Applications/L.app"));
        assert!(way_out(&folder, None).unwrap().contains("Files and Folders"));
        let network = MachineHealth::NetworkDenied { detail: "x".into() };
        assert!(way_out(&network, Some((bundle, true))).unwrap().contains("Local Network"));
        assert_eq!(way_out(&MachineHealth::Ok, Some((bundle, false))), None);
    }

    #[test]
    fn live_or_unknown_workers_block_the_relaunch() {
        assert!(relaunch_blocked(Some(&status(Some("2.1.0"), Some(3)))));
        assert!(!relaunch_blocked(Some(&status(Some("2.1.0"), Some(0)))));
        assert!(
            relaunch_blocked(Some(&status(Some("2.1.0"), None))),
            "control unreachable: the count says nothing about what is alive"
        );
        assert!(relaunch_blocked(None), "a status that never answered is not idle");
        assert!(!relaunch_blocked(Some(&status(None, None))), "not running: nothing to protect");
    }
}
