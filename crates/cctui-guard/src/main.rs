//! `cctui-guard` — markdown-driven workflow guard daemon.
//!
//! Parses a prompt markdown file into steps and serves a localhost HTTP API
//! that Claude Code's `PreToolUse` hook calls before every tool invocation.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use cctui_guard::capability::{self, LoadedRegistry};
use cctui_guard::engine::WorkflowEngine;
use cctui_guard::exec::WhyRing;
use cctui_guard::ir::{NetworkDefault, Workflow};
use cctui_guard::lint::{Diagnostic, LintReport, Severity};
use cctui_guard::parser::{speaks_to_guard, step_heading_numbers};
use cctui_guard::resolve::{ResolvedSets, resolve_sets};
use cctui_guard::server::router_with_why;

#[derive(Parser, Debug)]
#[command(name = "cctui-guard", about = "Markdown-driven workflow guard daemon")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Prompt file containing the workflow: markdown with `# Step N`
    /// definitions, or — for machine writers — a `workflow.json` matching the
    /// published IR schema (detected by a `.json` extension). Not required when
    /// `--emit-schema` is set or a subcommand is given.
    #[arg(long, env = "PROMPT_FILE")]
    prompt: Option<PathBuf>,

    /// Print the published JSON Schema for the workflow IR to stdout and exit.
    #[arg(long = "emit-schema")]
    emit_schema: bool,

    /// Lint the prompt + rules before serving; refuse to start on any error.
    #[arg(long)]
    check: bool,

    /// Operator base guard-rules file, parsed **before** `--rules` so a context
    /// pack can reuse/extend/override its sets (common definitions like
    /// `net-dev` live here). Optional — skipped if it does not exist.
    #[arg(long = "rules-base", env = "GUARD_RULES_BASE")]
    rules_base: Option<PathBuf>,

    /// Shared guard-rules file defining tool sets and network sets. Parsed after
    /// `--rules-base`; `[name]:` overrides a base set, `[name]+:` extends it.
    #[arg(long, env = "GUARD_RULES_FILE", default_value = "/etc/claude-worker/guard-rules.md")]
    rules: PathBuf,

    #[command(flatten)]
    registry: RegistryArgs,

    /// Address to listen on.
    #[arg(long, default_value = "127.0.0.1:9999")]
    listen: SocketAddr,

    /// Unix socket to answer on as well. In a directory the agent can't write, nobody else can
    /// answer there once the guard is gone, unlike on a port.
    #[arg(long = "listen-unix")]
    listen_unix: Option<PathBuf>,

    /// Root-owned state file.
    #[arg(long, default_value = "/var/run/workflow-guard/state")]
    state: PathBuf,

    /// Guard-proxy policy output file.
    #[arg(long = "policy-out", default_value = "/var/run/guard-proxy/policy.json")]
    policy_out: PathBuf,

    /// guard-proxy health listener whose `/ready` must report a rewritten
    /// policy's generation before `/transition` answers. Empty ⇒ no wait.
    #[arg(long = "proxy-ready", env = "GUARD_PROXY_READY", default_value = "127.0.0.1:15002")]
    proxy_ready: String,

    /// Milliseconds `/transition` waits for that confirmation.
    #[arg(long = "proxy-ready-timeout-ms", default_value_t = 2000)]
    proxy_ready_timeout_ms: u64,

    /// Hosts always allowed in every written policy (repeatable), e.g.
    /// `--always-allow automation.example.com:443`.
    #[arg(long = "always-allow")]
    always_allow: Vec<String>,

    /// Working directory the deterministic transition `[gate]` command runs in
    /// (the worker's task tree).
    #[arg(long = "gate-cwd", default_value = "/workspace")]
    gate_cwd: PathBuf,

    /// Command the `[llmjudge]` acceptance judge runs through. Runs
    /// via `sh -c` in `--gate-cwd`, receives the question prompt on stdin, and
    /// must print a JSON verdict array on stdout (e.g. a wrapper around
    /// `claude -p` with a clean context). Unset while a step declares
    /// `[llmjudge]` ⇒ that step's transition is refused (fail closed).
    #[arg(long = "judge-cmd", env = "GUARD_JUDGE_CMD")]
    judge_cmd: Option<String>,

    /// One word of the command that `[gate]`, per-transition gate and judge
    /// commands run through, e.g. `--gate-wrapper=cctui-supervisor
    /// --gate-wrapper=--` (repeatable, in order).
    #[arg(long = "gate-wrapper", allow_hyphen_values = true)]
    gate_wrapper: Vec<String>,

    /// Append every `/check` and `/transition` decision as a JSON line here. The
    /// guard-proxy points its own `--decision-log` at the same file so egress
    /// verdicts land in one timeline. Unset ⇒ no log.
    #[arg(long = "decision-log", env = "GUARD_DECISION_LOG")]
    decision_log: Option<PathBuf>,

    /// Where the end-of-run report (aggregated from the decision log) is written
    /// on Exit. Requires `--decision-log`.
    #[arg(long = "report-out", env = "GUARD_REPORT_OUT")]
    report_out: Option<PathBuf>,

    /// Wall-clock ceiling (seconds) for a step's deterministic `[gate]` command;
    /// a gate that exceeds it is killed and the transition refused (fail closed).
    #[arg(long = "gate-timeout", default_value_t = cctui_guard::engine::DEFAULT_GATE_TIMEOUT_SECS)]
    gate_timeout_secs: u64,

    /// Wall-clock ceiling (seconds) for the `[llmjudge]` command; expiry is a
    /// fail-closed denial.
    #[arg(long = "judge-timeout", default_value_t = cctui_guard::engine::DEFAULT_JUDGE_TIMEOUT_SECS)]
    judge_timeout_secs: u64,

    /// Unix socket on which cctui-supervisor hands over its exec
    /// user-notification listener; every exec in the worker tree is then judged
    /// here. Unset ⇒ no exec interception.
    #[arg(long = "exec-socket")]
    exec_socket: Option<PathBuf>,

    /// Milliseconds an exec may wait for a verdict before it is denied.
    #[arg(long = "exec-timeout-ms", default_value_t = 5000)]
    exec_timeout_ms: u64,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Validate a prompt + rules and dump the resolved policy, without serving.
    Lint(LintArgs),
    /// Say whether a prompt has rules, so that a guard has to run: exit code 0 if so, 3 if
    /// not, any other when that can't be told.
    Wants {
        /// Prompt markdown, or a `workflow.json`, which always wants one.
        prompt: PathBuf,
    },
    /// List the steps of a context pack that behave differently since 0.37.0, by file and
    /// number and with the reason, without any text of the prompts. Reads only.
    UpgradeCheck {
        /// The pack's folder, the one with `prompts/`.
        pack: PathBuf,
    },
    /// Print the most recent exec denials ("Permission denied" on a command).
    Why(WhyArgs),
    /// Print a capability's effective binaries, argv predicates and hosts,
    /// each annotated with the registry layer it came from.
    Explain(ExplainArgs),
}

#[derive(Args, Debug)]
struct RegistryArgs {
    /// Base capability registry shipped in the image (lowest layer). Defaults
    /// to `capabilities.toml` next to `--rules-base`; skipped if missing.
    #[arg(long = "capabilities-base", env = "GUARD_CAPABILITIES_BASE")]
    capabilities_base: Option<PathBuf>,

    /// Pack capability registry, layered over the base. Defaults to
    /// `capabilities.toml` next to `--rules`; skipped if missing.
    #[arg(long = "capabilities", env = "GUARD_CAPABILITIES_FILE")]
    capabilities: Option<PathBuf>,
}

impl RegistryArgs {
    fn load(
        &self,
        rules_base: Option<&Path>,
        rules: &Path,
        prompt: Option<&Path>,
        workflow: Option<&Workflow>,
    ) -> LoadedRegistry {
        let base = self.capabilities_base.clone().or_else(|| rules_base.map(capability::adjacent));
        let pack = self.capabilities.clone().unwrap_or_else(|| capability::adjacent(rules));
        capability::resolve_registry(base.as_deref(), Some(&pack), prompt, workflow)
    }
}

#[derive(Parser, Debug)]
struct ExplainArgs {
    /// Capability name, e.g. `git:push`.
    capability: String,

    /// Prompt whose `.toml` `[rules]` imports layer over the registry.
    #[arg(long)]
    prompt: Option<PathBuf>,

    #[arg(long = "rules-base", env = "GUARD_RULES_BASE")]
    rules_base: Option<PathBuf>,

    #[arg(long, env = "GUARD_RULES_FILE", default_value = "/etc/claude-worker/guard-rules.md")]
    rules: PathBuf,

    #[command(flatten)]
    registry: RegistryArgs,
}

#[derive(Parser, Debug)]
struct WhyArgs {
    /// The running guard, as `host:port` or an `http://` URL.
    #[arg(long, env = "CCTUI_GUARD_URL", default_value = "127.0.0.1:9999")]
    guard: String,
}

fn guard_addr(guard: &str) -> &str {
    guard.strip_prefix("http://").unwrap_or(guard).trim_end_matches('/')
}

#[cfg(target_os = "linux")]
fn arm_exec(cli: &Cli, engine: &Arc<WorkflowEngine>, why: &Arc<WhyRing>) -> anyhow::Result<()> {
    let Some(socket) = &cli.exec_socket else {
        return Ok(());
    };
    let timeout = Duration::from_millis(cli.exec_timeout_ms);
    cctui_guard::exec::spawn(socket, Arc::clone(engine), Arc::clone(why), timeout)
        .map_err(|e| anyhow::anyhow!("exec socket {}: {e}", socket.display()))?;
    tracing::info!("Exec hand-off socket bound at {}", socket.display());
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn arm_exec(cli: &Cli, _: &Arc<WorkflowEngine>, _: &Arc<WhyRing>) -> anyhow::Result<()> {
    anyhow::ensure!(cli.exec_socket.is_none(), "--exec-socket needs Linux");
    Ok(())
}

#[derive(Parser, Debug)]
struct LintArgs {
    /// Prompt markdown (or `workflow.json`) to validate.
    prompt: PathBuf,

    /// Operator base guard-rules layer, parsed before `--rules`.
    #[arg(long = "rules-base", env = "GUARD_RULES_BASE")]
    rules_base: Option<PathBuf>,

    /// Shared guard-rules file defining tool sets and network sets.
    #[arg(long, env = "GUARD_RULES_FILE", default_value = "/etc/claude-worker/guard-rules.md")]
    rules: PathBuf,

    #[command(flatten)]
    registry: RegistryArgs,

    /// Print each step's resolved policy — sets expanded to concrete hosts and
    /// command phrases.
    #[arg(long)]
    explain: bool,
}

/// Load a workflow from either frontend: a `.json` file deserializes straight
/// into the IR (machine writers), anything else is compiled from prompt
/// markdown. Both produce the same [`Workflow`]. The second element is every
/// step id in authoring order (duplicates preserved) so the linter can flag a
/// repeated step number the step map would collapse.
fn load_workflow(path: &Path) -> anyhow::Result<(Workflow, Vec<u32>)> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("prompt file {}: {e}", path.display()))?;
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) {
        let workflow = Workflow::from_json(&text)
            .map_err(|e| anyhow::anyhow!("workflow json {}: {e}", path.display()))?;
        anyhow::ensure!(
            !workflow.steps.is_empty(),
            "workflow json {}: it has no steps, so nothing would be enforced",
            path.display()
        );
        let ids = workflow.steps.iter().map(|s| s.id).collect();
        Ok((workflow, ids))
    } else {
        let mut workflow = Workflow::compile(&text)
            .map_err(|e| anyhow::anyhow!("prompt file {}: {e}", path.display()))?;
        if speaks_to_guard(&text) {
            anyhow::ensure!(
                !workflow.steps.is_empty(),
                "prompt file {}: it has rules but no `# Step N` heading outside code blocks, so \
                 none of them would be enforced",
                path.display()
            );
            return Ok((workflow, step_heading_numbers(&text)));
        }
        // Without a rule a number used twice drops nothing, and no import is needed.
        workflow.rules.clear();
        let ids = workflow.steps.iter().map(|s| s.id).collect();
        Ok((workflow, ids))
    }
}

/// Push an [`Severity::Error`] diagnostic for each unreadable `[rules]` import so
/// a broken prompt-declared dependency fails the lint like any policy error.
fn add_import_errors(report: &mut LintReport, import_errors: &[String]) {
    for message in import_errors {
        report.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            step: None,
            message: message.clone(),
        });
    }
}

fn full_lint(
    workflow: &Workflow,
    ids: &[u32],
    resolved: &ResolvedSets,
    loaded: &LoadedRegistry,
) -> LintReport {
    let mut report = cctui_guard::lint::lint(workflow, &resolved.sets, ids);
    add_import_errors(&mut report, &resolved.import_errors);
    add_import_errors(&mut report, &loaded.errors);
    report.diagnostics.extend(capability::lint(workflow, &resolved.sets, &loaded.registry));
    report
}

fn run_explain(args: &ExplainArgs) -> anyhow::Result<bool> {
    let workflow = args.prompt.as_deref().map(load_workflow).transpose()?.map(|(w, _)| w);
    let loaded = args.registry.load(
        args.rules_base.as_deref(),
        &args.rules,
        args.prompt.as_deref(),
        workflow.as_ref(),
    );
    for message in &loaded.errors {
        eprintln!("error: {message}");
    }
    match loaded.registry.explain(&args.capability) {
        Ok(text) => {
            print!("{text}");
            Ok(loaded.errors.is_empty())
        }
        Err(e) => {
            eprintln!("error: {e}");
            Ok(false)
        }
    }
}

/// Print each resolved set's provenance — which layer (CLI file, `[rules]`
/// import, or inline prompt) last defined it — under `--explain`.
fn print_provenance(resolved: &ResolvedSets) {
    if resolved.provenance.is_empty() {
        return;
    }
    println!("\nSet provenance (effective source of each set):");
    for (name, source) in &resolved.provenance {
        println!("  {name}: {source}");
    }
}

/// Print the report to stderr; with `explain`, also dump each step's resolved
/// policy to stdout. Returns whether the lint passed (no errors).
fn print_lint(report: &LintReport, explain: bool) -> bool {
    for diag in &report.diagnostics {
        eprintln!("{diag}");
    }
    let (errors, warnings) = report.diagnostics.iter().fold((0, 0), |(e, w), d| match d.severity {
        Severity::Error => (e + 1, w),
        Severity::Warning => (e, w + 1),
    });

    if explain {
        for step in &report.resolved {
            println!("\nStep {}: {}", step.id, step.title);
            println!("  allowed:    {}", fmt_list(&step.allowed, "(unrestricted)"));
            println!("  disallowed: {}", fmt_list(&step.disallowed, "(none)"));
            let net = if step.network_open {
                "* (open)".to_string()
            } else {
                fmt_list(&step.network, "(deny — no egress)")
            };
            println!("  network:    {net}");
            let mut targets: Vec<String> = step.transitions.iter().map(u32::to_string).collect();
            if step.exit {
                targets.push("Exit".to_string());
            }
            println!("  transition: {}", fmt_list(&targets, "(dead end)"));
            if step.gate {
                println!("  gate:       yes");
            }
            if !step.transition_gates.is_empty() {
                let mut targets: Vec<u32> = step.transition_gates.clone();
                targets.sort_unstable();
                let targets: Vec<String> = targets.iter().map(u32::to_string).collect();
                println!("  gate→step:  {}", targets.join(", "));
            }
            if let Some(max) = step.max_visits {
                println!("  max-visits: {max}");
            }
            if step.judge > 0 {
                println!("  llmjudge:   {} question(s)", step.judge);
            }
        }
    }

    if report.has_errors() {
        eprintln!("lint failed: {errors} error(s), {warnings} warning(s)");
        false
    } else {
        eprintln!("lint passed: {warnings} warning(s)");
        true
    }
}

fn fmt_list(items: &[String], empty: &str) -> String {
    if items.is_empty() { empty.to_string() } else { items.join(", ") }
}

fn run_lint(args: &LintArgs) -> anyhow::Result<bool> {
    let (workflow, ids) = load_workflow(&args.prompt)?;
    let resolved = resolve_sets(args.rules_base.as_deref(), &args.rules, &args.prompt, &workflow);
    let loaded = args.registry.load(
        args.rules_base.as_deref(),
        &args.rules,
        Some(args.prompt.as_path()),
        Some(&workflow),
    );
    let report = full_lint(&workflow, &ids, &resolved, &loaded);
    let ok = print_lint(&report, args.explain);
    if args.explain {
        print_provenance(&resolved);
    }
    Ok(ok)
}

/// The exit code of `wants` for a prompt that needs no guard.
const NO_GUARD: i32 = 3;

/// Whether the prompt needs a guard. It does too when the guard then refuses it: a rule nobody
/// can read must stop the start, not vanish.
fn wants_guard(prompt: &Path) -> anyhow::Result<bool> {
    let text = std::fs::read_to_string(prompt)
        .map_err(|e| anyhow::anyhow!("prompt file {}: {e}", prompt.display()))?;
    let json = prompt.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    // A `workflow.json` sent as text has another name.
    let sent = || Workflow::from_json(&text).is_ok_and(|workflow| !workflow.steps.is_empty());
    Ok(json || speaks_to_guard(&text) || sent())
}

/// Print what 0.37.0 changes for `pack`. `false` when a prompt could not be read as a worker
/// would read it, so that its steps are not told.
fn run_upgrade_check(pack: &Path) -> anyhow::Result<bool> {
    let prompts = cctui_guard::upgrade::prompts(pack)
        .map_err(|e| anyhow::anyhow!("no prompts to read in {}: {e}", pack.display()))?;
    let rules = cctui_guard::upgrade::rules_file(pack);
    println!("rules: {}", rules.as_deref().map_or_else(|| "none".into(), Path::to_string_lossy));
    let rules = rules.unwrap_or_else(|| pack.join("guard-rules.md"));
    let (mut checked, mut steps, mut changed, mut unread) = (0, 0, 0, 0);
    for path in &prompts {
        let name = path.strip_prefix(pack).unwrap_or(path).display();
        if !wants_guard(path)? {
            continue;
        }
        let Ok((workflow, _)) = load_workflow(path) else {
            println!("{name}: not readable as a prompt with steps, `cctui-guard lint` says why");
            unread += 1;
            continue;
        };
        let resolved = resolve_sets(None, &rules, path, &workflow);
        if !resolved.import_errors.is_empty() || !undefined_sets(&workflow, &resolved).is_empty() {
            println!("{name}: uses a set that is not defined, `cctui-guard lint` says which");
            unread += 1;
            continue;
        }
        checked += 1;
        steps += workflow.steps.len();
        let told = cctui_guard::upgrade::of_workflow(&workflow, &resolved.sets);
        changed += told.iter().map(|(step, _)| step).collect::<HashSet<_>>().len();
        for (step, change) in told {
            println!("{name}: step {step}: {change}");
        }
    }
    println!(
        "{changed} of {steps} steps change, in {checked} prompts with rules ({} without, {unread} \
         not checked)",
        prompts.len() - checked - unread
    );
    Ok(unread == 0)
}

/// The first step number used twice: the later step would drop the rules of the
/// earlier one.
fn repeated_step(ids: &[u32]) -> Option<u32> {
    let mut seen = HashSet::new();
    ids.iter().copied().find(|id| !seen.insert(*id))
}

/// The names a step uses like sets that neither the prompt nor its imports define. Taken for plain
/// words they would match no tool and open no host.
fn undefined_sets(workflow: &Workflow, resolved: &ResolvedSets) -> Vec<String> {
    let report = cctui_guard::lint::lint(workflow, &resolved.sets, &[]);
    let errors = report.diagnostics.iter().filter(|d| d.severity == Severity::Error);
    let names = errors.filter(|d| d.message.starts_with("unknown "));
    let mut names: Vec<String> =
        names.filter_map(|d| d.message.split('\'').nth(1).map(str::to_owned)).collect();
    names.sort();
    names.dedup();
    names
}

/// Refuse to start on a repeated step number, with no rules file on a set nothing defines, an unreadable import or registry
/// layer; with `--check`, on any lint error.
fn preflight(
    check: bool,
    no_rules_file: bool,
    workflow: &Workflow,
    ids: &[u32],
    resolved: &ResolvedSets,
    loaded: &LoadedRegistry,
) -> anyhow::Result<()> {
    for message in resolved.import_errors.iter().chain(&loaded.errors) {
        tracing::error!("{message}");
    }
    if no_rules_file {
        let unknown = undefined_sets(workflow, resolved);
        anyhow::ensure!(
            unknown.is_empty(),
            "the prompt names sets that nothing defines, as there is no guard-rules file: {}",
            unknown.join(", ")
        );
    }
    if check {
        if !print_lint(&full_lint(workflow, ids, resolved, loaded), false) {
            anyhow::bail!("--check found policy errors; refusing to start");
        }
    } else if let Some(id) = repeated_step(ids) {
        anyhow::bail!("step {id} is defined twice; refusing to start (fail closed)");
    } else if !resolved.import_errors.is_empty() {
        anyhow::bail!("unreadable [rules] import(s); refusing to start (fail closed)");
    } else if !loaded.errors.is_empty() {
        anyhow::bail!("capability registry did not load; refusing to start (fail closed)");
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    cctui_tls::install_crypto_provider();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    if let Some(Command::Lint(args)) = &cli.command {
        return if run_lint(args)? { Ok(()) } else { std::process::exit(1) };
    }
    if let Some(Command::Wants { prompt }) = &cli.command {
        if wants_guard(prompt)? {
            println!("rules in {}", prompt.display());
            return Ok(());
        }
        println!("no rules in {}", prompt.display());
        std::process::exit(NO_GUARD);
    }
    if let Some(Command::UpgradeCheck { pack }) = &cli.command {
        return if run_upgrade_check(pack)? { Ok(()) } else { std::process::exit(1) };
    }
    if let Some(Command::Why(args)) = &cli.command {
        print!("{}", cctui_guard::exec::why::fetch(guard_addr(&args.guard))?);
        return Ok(());
    }
    if let Some(Command::Explain(args)) = &cli.command {
        return if run_explain(args)? { Ok(()) } else { std::process::exit(1) };
    }

    if cli.emit_schema {
        println!("{}", serde_json::to_string_pretty(&cctui_guard::ir::json_schema())?);
        return Ok(());
    }

    let Some(prompt) = cli.prompt.clone() else {
        anyhow::bail!("--prompt is required (or pass --emit-schema / the `lint` subcommand)");
    };
    let (workflow, ids) = load_workflow(&prompt)?;
    let resolved = resolve_sets(cli.rules_base.as_deref(), &cli.rules, &prompt, &workflow);
    let loaded = cli.registry.load(
        cli.rules_base.as_deref(),
        &cli.rules,
        Some(prompt.as_path()),
        Some(&workflow),
    );
    let no_rules_file =
        !cli.rules.is_file() && !cli.rules_base.as_ref().is_some_and(|base| base.is_file());
    preflight(cli.check, no_rules_file, &workflow, &ids, &resolved, &loaded)?;
    let tool_sets = resolved.sets;

    let guarded_default_allow = matches!(workflow.network_default, Some(NetworkDefault::Allow));
    if guarded_default_allow {
        for step in &workflow.steps {
            if step.network.is_empty() {
                tracing::warn!(
                    "Step {} has no [network] under [network-default]: allow — egress is \
                     silently open; add [network] or drop the document override",
                    step.id
                );
            }
        }
    }
    let steps = workflow.into_steps();
    if steps.is_empty() {
        tracing::warn!("No steps found in {}", prompt.display());
    }
    let grants = capability::compile_steps(&steps, &tool_sets, &loaded.registry).map_err(|e| {
        anyhow::anyhow!("capability grants do not resolve; refusing to start: {}", e.join("; "))
    })?;

    tracing::info!("Loaded {} steps, {} tool sets", steps.len(), tool_sets.len());

    let engine = Arc::new(
        WorkflowEngine::new_with_log(
            steps,
            tool_sets,
            cli.state.clone(),
            cli.policy_out.clone(),
            cli.always_allow.clone(),
            cli.gate_cwd.clone(),
            cli.judge_cmd.clone(),
            guarded_default_allow,
            cctui_guard::decision_log::DecisionLog::new(cli.decision_log.clone()),
            cli.report_out.clone(),
        )
        .with_timeouts(
            Duration::from_secs(cli.gate_timeout_secs),
            Duration::from_secs(cli.judge_timeout_secs),
        )
        .with_gate_wrapper(cli.gate_wrapper.clone())
        .with_proxy_handshake(
            Some(cli.proxy_ready.clone()),
            Duration::from_millis(cli.proxy_ready_timeout_ms),
        )
        .with_grants(grants),
    );

    let why = Arc::new(WhyRing::default());
    arm_exec(&cli, &engine, &why)?;
    serve(&cli, router_with_why(engine, why)).await
}

async fn serve(cli: &Cli, app: axum::Router) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    tracing::info!("Listening on {}", cli.listen);
    let Some(path) = &cli.listen_unix else {
        axum::serve(listener, app).await?;
        return Ok(());
    };
    let socket = bind_unix(path)?;
    tracing::info!("Listening on {}", path.display());
    tokio::try_join!(
        axum::serve(listener, app.clone()).into_future(),
        axum::serve(socket, app).into_future()
    )?;
    Ok(())
}

/// A socket every user may ask, in place of one a former guard left.
fn bind_unix(path: &Path) -> anyhow::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;

    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        anyhow::bail!("cannot replace {}: {e}", path.display());
    }
    let socket = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_accepts_the_hook_url_or_host_port() {
        assert_eq!(guard_addr("http://127.0.0.1:9999"), "127.0.0.1:9999");
        assert_eq!(guard_addr("http://127.0.0.1:9999/"), "127.0.0.1:9999");
        assert_eq!(guard_addr("127.0.0.1:9999"), "127.0.0.1:9999");
    }

    #[test]
    fn exec_interception_is_off_by_default() {
        let cli = Cli::try_parse_from(["cctui-guard", "--prompt", "p.md"]).unwrap();
        assert!(cli.exec_socket.is_none());
        assert_eq!(cli.exec_timeout_ms, 5000);
    }

    #[test]
    fn the_gate_wrapper_keeps_its_words_in_order() {
        let words = ["cctui-supervisor", "--ro", "/usr", "--user", "1000", "--"];
        let flags = words.map(|w| format!("--gate-wrapper={w}"));
        let args = std::iter::once("cctui-guard".to_string()).chain(flags);
        assert_eq!(Cli::try_parse_from(args).unwrap().gate_wrapper, words);
        assert!(Cli::try_parse_from(["cctui-guard"]).unwrap().gate_wrapper.is_empty());
    }

    #[test]
    fn explain_subcommand_parses_registry_layers() {
        let cli = Cli::try_parse_from([
            "cctui-guard",
            "explain",
            "git:push",
            "--capabilities-base",
            "/base.toml",
            "--rules",
            "/pack/guard-rules.md",
        ])
        .unwrap();
        let Some(Command::Explain(args)) = cli.command else { panic!("expected explain") };
        assert_eq!(args.capability, "git:push");
        assert_eq!(args.registry.capabilities_base.as_deref(), Some(Path::new("/base.toml")));
        assert_eq!(args.rules, Path::new("/pack/guard-rules.md"));
    }

    #[test]
    fn the_pack_registry_defaults_next_to_the_rules_file() {
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path().join("guard-rules.md");
        std::fs::write(
            dir.path().join("capabilities.toml"),
            "[capability.\"git:read\"]\nexec = [{ bin = \"git\", subcommands = [\"status\"] }]\n",
        )
        .unwrap();
        let args = RegistryArgs { capabilities_base: None, capabilities: None };
        let loaded = args.load(None, &rules, None, None);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(loaded.registry.get("git:read").unwrap().defined_in, "--capabilities");
    }

    /// `### Step 1 (continued)` would replace step 1 and drop what it forbids.
    #[test]
    fn a_repeated_step_number_refuses_the_start() {
        let start = |rest: &str| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("prompt.md");
            std::fs::write(&path, format!("# Step 1\n[disallowed]: git push\n{rest}")).unwrap();
            let (workflow, ids) = load_workflow(&path).unwrap();
            let (sets, registry) = (ResolvedSets::default(), LoadedRegistry::default());
            preflight(false, true, &workflow, &ids, &sets, &registry)
        };
        for rest in ["### Step 1 (continued)\n", "# Step 2\n# Step 1\n"] {
            let error = start(rest).unwrap_err().to_string();
            assert!(error.contains("step 1 is defined twice"), "{rest:?}: {error}");
        }
        for rest in ["", "# Step 2\n", "```\n# Step 1\n```\n"] {
            assert!(start(rest).is_ok(), "{rest:?}");
        }
    }

    /// A prompt without a word to the guard starts whatever its headings say, and one word brings
    /// the strict reading back: odd headings with nothing, and with each thing one can say.
    #[test]
    fn only_a_prompt_that_speaks_to_the_guard_can_be_refused() {
        let start = |text: &str| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("prompt.md");
            std::fs::write(&path, text).unwrap();
            let (workflow, ids) = load_workflow(&path)?;
            let resolved = resolve_sets(None, &dir.path().join("none.md"), &path, &workflow);
            preflight(false, true, &workflow, &ids, &resolved, &LoadedRegistry::default())?;
            anyhow::Ok(ids)
        };
        let said = [
            "[allowed]: Read",
            "[disallowed]: git push",
            "[transition]: Exit",
            "[network]: *",
            "[gate]: make test",
            "[compact]",
            "[llmjudge]\n- Is it done?",
            "```guard\nexit: true\n```",
        ];
        for heading in [
            "## Step 1b: Look",
            "# Step 0",
            "### Step 1.1: Look",
            "### Step 1-2",
            "## Step 1 again",
        ] {
            for above in
                ["", "[docs]: https://h.example\n", "```\n[docs]: x\n```\n", "[rules]: ./x.md\n"]
            {
                let alone = format!("{above}Fix it.\n\n{heading}\ntext\n");
                assert!(start(&alone).is_ok(), "{alone}: {:?}", start(&alone));
                let text = format!("{above}Fix it.\n\n# Step 1: One\n{heading}\ntext\n# Step 2\n");
                assert_eq!(start(&text).unwrap(), [1, 2], "{text}");
            }
            for rule in said {
                let text = format!("Fix it.\n\n# Step 1: One\n{rule}\n{heading}\ntext\n");
                assert!(start(&text).is_err(), "{text}");
                let fine = format!("Fix it.\n\n# Step 1: One\n{rule}\n# Step 2\ntext\n");
                assert_eq!(start(&fine).unwrap(), [1, 2], "{fine}");
            }
            for header in ["[guard]: v1", "[Network-Default]: deny"] {
                let text = format!("{header}\n# Step 1: One\n{heading}\ntext\n");
                assert!(start(&text).is_err(), "{text}");
            }
        }
    }

    /// Any one thing said to the guard wants one, also where the guard then refuses the start; a
    /// prompt that says nothing does not, and a file that can't be read is an error.
    #[test]
    fn every_rule_wants_a_guard() {
        let dir = tempfile::tempdir().unwrap();
        let wants = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            wants_guard(&path)
        };
        let said = [
            "[allowed]: Read",
            "  [Allowed]: Read",
            "[allowed] Read",
            "[disallowed]: git push",
            "[transition]: Exit",
            "[network]: *",
            "[gate]: make test",
            "[compact]",
            "[llmjudge]\n- Is it done?",
            "```guard\nexit: true\n```",
            "[guard]: v1",
            "[network-default]: allow",
        ];
        for rule in said {
            for heading in ["# Step 1: One", "  ## STEP 2", "### Step 1b", "# Step 0"] {
                for text in [format!("{heading}\n{rule}\n"), format!("{rule}\r\n\r\n{heading}\r\n")]
                {
                    assert!(wants("p.md", &text).unwrap(), "{text}");
                }
            }
            for lost in [
                "Fix it.",
                "# Phase 1",
                "# Step One",
                "**Step 1**",
                "```\n# Step 1\n```",
                "````\n# Step 1",
            ] {
                let text = format!("{lost}\n{rule}\n");
                assert!(wants("p.md", &text).unwrap(), "{text}");
                assert!(load_workflow(&dir.path().join("p.md")).is_err(), "{text}");
            }
        }
        for plain in [
            "",
            "Fix it.",
            "# Step 1: One\ntext",
            "## Step 1b\n[docs]: x\n[x] done\n[allow]: y",
            "# Step 1\n[Network](https://h.example)\n[gate][1]\n[docs]: x",
            "# Step 1\n[guard](/docs/guard.md)\n[Allowed](#rules)\n[network-default](../x)",
            "{\"steps\": []}",
        ] {
            assert!(!wants("p.md", plain).unwrap(), "{plain}");
        }
        for wrong in ["[disallowed](git push)", "[allowed][x]: Read", "[gate](make test)"] {
            let text = format!("# Step 1\n{wrong}\n");
            assert!(wants("p.md", &text).unwrap(), "{text}");
            assert!(load_workflow(&dir.path().join("p.md")).is_err(), "{text}");
        }
        let sent = r#"{"steps": [{"id": 1, "disallowed": "wildcard", "transition": {}}]}"#;
        assert!(wants("p.txt", sent).unwrap(), "a workflow.json sent as text");
        assert!(wants("p.json", "{}").unwrap());
        assert!(wants("p.json", r#"{"steps": []}"#).unwrap());
        assert!(load_workflow(&dir.path().join("p.json")).is_err(), "no step, so all open");
        assert!(wants_guard(&dir.path().join("none.md")).is_err());
        assert!(wants_guard(dir.path()).is_err());
    }

    /// Without a rules file a set name means nothing: the start is refused and names it. One the
    /// prompt defines itself, a plain word and a command are no such names.
    #[test]
    fn a_set_nobody_defines_refuses_the_start_without_a_rules_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.md");
        let start = |text: &str, no_rules_file: bool| {
            std::fs::write(&path, text).unwrap();
            let (workflow, ids) = load_workflow(&path).unwrap();
            let resolved = resolve_sets(None, &dir.path().join("none.md"), &path, &workflow);
            preflight(false, no_rules_file, &workflow, &ids, &resolved, &LoadedRegistry::default())
                .map_err(|error| error.to_string())
        };
        let text = "# Step 1\n[allowed]: all-read, Bash\n[network]: net-github, h:443\n\
                    # Step 2\n[disallowed]: all-read\n";
        let error = start(text, true).unwrap_err();
        assert!(error.ends_with(": all-read, net-github"), "{error}");
        assert!(start(text, false).is_ok(), "with a rules file as before");
        let own = format!("[all-read]: Read\n[net-github]: github.com:443\n{text}");
        assert!(start(&own, true).is_ok(), "{own}");
        let words = "# Step 1\n[allowed]: Read, apt-get install, --force, mcp__a-b__c\n";
        assert!(start(words, true).is_ok());
    }

    #[test]
    fn why_subcommand_parses() {
        let cli = Cli::try_parse_from(["cctui-guard", "why", "--guard", "127.0.0.1:1"]).unwrap();
        let Some(Command::Why(args)) = cli.command else { panic!("expected why") };
        assert_eq!(args.guard, "127.0.0.1:1");
    }
}
