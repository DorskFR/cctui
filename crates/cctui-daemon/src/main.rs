use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tokio_util::sync::CancellationToken;

use cctui_daemon::client::{AuthRejected, ServerClient};
use cctui_daemon::config::Config;
use cctui_daemon::supervisor::Supervisor;
use cctui_daemon::{adapters, fatal, runlock, runtime, selfupdate, service};

#[derive(Parser)]
#[command(
    name = "cctui-daemon",
    about = "Per-machine agent supervisor for cctui",
    version = selfupdate::version_display()
)]
struct Cli {
    #[arg(long, env = "CCTUI_DAEMON_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enrol a machine with a cctui-server. Without a target this machine:
    /// mint a machine key and write it to the local config file. With an
    /// `[user@]host` ssh target: one-shot remote install — push the
    /// right daemon binary through the server's release proxy, enroll, write
    /// the remote config, install + start the systemd user service, and wait
    /// until the machine shows connected in the fleet. Idempotent: re-running
    /// upgrades/repairs an existing install.
    Enroll {
        /// ssh target (`user@host` or an ssh-config alias) for remote
        /// enrolment. Omit to enroll this machine locally.
        ssh_target: Option<String>,
        #[arg(long)]
        server_url: String,
        /// Token that may enroll machines. In the environment it stays out of
        /// the process list and the shell history.
        #[arg(long, env = "CCTUI_ENROLL_TOKEN", hide_env_values = true)]
        token: String,
        /// Machine name. Required for local enrolment; defaults to the remote
        /// hostname for remote enrolment.
        #[arg(long)]
        name: Option<String>,
        /// Machine kind: `persistent` (default, a real dev machine) or
        /// `ephemeral` (a dispatch/worker pod — hidden from the New-session
        /// picker and reaped once stale;).
        #[arg(long, default_value = "persistent")]
        kind: String,
        /// Has no effect: a machine key never expires. Kept for old scripts.
        #[arg(long)]
        permanent: bool,
        /// Seconds to wait for the remote daemon to connect before failing
        /// the verification step (remote enrolment only).
        #[arg(long, default_value_t = 90)]
        verify_timeout_secs: u64,
    },
    /// Connect to the configured server and supervise adapters.
    Run {
        /// Disable the periodic auto-update poller. Equivalent to
        /// `CCTUI_DAEMON_AUTOUPDATE=0`.
        #[arg(long)]
        no_auto_update: bool,
    },
    /// Print the resolved configuration (`machine_key` redacted).
    Status,
    /// Internal: the Claude Code `AskUserQuestion` PreToolUse/PostToolUse hook
    /// command. Reads the hook JSON on stdin and forwards the pending
    /// question (or its resolution) to the running daemon over `--sock`.
    /// Observe-only: prints nothing and always exits 0.
    AskHook {
        /// Hook phase: `pre` (question appeared), `post` (answered), or `perm`
        /// (a tool-permission `PreToolUse` hook that blocks and long-polls the
        /// daemon for an allow/deny decision), or `perm-ask` (the same for a
        /// `PermissionRequest` hook, while the dialog is on the screen).
        #[arg(long)]
        event: String,
        /// Daemon socket to deliver to.
        #[arg(long)]
        sock: PathBuf,
        /// Whip mode (🐎): after forwarding the question for UI visibility,
        /// emit a `PreToolUse` deny decision so the form never renders and the
        /// model is told to decide and keep working.
        #[arg(long)]
        deny: bool,
    },
    /// Internal: the stdio MCP server exposing the `CctuiAgent` tool to a
    /// claude session. Registered by the per-session MCP config the daemon
    /// writes at launch; relays each tool call to the running daemon over
    /// `--sock`, which owns the spawn path.
    McpAgent {
        /// Session the tool call is made on behalf of. Fixed at launch so a
        /// session can never spawn as another.
        #[arg(long)]
        session: String,
        /// Daemon socket serving the agent tool.
        #[arg(long)]
        sock: PathBuf,
        /// Comma-separated tools to offer; absent offers every tool.
        #[arg(long)]
        tools: Option<String>,
    },
    /// Internal: the Claude Code `SessionStart` hook that holds the first turn
    /// until the session's MCP relay has connected, so a prompt calling
    /// `CctuiAgent` on turn 1 does not race it. Always exits 0 — a relay that
    /// never connects costs the session a bounded wait, never its launch.
    McpWait {
        /// Session whose relay is awaited.
        #[arg(long)]
        session: String,
        /// Daemon socket serving the agent tool.
        #[arg(long)]
        sock: PathBuf,
        /// Seconds to wait before releasing the turn anyway.
        #[arg(long, default_value_t = 8)]
        timeout: u64,
    },
    /// Internal: the Claude Code `Stop` hook for whip mode (🐎). Reads
    /// the hook JSON on stdin; exits 2 with guidance on stderr when the final
    /// message reads as a graceful early exit / hand-back, else exits 0.
    WhipStopHook {
        /// Per-session whip phrase override file written by the daemon
        /// at spawn. Absent/unreadable → the compiled default phrase list.
        #[arg(long)]
        phrases: Option<PathBuf>,
        /// Daemon socket the allowed stop is reported to as a turn end.
        #[arg(long)]
        sock: Option<PathBuf>,
    },
    /// Internal: adapts a harness's hook payload for a cctui hook rule.
    HookShim {
        #[command(subcommand)]
        shim: cctui_daemon::hook_policy::shim::ShimCmd,
    },
    /// Check for a newer release, swap the binary in place, and have the
    /// running daemon re-exec onto it (same process, live sessions kept).
    Update,
    /// Probe this machine's health in the foreground: folder and network
    /// access as the daemon sees them, plus the `claude` CLI / `claude daemon`
    /// version split.
    Doctor {
        /// macOS only: relaunch `claude daemon` (when idle) and, with `--yes`,
        /// cctui-daemon, so every dropped privacy grant is asked for again.
        #[arg(long)]
        grant: bool,
        /// Also relaunch cctui-daemon, ending live codex and opencode sessions.
        #[arg(long)]
        yes: bool,
        #[arg(long, hide = true)]
        folders_only: bool,
    },
    /// Exercise start-up paths that `--version` skips (TLS client setup) and
    /// exit 0; release builds run it before publishing.
    Selfcheck,
    /// Install / uninstall the cctui-daemon systemd user service.
    Service {
        #[command(subcommand)]
        cmd: ServiceCmd,
    },
    /// Mask secrets in this machine's Claude Code transcripts with the
    /// built-in detectors and print a JSON report (fingerprints, never
    /// values). Codex rollouts are scanned, never rewritten; a live session's
    /// file is never rewritten.
    ScrubTranscripts {
        /// Report what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Expose a local dev server (127.0.0.1:<port>) as a preview URL through
    /// the cctui server, owner-only. Run from inside an agent session.
    Preview {
        #[command(subcommand)]
        cmd: PreviewCmd,
    },
}

#[derive(Subcommand)]
enum PreviewCmd {
    /// Register the port and print the preview URL.
    Open {
        #[arg(long)]
        port: u16,
        /// Defaults to `$CCTUI_SESSION_ID`.
        #[arg(long)]
        session: Option<String>,
    },
    /// Drop the preview for the port.
    Close {
        #[arg(long)]
        port: u16,
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Write the user-systemd unit, reload, enable, and start it.
    Install,
    /// Stop + disable the unit and remove the user-systemd file.
    Uninstall,
    /// Restart the running cctui-daemon service. Ends every live codex and
    /// opencode session on this machine; `update` swaps binaries without that.
    Restart {
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Show the service manager status and the most recent daemon logs.
    Status,
    /// Print the embedded unit content to stdout (for manual install).
    Unit,
}

/// Print resolved config plus the version split: the binary this CLI is, and
/// the version of the service actually running (from the runtime state file).
fn print_status(path: &PathBuf) -> anyhow::Result<()> {
    if !Config::exists_at(path) {
        println!("config: {} (not found)", path.display());
        println!(
            "enrolled: no — run `cctui-daemon enroll --server-url <url> --token <token> --name <name>`"
        );
        println!("service: {}", if service::is_active() { "running" } else { "not running" });
        println!("binary version: {}", selfupdate::version_display());
        return Ok(());
    }
    let cfg = Config::load_from(path)?;
    println!("config: {}", path.display());
    println!("server_url: {}", cfg.server_url);
    if let Some(id) = cfg.machine_id {
        println!("machine_id: {id}");
    }
    println!("machine_key: <redacted>");
    println!("update channel: {}", cfg.update_channel());
    println!("service: {}", if service::is_active() { "running" } else { "not running" });
    println!("binary version: {}", selfupdate::version_display());
    match runtime::read() {
        Some(rt) if runtime::pid_alive(rt.pid) => {
            println!("running version: {} (pid {}, since {})", rt.version, rt.pid, rt.started_at);
        }
        Some(rt) => println!(
            "running version: none — last run was {} (pid {}, since {}, no longer alive)",
            rt.version, rt.pid, rt.started_at
        ),
        None => println!("running version: unknown (daemon has not run on this machine)"),
    }
    match cctui_daemon::counters::read_snapshot() {
        Some(snap) => println!("{}", snap.render()),
        None => println!("bandwidth: unavailable (daemon has not reported yet)"),
    }
    Ok(())
}

fn auto_update_enabled(flag: bool) -> bool {
    if flag {
        return false;
    }
    !matches!(std::env::var("CCTUI_DAEMON_AUTOUPDATE").as_deref(), Ok("0" | "false"))
}

/// Retries transient auth failures so a server outage / no-network boot never
/// exits the service into a launchd/systemd respawn loop. `None` on shutdown.
async fn auth_with_retry<T, F, Fut>(
    mut auth: F,
    shutdown: &CancellationToken,
) -> Option<anyhow::Result<T>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut backoff = cctui_proto::backoff::Backoff::reconnect();
    loop {
        let result = tokio::select! {
            r = auth() => r,
            () = shutdown.cancelled() => return None,
        };
        match result {
            Ok(v) => return Some(Ok(v)),
            Err(err) if err.downcast_ref::<AuthRejected>().is_some() => return Some(Err(err)),
            Err(err) => {
                tracing::warn!(err = format!("{err:#}"), retry_in = ?backoff.peek(), "daemon_auth failed; retrying");
                if !backoff.sleep(shutdown).await {
                    return None;
                }
            }
        }
    }
}

/// Run the long-lived daemon: authenticate, wire up the optional self-update
/// loop, then run the supervisor until shutdown (`Cmd::Run`).
async fn run_daemon(path: &std::path::Path, no_auto_update: bool) -> anyhow::Result<()> {
    let cfg = Config::load_or_env(&path.to_path_buf()).map_err(fatal::mark)?;
    let _run_lock = runlock::acquire()?;
    #[cfg(unix)]
    spawn_reexec_on_hangup();
    // Record this process as the running service so `status` /
    // `service status` can report the version actually serving.
    runtime::record();
    let counters = cctui_daemon::counters::BandwidthCounters::new();
    counters.persist();
    let client = ServerClient::new(&cfg.server_url).with_counters(counters.clone());
    let shutdown = CancellationToken::new();
    // SIGTERM must reach the graceful path, not just Ctrl-C: a dispatched worker
    // is torn down with `kill`, and the default SIGTERM disposition would kill the
    // process before the transcript tail flushes.
    let signal_token = shutdown.clone();
    tokio::spawn(async move {
        wait_for_termination().await;
        signal_token.cancel();
    });
    let auth = match auth_with_retry(|| client.daemon_auth(&cfg.machine_key), &shutdown).await {
        Some(Ok(auth)) => auth,
        Some(Err(err)) => return Err(fatal::mark(err)),
        None => return Ok(()),
    };
    cctui_daemon::servercaps::set(&auth.capabilities);
    tracing::info!(
        machine_id = %auth.machine_id,
        user_id = %auth.user_id,
        capabilities = ?auth.capabilities,
        "authenticated"
    );
    // Captured for the self-update loop before `machine_key` is moved
    // into the supervisor; both flow to the server-routed updater.
    let update_server_url = cfg.server_url.clone();
    let update_machine_key = cfg.machine_key.clone();
    let health_server_url = cfg.server_url.clone();
    let update_channel = cfg.update_channel();
    let supervisor = Supervisor::new(client, cfg.machine_key, adapters::registry());
    cctui_daemon::loopwatch::arm();
    let disarm_on = shutdown.clone();
    tokio::spawn(async move {
        disarm_on.cancelled().await;
        cctui_daemon::loopwatch::disarm();
    });
    if auto_update_enabled(no_auto_update) {
        let interval = selfupdate::poll_interval();
        tracing::info!(interval_secs = interval.as_secs(), "auto-update enabled");
        selfupdate::spawn_loop(
            shutdown.clone(),
            update_server_url,
            update_machine_key,
            update_channel,
            interval,
            counters.clone(),
        );
    } else {
        tracing::info!("auto-update disabled");
    }
    cctui_daemon::harness_update::spawn_loop(shutdown.clone());
    cctui_daemon::machine_health::spawn_loop(shutdown.clone(), health_server_url);
    supervisor.run(shutdown).await;
    Ok(())
}

/// Swap in the latest release, then hand the running daemon over to it.
async fn run_update(path: &std::path::Path) -> anyhow::Result<()> {
    update_now(path).await?;
    if cctui_daemon::launcher::bundle_path().is_some()
        && cctui_daemon::doctor::daemon_runs_under_the_launcher().await == Some(false)
    {
        println!("{}", cctui_daemon::launcher::INSTALL_ONCE_MORE);
    }
    Ok(())
}

async fn update_now(path: &std::path::Path) -> anyhow::Result<()> {
    let cfg = Config::load_from(&path.to_path_buf())?;
    let channel = cfg.update_channel();
    if selfupdate::check_and_apply(&cfg.server_url, &cfg.machine_key, channel).await?.is_none() {
        println!("cctui-daemon already on the latest release");
        return Ok(());
    }
    match runtime::request_reexec() {
        Ok(runtime::ReexecRequest::Signalled { pid }) => println!(
            "cctui-daemon upgraded; the running daemon (pid {pid}) re-execs onto \
             it in place, keeping live sessions"
        ),
        Ok(runtime::ReexecRequest::NotRunning) => println!(
            "cctui-daemon upgraded; no running daemon found — start it \
             (`cctui-daemon service install`) to apply"
        ),
        Ok(runtime::ReexecRequest::Unsupported { version }) => println!(
            "cctui-daemon upgraded; the running daemon ({version}) cannot re-exec \
             on request and picks the new binary up at its next auto-update \
             check. `cctui-daemon service restart` applies it now but ends \
             live codex and opencode sessions"
        ),
        Err(err) => println!(
            "cctui-daemon upgraded, but signalling the running daemon failed: \
             {err}\nit picks the new binary up at its next auto-update check"
        ),
    }
    Ok(())
}

fn restart_service(yes: bool) -> anyhow::Result<()> {
    if !yes && !confirm_restart()? {
        println!("not restarted");
        return Ok(());
    }
    service::restart()
}

/// A restart kills every process in the service's cgroup that the daemon
/// spawned directly: codex and opencode sessions end; claude sessions live in
/// their own unit and survive.
fn confirm_restart() -> anyhow::Result<bool> {
    use std::io::{BufRead, IsTerminal, Write};
    eprintln!(
        "Restarting cctui-daemon ends every live codex and opencode session on this machine \
         (claude sessions survive). To move to a new binary without that, run \
         `cctui-daemon update`."
    );
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("refusing to restart without confirmation; pass --yes");
    }
    eprint!("Restart anyway? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Re-exec in place on SIGHUP: `cctui-daemon update` swaps the binary from a
/// separate process and asks the service to move onto it this way.
#[cfg(unix)]
fn spawn_reexec_on_hangup() {
    use tokio::signal::unix::{SignalKind, signal};
    let Some(exe) = selfupdate::install_path() else {
        tracing::warn!("install path unknown; SIGHUP will not re-exec");
        return;
    };
    let mut hup = match signal(SignalKind::hangup()) {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(%err, "cannot install SIGHUP handler");
            return;
        }
    };
    tokio::spawn(async move {
        if hup.recv().await.is_some() {
            tracing::info!(exe = %exe.display(), "SIGHUP: re-execing onto the installed binary");
            selfupdate::reexec_after_grace(&exe).await;
        }
    });
}

/// Resolve the first of SIGINT (Ctrl-C) or SIGTERM (`kill`, pod teardown).
#[cfg(unix)]
async fn wait_for_termination() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(%err, "cannot install SIGTERM handler; Ctrl-C only");
            let _ = tokio::signal::ctrl_c().await;
            return;
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

#[cfg(not(unix))]
async fn wait_for_termination() {
    let _ = tokio::signal::ctrl_c().await;
}

fn run_preview(cmd: PreviewCmd) -> anyhow::Result<()> {
    let (kind, session, port) = match cmd {
        PreviewCmd::Open { port, session } => ("preview_open", session, port),
        PreviewCmd::Close { port, session } => ("preview_close", session, port),
    };
    println!("{}", cctui_daemon::preview::cli(kind, session, port)?);
    Ok(())
}

fn selfcheck() {
    let provider = rustls::crypto::CryptoProvider::get_default().expect("a crypto provider");
    let roots = rustls::RootCertStore::empty();
    let _ = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("a usable crypto provider")
        .with_root_certificates(roots)
        .with_no_client_auth();
    println!("ok");
}

fn parse_cli() -> Cli {
    Cli::try_parse().unwrap_or_else(|err| {
        // Claude Code reads a hook's exit 2 as a hard deny of the tool call.
        if err.use_stderr() && std::env::args().any(|a| a == "ask-hook") {
            eprintln!("cctui-daemon ask-hook: {err}");
            std::process::exit(0);
        }
        err.exit()
    })
}

fn main() -> anyhow::Result<()> {
    let cli = parse_cli();
    if matches!(cli.cmd, Cmd::Run { .. }) {
        cctui_daemon::harden::harden_run_process();
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(Box::pin(async_main(cli)))
}

async fn async_main(cli: Cli) -> anyhow::Result<()> {
    cctui_tls::install_crypto_provider();
    let _telemetry = cctui_daemon::telemetry::init();

    let path = cli.config.unwrap_or_else(Config::default_path);

    match cli.cmd {
        Cmd::Enroll {
            ssh_target,
            server_url,
            token,
            name,
            kind,
            permanent,
            verify_timeout_secs,
        } => {
            if let Some(ssh_target) = ssh_target {
                return cctui_daemon::enroll::run(cctui_daemon::enroll::RemoteEnrollOpts {
                    ssh_target,
                    server_url,
                    token,
                    name,
                    kind,
                    permanent,
                    verify_timeout: std::time::Duration::from_secs(verify_timeout_secs),
                })
                .await;
            }
            let Some(name) = name else {
                anyhow::bail!("--name is required when enrolling this machine locally");
            };
            let client = ServerClient::new(&server_url);
            // Send `kind` only when non-default so older servers are unaffected.
            let kind_arg = (kind != "persistent").then_some(kind.as_str());
            let resp = client.enroll(&token, &name, kind_arg, permanent).await?;
            let warning =
                resp.expires_at.map(|at| cctui_proto::api::enroll::expiry_warning("machine", at));
            let old = Config::load_from(&path).ok();
            let cfg = Config {
                server_url,
                machine_key: resp.machine_key,
                machine_id: Some(resp.machine_id),
                channel: old.as_ref().map(|o| o.channel).unwrap_or_default(),
                read_file_roots: old.map(|o| o.read_file_roots).unwrap_or_default(),
            };
            cfg.save_to(&path)?;
            println!("enrolled as {} → {}", resp.machine_id, path.display());
            if let Some(warning) = warning {
                eprintln!("{warning}");
            }
            Ok(())
        }
        Cmd::Run { no_auto_update } => match run_daemon(&path, no_auto_update).await {
            Err(err) if fatal::is_config_fatal(&err) => {
                eprintln!("Error: {err:#}");
                std::process::exit(fatal::EXIT_CONFIG);
            }
            other => other,
        },
        Cmd::Selfcheck => {
            selfcheck();
            Ok(())
        }
        Cmd::Update => run_update(&path).await,
        Cmd::Doctor { grant, yes, folders_only } => {
            let opts = cctui_daemon::doctor::Opts { grant, yes, folders_only };
            cctui_daemon::doctor::run_doctor(&path, opts).await
        }
        Cmd::Service { cmd } => match cmd {
            ServiceCmd::Install => service::install(),
            ServiceCmd::Uninstall => service::uninstall(),
            ServiceCmd::Restart { yes } => restart_service(yes),
            ServiceCmd::Status => service::status(),
            ServiceCmd::Unit => {
                service::print_unit();
                Ok(())
            }
        },
        Cmd::Status => print_status(&path),
        Cmd::Preview { cmd } => run_preview(cmd),
        Cmd::ScrubTranscripts { dry_run } => scrub_transcripts(dry_run),
        Cmd::AskHook { event, sock, deny } => cctui_daemon::askhook::run(&event, &sock, deny),
        Cmd::McpAgent { session, sock, tools } => {
            cctui_daemon::mcp::run_offering(&session, &sock, tools.as_deref())
        }
        Cmd::McpWait { session, sock, timeout } => {
            cctui_daemon::mcp::wait_ready(&session, &sock, std::time::Duration::from_secs(timeout));
            Ok(())
        }
        Cmd::WhipStopHook { phrases, sock } => {
            std::process::exit(cctui_daemon::whipstop::run(phrases.as_deref(), sock.as_deref()))
        }
        Cmd::HookShim { shim } => std::process::exit(cctui_daemon::hook_policy::shim::run(&shim)),
    }
}

fn scrub_transcripts(dry_run: bool) -> anyhow::Result<()> {
    use cctui_daemon::transcript_scrub::{Mode, scrub_machine};
    let report = scrub_machine(if dry_run { Mode::DryRun } else { Mode::Apply });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn the_enrolment_token_can_come_from_the_environment() {
        use clap::CommandFactory;
        let cli = Cli::command();
        let enroll = cli.find_subcommand("enroll").unwrap();
        let token = enroll.get_arguments().find(|arg| arg.get_id() == "token").unwrap();
        assert_eq!(token.get_env(), Some(std::ffi::OsStr::new("CCTUI_ENROLL_TOKEN")));
        assert!(token.is_hide_env_values_set(), "--help must not print it");
        assert_eq!(token.get_long(), Some("token"));
    }

    #[tokio::test(start_paused = true)]
    async fn auth_retry_returns_promptly_on_shutdown() {
        let shutdown = CancellationToken::new();
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        });
        let started = Instant::now();
        let out =
            auth_with_retry(|| async { Err::<(), _>(anyhow::anyhow!("offline")) }, &shutdown).await;
        assert!(out.is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn auth_retry_skips_auth_when_already_cancelled() {
        let shutdown = CancellationToken::new();
        shutdown.cancel();
        let out = auth_with_retry(std::future::pending::<anyhow::Result<()>>, &shutdown).await;
        assert!(out.is_none());
    }
}
