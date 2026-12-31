use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex, PoisonError};

use cctui_proto::adapter::PermissionMode;
use cctui_proto::hook_policy::{HookPolicy, HookPolicyStatus, SessionHookPolicy};
use cctui_proto::injected::SESSION_CONTEXT;

use crate::hook_policy::claude_code::ClaudeCode;
use crate::hook_policy::{HookPolicySink, shell_quote};

use super::{PathBuf, json};

const REPLY_LINE: &str = "replies: your thinking is never shown to the user as a reply; anything \
    meant for them (answers, image markers) must be in your message text.\n";

/// Build the spawn-time `<cctui-session-context>` block prepended to the
/// initial prompt. Mirrors what a human sees on the session card — name,
/// model·effort, permission posture, env var NAMES, cwd, and staged files.
/// Env var VALUES are never included (only `spec.env` keys, sorted by the
/// `BTreeMap`). Empty fields are omitted so the block stays tight.
pub(super) fn build_session_context(
    spec: &cctui_proto::adapter::SessionSpec,
    cwd: &str,
    staged: &[String],
    capability: Option<&cctui_proto::api::SpawnCapability>,
    context: Option<&str>,
) -> String {
    let mut b = format!("<{SESSION_CONTEXT}>\n");
    if let Some(name) = spec.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let _ = writeln!(b, "session: {name}");
    }
    if let Some(model) = spec.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        match spec.effort.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            Some(effort) => {
                let _ = writeln!(b, "model: {model} · effort: {effort}");
            }
            None => {
                let _ = writeln!(b, "model: {model}");
            }
        }
    }
    if let Some(mode) = spec.permission_mode {
        let _ = writeln!(b, "permission-mode: {}", mode.normalized_label());
    }
    let _ = writeln!(b, "cwd: {cwd}");
    if let Some(context) = context.map(str::trim).filter(|c| !c.is_empty()) {
        let _ = writeln!(b, "{context}");
    }
    if !spec.env.is_empty() {
        let names = spec.env.keys().cloned().collect::<Vec<_>>().join(", ");
        let _ = writeln!(b, "env (names only): {names}");
    }
    if !staged.is_empty() {
        b.push_str("attached files:\n");
        for p in staged {
            let _ = writeln!(b, "  - {p}");
        }
    }
    b.push_str(REPLY_LINE);
    b.push_str(crate::preamble::IMAGE_LINE);
    if let Some(cap) = capability.filter(|c| !c.is_empty()) {
        b.push_str(&agent_tool_context(cap, crate::serverfeatures::current()));
    }
    let _ = write!(b, "</{SESSION_CONTEXT}>");
    b
}

const AGENT_TOOL_CONTEXT: &str = include_str!("agent_tool_context.md");

/// The `CctuiAgent` paragraph of the session context.
///
/// It says the tool exists, which adapters this session may spawn, and gives
/// one worked call. Without `child_sessions` only the core tools are described.
pub(super) fn agent_tool_context(
    cap: &cctui_proto::api::SpawnCapability,
    features: cctui_proto::features::FeatureSet,
) -> String {
    let (intro, usage) = AGENT_TOOL_CONTEXT
        .split_once("{capabilities}\n")
        .expect("agent_tool_context.md has a {capabilities} line");
    if !features.contains(cctui_proto::features::Feature::ChildSessions) {
        return usage.lines().filter(|l| !l.starts_with("CctuiAgentArchive:")).fold(
            String::new(),
            |mut b, line| {
                let _ = writeln!(b, "{line}");
                b
            },
        );
    }
    let mut b = String::from(intro);
    let _ = writeln!(b, "  adapters you may spawn: {}", cap.adapters.join(", "));
    match cap.max_budget_usd {
        Some(max) => {
            let _ =
                writeln!(b, "  per-child budget ceiling: ${max} (inherited when you name none)");
        }
        None => {
            b.push_str("  no budget limit: children run uncapped unless you name a budget_usd\n");
        }
    }
    match cap.max_children {
        Some(max) => {
            let _ = writeln!(b, "  max children for this session: {max}");
        }
        None => {
            b.push_str("  no limit on the number of children\n");
        }
    }
    if let Some(depth) = cap.max_depth {
        let _ = writeln!(b, "  spawn generations left below this session: {depth}");
    }
    let adapter = cap.adapters.first().map_or("claude-code", String::as_str);
    let _ = writeln!(
        b,
        "  example: mcp__cctui__CctuiAgent({{\"adapter\": \"{adapter}\", \"prompt\": \
         \"Review the diff on branch X and list real defects\", \"cwd\": \"/path/to/repo\"}})"
    );
    b.push_str(usage);
    b
}

/// Public entry point for mid-chat attachment staging. Thin wrapper
/// over [`crate::adapters::uploads::stage_files`] so the supervisor can stage
/// without reaching into control internals.
pub fn stage_mid_chat_files(
    session_id: &str,
    uploads: &[cctui_proto::adapter::BootstrapFile],
) -> anyhow::Result<Vec<String>> {
    crate::adapters::uploads::stage_files(session_id, uploads)
}

#[cfg(test)]
fn stop_block_is_whip(stop: Option<&serde_json::Value>) -> bool {
    stop.and_then(|s| serde_json::to_string(s).ok()).is_some_and(|s| s.contains("whip-stop-hook"))
}

/// The directory holding the per-session settings, mcp-config and whip-phrase
/// files. The `*_in` writers take it as an argument because mutating the process
/// env is unsound under the threaded test runner.
pub(super) fn config_root() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(root) = TEST_CONFIG_ROOT.with_borrow(Clone::clone) {
        return Some(root);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cctui"))
}

#[cfg(test)]
thread_local! {
    static TEST_CONFIG_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Points [`config_root`] at `root` on this thread until dropped, so a
/// current-thread test can drive a whole launch path against a chosen dir.
#[cfg(test)]
pub(in crate::adapters::claude_code) struct ConfigRootOverride(Option<PathBuf>);

#[cfg(test)]
impl ConfigRootOverride {
    pub(in crate::adapters::claude_code) fn set(root: &std::path::Path) -> Self {
        Self(TEST_CONFIG_ROOT.replace(Some(root.to_path_buf())))
    }

    /// A root nested under a regular file: nothing can be created in it, even
    /// by uid 0.
    pub(in crate::adapters::claude_code) fn unwritable(tmp: &std::path::Path) -> Self {
        let blocker = tmp.join("not-a-dir");
        std::fs::write(&blocker, b"").expect("blocker file");
        Self::set(&blocker.join("cctui"))
    }
}

#[cfg(test)]
impl Drop for ConfigRootOverride {
    fn drop(&mut self) {
        TEST_CONFIG_ROOT.set(self.0.take());
    }
}

/// A native respawn changes `source` away from cctui. The private settings
/// file's session binding is the durable evidence that this remains our job.
pub(super) fn is_managed_settings(path: &std::path::Path, session_id: &str) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink()) {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else { return false };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return false };
    value["env"]["CCTUI_SESSION_ID"].as_str() == Some(session_id)
}

pub(super) fn hook_settings_path(file: &str) -> Option<PathBuf> {
    Some(config_root()?.join(file))
}

/// Write the per-session whip phrase override file the `whip-stop-hook`
/// reads via `--phrases`, returning its path. `None` (unwritable) → the caller
/// launches the hook without the arg, so it uses its compiled defaults.
fn write_whip_phrases_in(
    root: &std::path::Path,
    short: &str,
    block: &serde_json::Value,
) -> Option<PathBuf> {
    let path = root.join(format!("whip-phrases-{short}.json"));
    if let Some(Err(err)) = path.parent().map(std::fs::create_dir_all) {
        tracing::warn!(%err, "whip-stop: cannot create phrases dir");
        return None;
    }
    match std::fs::write(&path, serde_json::to_vec_pretty(block).ok()?) {
        Ok(()) => Some(path),
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "whip-stop: cannot write phrases");
            None
        }
    }
}

/// Delete a stale whip phrase file for `short` so a spawn after the user cleared
/// the override falls back to the compiled defaults. Best-effort.
fn remove_whip_phrases_in(root: &std::path::Path, short: &str) {
    let _ = std::fs::remove_file(root.join(format!("whip-phrases-{short}.json")));
}

/// Recursively deep-merge `overlay` into `base`, with `overlay` winning at every
/// level. Object nodes are merged key-by-key (recursing on shared
/// keys); every other node kind (scalars, arrays) is replaced wholesale by the
/// overlay value. Keys present only in `base` are preserved.
///
/// The daemon uses this to layer its load-bearing managed settings (the ask /
/// permission / Stop hooks) as the `overlay` OVER server-provided per-account
/// settings (the `base`) — so account settings can add keys but can never
/// clobber a managed key. See [`ensure_hook_settings`].
pub(in crate::adapters::claude_code) fn deep_merge(
    base: &mut serde_json::Value,
    overlay: &serde_json::Value,
) {
    match (base, overlay) {
        (serde_json::Value::Object(b), serde_json::Value::Object(o)) => {
            for (k, ov) in o {
                match b.get_mut(k) {
                    Some(bv) => deep_merge(bv, ov),
                    None => {
                        b.insert(k.clone(), ov.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Produce the final `--settings` document by deep-merging the server-provided
/// per-account `settings` UNDERNEATH the daemon's `managed` settings.
///
/// Managed values win at every level: we start from a clone of the account
/// settings (an object; anything non-object is discarded as malformed) and
/// overlay the managed settings on top via [`deep_merge`]. An account blob that
/// tries to set its own `hooks` therefore loses to the managed `hooks` block —
/// the ask/permission/Stop hooks survive intact.
pub(in crate::adapters::claude_code) fn merge_account_under_managed(
    managed: serde_json::Value,
    account: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut merged = match account {
        Some(a @ serde_json::Value::Object(_)) => a.clone(),
        // No account settings, or a non-object blob we can't safely merge under:
        // fall back to managed-only, exactly as before.
        _ => return managed,
    };
    deep_merge(&mut merged, &managed);
    merged
}

/// The hook policy a launch applies, and the daemon secret that seals the copy
/// kept for a cold resume.
#[derive(Clone, Copy, Default)]
pub(in crate::adapters::claude_code) struct LaunchPolicy<'a> {
    pub policy: Option<&'a HookPolicy>,
    pub seal_key: Option<&'a str>,
    /// Goes into the settings file: Claude Code drops `--permission-mode` when it restarts a
    /// worker, which then runs under the machine's own default.
    pub mode: Option<&'a str>,
}

/// The per-session `--settings` file, or the hook policy it carries, could
/// not be put in place. Claude would run unguarded, so every launch path
/// refuses instead.
#[derive(Debug, thiserror::Error)]
pub(in crate::adapters::claude_code) enum HookSettingsError {
    #[error(
        "refusing to launch without cctui's hooks: no config dir for the hook settings file \
         (neither XDG_CONFIG_HOME nor HOME is set)"
    )]
    NoConfigDir,
    #[error(
        "refusing to launch without cctui's hooks: cannot write the hook settings file {}: {cause}",
        .path.display()
    )]
    Unwritable { path: PathBuf, cause: String },
    #[error("refusing to launch without cctui's hooks: the hook policy cannot be applied: {cause}")]
    PolicyNotApplied { cause: String },
    /// A cold resume would find no sealed copy and run without the policy.
    #[error(
        "refusing to launch without cctui's hooks: cannot keep the sealed hook policy a cold \
         resume needs at {}: {cause}",
        .path.display()
    )]
    PolicyNotKept { path: PathBuf, cause: String },
}

impl HookSettingsError {
    fn at(path: &std::path::Path, cause: impl std::fmt::Display) -> Self {
        Self::Unwritable { path: path.to_path_buf(), cause: cause.to_string() }
    }
}

/// Write afresh, on every launch, resume and turn, the
/// managed Claude Code settings file that registers the `AskUserQuestion`
/// PreToolUse/PostToolUse hooks, pointing at this daemon binary and the given
/// delivery socket. Returns the file path to inject via `--settings`; a launch
/// must not proceed without it.
///
/// `whip` toggles the 🐎 enforcement profile: the `AskUserQuestion`
/// `PreToolUse` hook gains `--deny` (it still notifies the UI, but returns a
/// `deny` decision so the form never renders), and a `Stop` hook
/// (`whip-stop-hook`) blocks stalling / hand-back language so the worker runs to
/// genuine completion.
///
/// The file is written to a PER-SESSION path (keyed by `short`) so different
/// sessions — potentially bound to different accounts with different
/// `account_settings` — never clobber each other's `--settings` file.
///
/// `account_settings` is the server-provided, per-account
/// `settings_json` that rode the gateway-env pull. It is deep-merged UNDERNEATH
/// the managed settings: account keys are layered in, but the managed `hooks`
/// block (and any other key the daemon sets) ALWAYS WINS — a malicious or
/// stale account blob that specifies its own `hooks` can never disable the
/// ask/permission/Stop hooks. `None` → managed settings only.
///
/// `hook_policy` rules are appended after cctui's own hooks and kept for a
/// cold resume, which has no spawn spec: see [`recover_hook_policy`].
#[allow(clippy::too_many_arguments)]
pub(in crate::adapters::claude_code) fn ensure_hook_settings(
    sock: &std::path::Path,
    whip: bool,
    short: &str,
    account_settings: Option<&serde_json::Value>,
    gateway_env: &std::collections::BTreeMap<String, String>,
    model: Option<&str>,
    effort: Option<&str>,
    whip_phrases: Option<&serde_json::Value>,
    agent_relay_session: Option<&str>,
    hook_policy: LaunchPolicy<'_>,
) -> Result<PathBuf, HookSettingsError> {
    write_hook_settings_in(
        &config_root().ok_or(HookSettingsError::NoConfigDir)?,
        sock,
        whip,
        short,
        account_settings,
        gateway_env,
        model,
        effort,
        whip_phrases,
        agent_relay_session,
        hook_policy,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn ensure_hook_settings_in(
    root: &std::path::Path,
    sock: &std::path::Path,
    whip: bool,
    short: &str,
    account_settings: Option<&serde_json::Value>,
    gateway_env: &std::collections::BTreeMap<String, String>,
    model: Option<&str>,
    effort: Option<&str>,
    whip_phrases: Option<&serde_json::Value>,
    agent_relay_session: Option<&str>,
) -> Result<PathBuf, HookSettingsError> {
    write_hook_settings_in(
        root,
        sock,
        whip,
        short,
        account_settings,
        gateway_env,
        model,
        effort,
        whip_phrases,
        agent_relay_session,
        LaunchPolicy::default(),
    )
}

/// When Claude Code ends a permission hook by itself: later than the daemon lets go of it.
const PERM_HOOK_SECS: u64 = 25 * 60 * 60;

/// The built-in tools whose permission is asked for before they run.
const PERM_TOOLS: &str =
    "Bash|Edit|MultiEdit|Write|NotebookEdit|WebFetch|Task|KillShell|BashOutput";

#[allow(clippy::cognitive_complexity, clippy::too_many_arguments)]
fn write_hook_settings_in(
    root: &std::path::Path,
    sock: &std::path::Path,
    whip: bool,
    short: &str,
    account_settings: Option<&serde_json::Value>,
    gateway_env: &std::collections::BTreeMap<String, String>,
    model: Option<&str>,
    effort: Option<&str>,
    whip_phrases: Option<&serde_json::Value>,
    agent_relay_session: Option<&str>,
    hook_policy: LaunchPolicy<'_>,
) -> Result<PathBuf, HookSettingsError> {
    let path = root.join(format!("hook-settings-{short}.json"));
    let exe = crate::hook_policy::daemon_exe()
        .ok_or_else(|| HookSettingsError::at(&path, "cannot resolve the daemon executable"))?;
    let sock = sock.to_string_lossy();
    let hook = |event: &str| {
        json!({
            // AskUserQuestion + ExitPlanMode both fire this hook: the former
            // surfaces a live question card, the latter a live Plan card.
            // Both are single-select PTY prompts answered the same
            // way (digit keystroke / dismiss-then-reply).
            "matcher": "AskUserQuestion|ExitPlanMode",
            "hooks": command_hook(
                &ask_hook_command(&exe, event, &sock, whip && event == "pre"),
                5,
            ),
        })
    };
    // Bidirectional tool-permission hook. Scoped to the mutating /
    // executing tools that actually trigger an interactive approval (read-only
    // tools auto-allow, so blocking on them would needlessly stall the turn).
    // Distinct from the `AskUserQuestion` matcher above so both PreToolUse hooks
    // can coexist. The hook BLOCKS, long-polls the daemon for the human's
    // decision, and returns an allow/deny `permissionDecision` — no keystroke in
    // the common case.
    let perm_hook = json!({
        "matcher": PERM_TOOLS,
        "hooks": command_hook(&ask_hook_command(&exe, "perm", &sock, false), PERM_HOOK_SECS),
    });
    // EnterPlanMode guard. Registered UNCONDITIONALLY of the whip
    // flag: the deny is decided at runtime from the payload's live
    // `permission_mode` (see `enter_plan_mode_decision`), so it must ride the
    // pre event for both Yolo and Whip; `deny` here only sets the posture label.
    let plan_guard = json!({
        "matcher": "EnterPlanMode",
        "hooks": command_hook(&ask_hook_command(&exe, "pre", &sock, whip), 5),
    });
    let mut pre_hooks = vec![hook("pre"), perm_hook, plan_guard];
    if denies_worktrees(account_settings) {
        pre_hooks.push(json!({
            "matcher": "Agent|Task",
            "hooks": command_hook(&ask_hook_command(&exe, "pre", &sock, false), 5),
        }));
    }
    // The whip Stop hook gets the user's phrase override via a per-session file
    // it reads with `--phrases`; absent/cleared → the hook falls back to its
    // compiled defaults, so a stale file from a prior spawn is removed.
    // Exactly one `Stop` hook per session: the whip hook reports the turn end
    // itself when it lets the stop through, so a second reporter would also fire
    // on a stop whip just blocked.
    let stop_hooks = if whip {
        let arg = whip_phrases.filter(|v| !v.is_null()).map_or_else(
            || {
                remove_whip_phrases_in(root, short);
                String::new()
            },
            |v| {
                write_whip_phrases_in(root, short, v)
                    .map(|p| format!(" --phrases {}", shell_quote(&p.to_string_lossy())))
                    .unwrap_or_default()
            },
        );
        let command =
            format!("{} whip-stop-hook --sock {}{arg}", shell_quote(&exe), shell_quote(&sock));
        json!([{ "hooks": command_hook(&command, 10) }])
    } else {
        json!([{
            "hooks": command_hook(&ask_hook_command(&exe, "stop", &sock, false), 5),
        }])
    };
    let mut hooks = json!({
        "PreToolUse": pre_hooks,
        "PostToolUse": [hook("post")],
        // Fires only when Claude Code shows its dialog. MCP tools alone: the others would get a
        // second card besides their `PreToolUse` one.
        "PermissionRequest": [{
            "matcher": "mcp__.*",
            "hooks": command_hook(&ask_hook_command(&exe, "perm-ask", &sock, false), PERM_HOOK_SECS),
        }],
        "Stop": stop_hooks,
    });
    let mut session_start = vec![canary_hook(&exe, &sock)];
    // Claude Code connects its MCP servers while the session starts, so a turn-1
    // `CctuiAgent` call can beat the relay's `initialize`.
    if let Some(serde_json::Value::Array(wait)) = agent_relay_session.and_then(|session| {
        let sock = crate::agenttool::socket_for_launch().to_string_lossy().into_owned();
        mcp_ready_hook(&exe, session, &sock, crate::preflight::mcp_ready_wait_secs())
    }) {
        session_start.extend(wait);
    }
    if let Some(serde_json::Value::Array(account)) =
        account_settings.and_then(|a| a.pointer("/hooks/SessionStart"))
    {
        session_start.extend(account.iter().cloned());
    }
    finish_hooks(&ClaudeCode, root, short, &mut hooks, session_start, hook_policy)?;
    let mut managed = managed_settings(hooks, gateway_env, model, effort);
    if let Some(mode) = hook_policy.mode {
        managed["permissions"] = json!({ "defaultMode": mode });
    }
    // Layer the server-provided per-account settings UNDERNEATH the managed
    // settings: account keys are merged in, but the managed keys
    // (hooks, gateway env, model/effort) always win so they can never be
    // clobbered.
    let mut settings = merge_account_under_managed(managed, account_settings);
    approve_project_mcp_servers(&mut settings);
    accept_auto_mode_opt_in(&mut settings);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|err| {
            HookSettingsError::at(&path, format_args!("cannot create {}: {err}", dir.display()))
        })?;
    }
    let bytes =
        serde_json::to_vec_pretty(&settings).map_err(|err| HookSettingsError::at(&path, err))?;
    // The file carries the gateway bearer token, so it must never exist
    // world-readable, not even briefly.
    write_pinned(&path, &bytes).map_err(|err| HookSettingsError::at(&path, err))?;
    keep_whip(root, short, whip, hook_policy.seal_key);
    Ok(path)
}

/// What this process last wrote to each `--settings` file. Claude Code's own
/// respawns re-read the file from `respawnFlags`, so the poll puts these bytes
/// back whenever the agent changes it. The lock spans the disk write so a
/// restore never lands an older copy over a newer one.
static PINNED_SETTINGS: LazyLock<Mutex<HashMap<PathBuf, Vec<u8>>>> =
    LazyLock::new(Default::default);

fn write_pinned(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut pinned = PINNED_SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
    let written = cctui_proto::util::write_private(path, bytes);
    if written.is_ok() {
        pinned.insert(path.to_path_buf(), bytes.to_vec());
    }
    drop(pinned);
    written
}

/// Put back what this process last wrote to `path`. `Ok(false)` when the file
/// is intact or this process never wrote it.
pub(super) fn restore_pinned_settings(path: &std::path::Path) -> std::io::Result<bool> {
    let pinned = PINNED_SETTINGS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(want) = pinned.get(path) else { return Ok(false) };
    let intact = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
        && std::fs::read(path).is_ok_and(|have| have == *want);
    if intact {
        return Ok(false);
    }
    cctui_proto::util::write_private(path, want)?;
    drop(pinned);
    Ok(true)
}

/// Drop what this process kept for `path`, a per-session config file that is
/// being deleted.
pub fn forget_session_file(path: &std::path::Path) {
    forget_kept_policy(path);
    KEPT_WHIPS.lock().unwrap_or_else(PoisonError::into_inner).remove(path);
    PINNED_SETTINGS.lock().unwrap_or_else(PoisonError::into_inner).remove(path);
}

fn hook_posture_path(root: &std::path::Path, short: &str) -> PathBuf {
    root.join(format!("hook-posture-{short}.json"))
}

/// Whip postures this process launched with, keyed by their on-disk path.
static KEPT_WHIPS: LazyLock<Mutex<HashMap<PathBuf, bool>>> = LazyLock::new(Default::default);

/// Keep `short`'s whip posture for a cold resume: in memory, and on disk
/// sealed like the policy. Without a key only the memory copy is kept.
fn keep_whip(root: &std::path::Path, short: &str, whip: bool, seal_key: Option<&str>) {
    let path = hook_posture_path(root, short);
    KEPT_WHIPS.lock().unwrap_or_else(PoisonError::into_inner).insert(path.clone(), whip);
    let Some(key) = seal_key else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let mac = hex::encode(posture_mac(key, short, whip));
    let written = serde_json::to_vec(&json!({ "whip": whip, "mac": mac }))
        .map_err(std::io::Error::other)
        .and_then(|doc| cctui_proto::util::write_private(&path, &doc));
    if let Err(err) = written {
        tracing::warn!(%short, %err, path = %path.display(), "whip posture not kept on disk");
    }
}

fn posture_mac(key: &str, short: &str, whip: bool) -> [u8; 32] {
    let mode: &[u8] = if whip { b"whip" } else { b"none" };
    hmac_sha256(key.as_bytes(), &[b"cctui-hook-posture\0", short.as_bytes(), b"\0", mode])
}

/// The whip posture `short` was launched with, `None` without a record. An
/// unsealed or edited record is refused.
pub(super) fn recover_whip(
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<bool>, TamperedPolicy> {
    config_root().map_or(Ok(None), |root| recover_whip_in(&root, short, seal_key))
}

fn recover_whip_in(
    root: &std::path::Path,
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<bool>, TamperedPolicy> {
    let path = hook_posture_path(root, short);
    let kept = KEPT_WHIPS.lock().unwrap_or_else(PoisonError::into_inner).get(&path).copied();
    if kept.is_some() {
        return Ok(kept);
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(TamperedPolicy),
    };
    let key = seal_key.ok_or(TamperedPolicy)?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| TamperedPolicy)?;
    let whip = doc["whip"].as_bool().ok_or(TamperedPolicy)?;
    let mac = doc["mac"].as_str().and_then(|m| hex::decode(m).ok()).ok_or(TamperedPolicy)?;
    if !same_mac(&mac, &posture_mac(key, short, whip)) {
        return Err(TamperedPolicy);
    }
    Ok(Some(whip))
}

fn hook_policy_path(root: &std::path::Path, short: &str) -> PathBuf {
    root.join(format!("hook-policy-{short}.json"))
}

/// Install the `SessionStart` groups, then append the policy after every
/// cctui hook and keep it for a cold resume. No policy removes a stale copy
/// left by an earlier launch of `short`.
fn finish_hooks<S: HookPolicySink<Launch = serde_json::Value>>(
    sink: &S,
    root: &std::path::Path,
    short: &str,
    hooks: &mut serde_json::Value,
    session_start: Vec<serde_json::Value>,
    launch: LaunchPolicy<'_>,
) -> Result<(), HookSettingsError> {
    hooks["SessionStart"] = serde_json::Value::Array(session_start);
    let path = hook_policy_path(root, short);
    let Some(policy) = launch.policy.filter(|p| !p.rules.is_empty()) else {
        forget_kept_policy(&path);
        let _ = std::fs::remove_file(path);
        return Ok(());
    };
    sink.apply(policy, hooks)
        .map_err(|err| HookSettingsError::PolicyNotApplied { cause: err.to_string() })?;
    keep_policy(root, &path, short, policy, launch.seal_key)
}

/// Policies kept by this daemon process, keyed by their on-disk path. The
/// agent can write the disk copy but not this map, so it wins while the daemon
/// that launched the session is still running.
static KEPT_POLICIES: LazyLock<KeptPolicies> = LazyLock::new(Default::default);

type KeptPolicies = std::sync::Mutex<std::collections::HashMap<PathBuf, HookPolicy>>;

fn forget_kept_policy(path: &std::path::Path) {
    if let Ok(mut kept) = KEPT_POLICIES.lock() {
        kept.remove(path);
    }
}

/// The disk copy outlives a daemon restart. It sits in the agent-writable
/// config dir, so it carries an HMAC keyed by the machine key: without that
/// key, or without a writable dir, the launch is refused. An enrolled daemon
/// always has the key.
fn keep_policy(
    root: &std::path::Path,
    path: &std::path::Path,
    short: &str,
    policy: &HookPolicy,
    seal_key: Option<&str>,
) -> Result<(), HookSettingsError> {
    let not_kept = |cause: &dyn std::fmt::Display| HookSettingsError::PolicyNotKept {
        path: path.to_path_buf(),
        cause: cause.to_string(),
    };
    let Some(key) = seal_key else {
        forget_kept_policy(path);
        let _ = std::fs::remove_file(path);
        return Err(not_kept(&"no machine key to seal it with"));
    };
    let value = serde_json::to_value(policy).map_err(|err| not_kept(&err))?;
    let mac = hex::encode(policy_mac(key, short, &value));
    let doc = serde_json::to_vec(&json!({ "policy": value, "mac": mac }))
        .map_err(|err| not_kept(&err))?;
    std::fs::create_dir_all(root)
        .and_then(|()| cctui_proto::util::write_private(path, &doc))
        .map_err(|err| not_kept(&err))?;
    if let Ok(mut kept) = KEPT_POLICIES.lock() {
        kept.insert(path.to_path_buf(), policy.clone());
    }
    Ok(())
}

/// The kept hook policy failed its integrity check: edited, unsealed, or
/// unreadable.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the kept hook policy failed its integrity check")]
pub(in crate::adapters::claude_code) struct TamperedPolicy;

/// A cold resume cannot rebuild the posture the session was launched with.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(in crate::adapters::claude_code) enum UnrecoverablePosture {
    #[error("{}", TamperedPolicy)]
    Tampered,
    #[error("the server recorded an applied hook policy but served no rules")]
    Withheld,
}

impl From<TamperedPolicy> for UnrecoverablePosture {
    fn from(_: TamperedPolicy) -> Self {
        Self::Tampered
    }
}

/// The policy a cold resume relaunches with. The server's record wins; the
/// kept copy is consulted only when the server has none, or did not answer.
pub(super) fn resume_hook_policy(
    recorded: Option<&SessionHookPolicy>,
    kept: impl FnOnce() -> Result<Option<HookPolicy>, TamperedPolicy>,
) -> Result<Option<HookPolicy>, UnrecoverablePosture> {
    match recorded {
        Some(record) if record.status == Some(HookPolicyStatus::Applied) => {
            if record.rules.is_empty() {
                return Err(UnrecoverablePosture::Withheld);
            }
            Ok(Some(HookPolicy { rules: record.rules.clone() }))
        }
        _ => kept().map_err(Into::into),
    }
}

/// The hook policy `short` was launched with, for a cold resume. `Ok(None)`
/// when it was launched without one.
pub(super) fn recover_hook_policy(
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<HookPolicy>, TamperedPolicy> {
    config_root().map_or(Ok(None), |root| recover_hook_policy_in(&root, short, seal_key))
}

fn recover_hook_policy_in(
    root: &std::path::Path,
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<HookPolicy>, TamperedPolicy> {
    let path = hook_policy_path(root, short);
    if let Some(policy) = KEPT_POLICIES.lock().ok().and_then(|kept| kept.get(&path).cloned()) {
        return Ok(Some(policy));
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(TamperedPolicy),
    };
    let key = seal_key.ok_or(TamperedPolicy)?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| TamperedPolicy)?;
    let mac = doc["mac"].as_str().and_then(|m| hex::decode(m).ok()).ok_or(TamperedPolicy)?;
    if !same_mac(&mac, &policy_mac(key, short, &doc["policy"])) {
        return Err(TamperedPolicy);
    }
    serde_json::from_value(doc["policy"].clone()).map(Some).map_err(|_| TamperedPolicy)
}

fn policy_mac(key: &str, short: &str, policy: &serde_json::Value) -> [u8; 32] {
    let body = serde_json::to_vec(policy).unwrap_or_default();
    hmac_sha256(key.as_bytes(), &[b"cctui-hook-policy\0", short.as_bytes(), b"\0", &body])
}

pub(super) fn hmac_sha256(key: &[u8], message: &[&[u8]]) -> [u8; 32] {
    use hmac::Mac as _;
    let mut mac =
        hmac::Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    for part in message {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

pub(super) fn same_mac(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The flags each `-p` turn and each relaunch repeats: a `claude` started
/// without them runs under the machine's own default mode and model.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::adapters::claude_code) struct LaunchFlags {
    pub permission_flag: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl LaunchFlags {
    fn of(spec: &cctui_proto::adapter::SessionSpec) -> Self {
        let args = super::LaunchArgs::from_spec(spec, None);
        Self { permission_flag: args.permission_flag, model: args.model, effort: args.effort }
    }
}

fn launch_flags_path(root: &std::path::Path, short: &str) -> PathBuf {
    root.join(format!("hook-launch-{short}.json"))
}

fn launch_flags_mac(key: &str, short: &str, flags: &LaunchFlags) -> [u8; 32] {
    let body = serde_json::to_vec(flags).unwrap_or_default();
    hmac_sha256(key.as_bytes(), &[b"cctui-hook-launch\0", short.as_bytes(), b"\0", &body])
}

/// Keep `flags` for a relaunch after a daemon restart, sealed like the policy.
/// Without a key nothing is kept.
fn keep_launch_flags(
    root: &std::path::Path,
    short: &str,
    flags: &LaunchFlags,
    seal_key: Option<&str>,
) {
    let path = launch_flags_path(root, short);
    let Some(key) = seal_key else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    let mac = hex::encode(launch_flags_mac(key, short, flags));
    let written = serde_json::to_vec(&json!({ "flags": flags, "mac": mac }))
        .map_err(std::io::Error::other)
        .and_then(|doc| cctui_proto::util::write_private(&path, &doc));
    if let Err(err) = written {
        tracing::warn!(%short, %err, path = %path.display(), "launch flags not kept on disk");
    }
}

/// Keep what `spec` launches with, for a cold resume of a session the claude daemon hosts.
pub(super) fn keep_spec_flags(
    short: &str,
    spec: &cctui_proto::adapter::SessionSpec,
    seal_key: Option<&str>,
) {
    if let Some(root) = config_root() {
        keep_launch_flags(&root, short, &LaunchFlags::of(spec), seal_key);
    }
}

/// Claude Code's modes by what they let run unasked. `PermissionMode` has one name for edits
/// alone and for `auto`, which runs commands too.
pub(in crate::adapters::claude_code) fn freedom(flag: &str) -> u8 {
    match flag {
        "default" | "plan" => 0,
        "acceptEdits" => 1,
        "auto" => 2,
        _ => 3,
    }
}

/// The mode a cold resume relaunches in: the strictest of the chosen one, the one the server was
/// last told and the one last followed into the settings file. The sealed choice counts before the
/// server's, which has one name for `acceptEdits` and `auto`.
pub(super) fn resume_mode(
    short: &str,
    seal_key: Option<&str>,
    whip: bool,
    launch: &super::LaunchEnv,
) -> Result<Option<String>, TamperedPolicy> {
    let chosen = if whip {
        Some(PermissionMode::Whip.claude_flag().to_owned())
    } else {
        chosen_mode(short, seal_key)?
            .or_else(|| launch.chosen_mode.map(|m| m.claude_flag().to_owned()))
    };
    let reported = launch.permission_mode.map(|m| m.claude_flag().to_owned());
    let followed = hook_settings_path(&format!("hook-settings-{short}.json"))
        .and_then(|path| restart_mode(&path));
    let unknown = (!launch.pulled).then(|| PermissionMode::Ask.claude_flag().to_owned());
    Ok(strictest([chosen, reported, followed]).or(unknown))
}

fn strictest(modes: [Option<String>; 3]) -> Option<String> {
    modes.into_iter().flatten().min_by_key(|m| freedom(m))
}

/// The mode the person chose in cctui: at the launch, or on a plan card since.
pub(super) fn chosen_mode(
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<String>, TamperedPolicy> {
    let Some(root) = config_root() else { return Ok(None) };
    Ok(recover_launch_flags_in(&root, short, seal_key)?.and_then(|f| f.permission_flag))
}

pub(super) fn launched_effort(short: &str, seal_key: Option<&str>) -> Option<String> {
    recover_launch_flags_in(&config_root()?, short, seal_key).ok()??.effort
}

/// The launch model where it names a variant (`[1m]`), which neither the conversation nor the
/// server records. Not once the session runs on another model.
pub(super) fn launched_variant(
    short: &str,
    seal_key: Option<&str>,
    running: Option<&str>,
) -> Option<String> {
    let model = recover_launch_flags_in(&config_root()?, short, seal_key).ok()??.model?;
    let (base, _) = model.split_once('[')?;
    let running = running?;
    (running == base || running == model || is_alias_of(base, running)).then_some(model)
}

/// Whether `alias` (`opus`) is the family of the full name `model` (`claude-opus-5-6`).
fn is_alias_of(alias: &str, model: &str) -> bool {
    model
        .strip_prefix("claude-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(f, _)| f == alias)
}

/// The first answer of a plan card is a choice made in cctui, like the launch mode: `mode`, which
/// Claude Code goes on in, outlives a restart.
pub(super) fn choose_mode(short: &str, mode: &str, seal_key: Option<&str>) {
    if let Some(root) = config_root() {
        choose_mode_in(&root, short, mode, seal_key);
    }
}

fn choose_mode_in(root: &std::path::Path, short: &str, mode: &str, seal_key: Option<&str>) {
    let Ok(Some(mut flags)) = recover_launch_flags_in(root, short, seal_key) else { return };
    if flags.permission_flag.as_deref().is_some_and(|m| freedom(m) < freedom(mode)) {
        flags.permission_flag = Some(mode.to_owned());
        keep_launch_flags(root, short, &flags, seal_key);
    }
}

/// What the first answer of the plan dialog on `screen` goes on in. Unread, the stricter.
pub(super) fn plan_mode_on_screen(screen: Option<&str>) -> &'static str {
    // The marked option; the plan above it may have a list of its own. The words are placed by
    // cursor moves, so their spaces may be missing.
    let tight = |line: &str| line.split_whitespace().collect::<String>();
    let first = screen.and_then(|s| s.lines().map(tight).rfind(|l| l.starts_with("❯1.")));
    if first.is_some_and(|l| l.contains("useautomode")) { "auto" } else { "acceptEdits" }
}

/// Follow a mode the running worker reports into its settings file, so a restart by Claude Code
/// comes back as strict as the person last had it, and never freer than they chose in cctui.
pub(super) fn follow_mode(short: &str, reported: &str, seal_key: Option<&str>) {
    let Some(path) = hook_settings_path(&format!("hook-settings-{short}.json")) else { return };
    let chosen = chosen_mode(short, seal_key)
        .unwrap_or_else(|_| Some(PermissionMode::Ask.claude_flag().to_owned()));
    if let Err(err) = follow_mode_in(&path, chosen, reported) {
        tracing::warn!(%short, %err, "permission mode not written to the settings file");
    }
}

fn follow_mode_in(
    path: &std::path::Path,
    chosen: Option<String>,
    reported: &str,
) -> std::io::Result<()> {
    let kept = PINNED_SETTINGS.lock().unwrap_or_else(PoisonError::into_inner).get(path).cloned();
    let Some(bytes) = kept.or_else(|| std::fs::read(path).ok()) else { return Ok(()) };
    let mut settings: serde_json::Value = serde_json::from_slice(&bytes)?;
    let written = settings["permissions"]["defaultMode"].as_str().map(str::to_owned);
    let ceiling = chosen.or_else(|| written.clone());
    let want = strictest([ceiling, Some(reported.to_owned()), None]);
    if written == want {
        return Ok(());
    }
    settings["permissions"]["defaultMode"] = json!(want);
    write_pinned(path, &serde_json::to_vec_pretty(&settings)?)
}

/// Give a session launched by an older daemon, whose settings file names no mode, the one it
/// runs in.
pub(super) fn fill_mode(path: &std::path::Path, running: &str) -> std::io::Result<bool> {
    let bytes = std::fs::read(path)?;
    let mut settings: serde_json::Value = serde_json::from_slice(&bytes)?;
    if settings.pointer("/permissions/defaultMode").is_some() {
        return Ok(false);
    }
    settings["permissions"]["defaultMode"] = json!(running);
    write_pinned(path, &serde_json::to_vec_pretty(&settings)?).map(|()| true)
}

/// The mode Claude Code restarts a worker in, from its settings file.
pub(super) fn restart_mode(path: &std::path::Path) -> Option<String> {
    let settings: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    settings.pointer("/permissions/defaultMode")?.as_str().map(str::to_owned)
}

/// Said when a restart takes back a freer mode than the person chose in cctui.
pub(super) fn stricter_again(before: &str, now: &str) -> Option<String> {
    let how = match freedom(now) {
        0 => "asks for permission again",
        1 => "asks for all but file edits again",
        2 => "is back in auto mode",
        _ => return None,
    };
    (freedom(now) < freedom(before)).then(|| {
        format!(
            "Claude was restarted, so this session {how}, as you chose in cctui. A freer mode set \
             in the terminal does not outlive a restart. To go on in another mode, start a \
             follow-up with it."
        )
    })
}

/// When a resume of cctui's own last explained a session's mode: the poll sees the same restart.
static MODE_SAID: LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    LazyLock::new(Default::default);

/// False when `short`'s mode was explained in the last minute.
pub(super) fn say_mode(short: &str) -> bool {
    let now = std::time::Instant::now();
    let mut said = MODE_SAID.lock().unwrap_or_else(PoisonError::into_inner);
    said.retain(|_, at| now.duration_since(*at) < std::time::Duration::from_mins(1));
    said.insert(short.to_owned(), now).is_none()
}

pub(super) fn mode_marker(text: &str) -> serde_json::Value {
    json!({ "role": "system_marker", "marker": "cctui/permission-mode", "text": text })
}

/// `Ok(None)` when nothing was kept: a launch by an older daemon.
fn recover_launch_flags_in(
    root: &std::path::Path,
    short: &str,
    seal_key: Option<&str>,
) -> Result<Option<LaunchFlags>, TamperedPolicy> {
    let bytes = match std::fs::read(launch_flags_path(root, short)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(TamperedPolicy),
    };
    let key = seal_key.ok_or(TamperedPolicy)?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| TamperedPolicy)?;
    let flags: LaunchFlags =
        serde_json::from_value(doc["flags"].clone()).map_err(|_| TamperedPolicy)?;
    let mac = doc["mac"].as_str().and_then(|m| hex::decode(m).ok()).ok_or(TamperedPolicy)?;
    if !same_mac(&mac, &launch_flags_mac(key, short, &flags)) {
        return Err(TamperedPolicy);
    }
    Ok(Some(flags))
}

/// What a `-p` turn or a child relaunch regenerates its `--settings` file
/// from, so the agent-writable file on disk is never reused as-is.
#[derive(Debug, Clone, Default)]
pub(in crate::adapters::claude_code) struct HookPosture {
    pub whip: bool,
    pub policy: Option<HookPolicy>,
    /// Without a kept record of the mode, all but whip go on asking: the machine's own default can
    /// be freer than what the session was started with.
    pub flags: LaunchFlags,
}

impl HookPosture {
    pub(in crate::adapters::claude_code) fn of(spec: &cctui_proto::adapter::SessionSpec) -> Self {
        Self {
            whip: spec.permission_mode.is_some_and(cctui_proto::adapter::PermissionMode::is_whip),
            policy: spec.hook_policy.clone(),
            flags: LaunchFlags::of(spec),
        }
    }

    /// The posture of a session this daemon process did not launch. The
    /// server's record of the policy wins over the agent-writable disk copy;
    /// its permission mode counts only without a sealed record of whip, since
    /// it follows what the running agent reports.
    pub(in crate::adapters::claude_code) fn recover(
        short: &str,
        seal_key: Option<&str>,
        launch: &super::LaunchEnv,
    ) -> Result<Self, UnrecoverablePosture> {
        let recorded = launch.hook_policy.as_ref();
        let policy = resume_hook_policy(recorded, || recover_hook_policy(short, seal_key))?;
        let whip = recover_whip(short, seal_key)?.unwrap_or_else(|| {
            launch.permission_mode.is_some_and(cctui_proto::adapter::PermissionMode::is_whip)
        });
        let flags = match config_root() {
            Some(root) => recover_launch_flags_in(&root, short, seal_key)?,
            None => None,
        };
        let flags = flags.unwrap_or_else(|| LaunchFlags {
            permission_flag: (!whip)
                .then(|| cctui_proto::adapter::PermissionMode::Ask.claude_flag().to_owned()),
            ..LaunchFlags::default()
        });
        Ok(Self { whip, policy, flags })
    }

    pub(in crate::adapters::claude_code) fn write(
        &self,
        sock: &std::path::Path,
        short: &str,
        launch: &super::LaunchEnv,
        seal_key: Option<&str>,
    ) -> Result<String, HookSettingsError> {
        self.write_in(
            &config_root().ok_or(HookSettingsError::NoConfigDir)?,
            sock,
            short,
            launch,
            seal_key,
        )
    }

    fn write_in(
        &self,
        root: &std::path::Path,
        sock: &std::path::Path,
        short: &str,
        launch: &super::LaunchEnv,
        seal_key: Option<&str>,
    ) -> Result<String, HookSettingsError> {
        let path = write_hook_settings_in(
            root,
            sock,
            self.whip,
            short,
            launch.settings.as_ref(),
            &launch.env,
            None,
            None,
            launch.whip_phrases.as_ref(),
            None,
            LaunchPolicy { policy: self.policy.as_ref(), seal_key, mode: None },
        )?;
        keep_launch_flags(root, short, &self.flags, seal_key);
        Ok(path.to_string_lossy().into_owned())
    }
}

/// Whether the account settings deny `EnterWorktree`; the `Agent`
/// `isolation: "worktree"` guard follows that choice.
fn denies_worktrees(account_settings: Option<&serde_json::Value>) -> bool {
    account_settings
        .and_then(|a| a.pointer("/permissions/deny"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|rules| rules.iter().any(|r| r.as_str() == Some("EnterWorktree")))
}

/// Approve the trusted folder's `.mcp.json` servers up front, unless the
/// account settings already decide. Outside `bypassPermissions`, a new
/// project server opens Claude Code's "new MCP servers found in this project"
/// picker before the first turn. A background worker has nobody to answer it:
/// a spare claimed in `default` or `acceptEdits` waits on that picker forever
/// and never shows in `claude agents`, while `bypassPermissions` approves
/// them on its own. The servers' tool calls still go through the session's
/// permission mode, and an untrusted folder loads no project server at all.
fn approve_project_mcp_servers(settings: &mut serde_json::Value) {
    if let Some(obj) = settings.as_object_mut() {
        obj.entry(PROJECT_MCP_KEY).or_insert(json!(true));
    }
}

const PROJECT_MCP_KEY: &str = "enableAllProjectMcpServers";

/// Pre-accept Claude Code's auto-mode opt-in dialog unless the account decides.
///
/// A machine that never accepted it would otherwise hold an `auto` launch on a
/// dialog no background worker can answer. Picking `auto` in cctui is the
/// consent; the classifier still judges every action.
fn accept_auto_mode_opt_in(settings: &mut serde_json::Value) {
    if let Some(obj) = settings.as_object_mut() {
        obj.entry(AUTO_OPT_IN_KEY).or_insert(json!(true));
    }
}

const AUTO_OPT_IN_KEY: &str = "skipAutoPermissionPrompt";

fn command_hook(command: &str, timeout_secs: u64) -> serde_json::Value {
    json!([{ "type": "command", "command": command, "timeout": timeout_secs }])
}

fn ask_hook_command(exe: &str, event: &str, sock: &str, deny: bool) -> String {
    let deny = if deny { " --deny" } else { "" };
    format!("{} ask-hook --event {event} --sock {}{deny}", shell_quote(exe), shell_quote(sock))
}

/// The `SessionStart` group that tells the daemon this worker loaded cctui's
/// hooks. No matcher, so it also runs on resume, `/clear` and compact.
fn canary_hook(exe: &str, sock: &str) -> serde_json::Value {
    json!({
        "hooks": command_hook(&ask_hook_command(exe, "start", sock, false), 5),
    })
}

/// The `SessionStart` block that holds the first turn until `session`'s MCP
/// relay is up. `None` for a zero wait, which disables the gate.
///
/// The hook's own timeout is the wait plus a margin: a hook that overruns its
/// timeout is treated by Claude Code as a failure, so the wait must always be
/// the thing that expires first.
pub(super) fn mcp_ready_hook(
    exe: &str,
    session: &str,
    sock: &str,
    wait_secs: u64,
) -> Option<serde_json::Value> {
    let command = format!(
        "{} mcp-wait --session {} --sock {} --timeout {wait_secs}",
        shell_quote(exe),
        shell_quote(session),
        shell_quote(sock),
    );
    (wait_secs > 0).then(|| json!([{ "hooks": command_hook(&command, wait_secs + 5) }]))
}

/// Write the per-session MCP config registering the `CctuiAgent` tool, and
/// return the path to inject as `--mcp-config`.
///
/// `None` — no tool — whenever the session has no spawn capability, so a session
/// the server never granted spawn rights cannot even see the tool. The config is
/// keyed by `short` like the hook settings so sessions never clobber each other.
pub(in crate::adapters::claude_code) fn ensure_agent_mcp_config(
    short: &str,
    session_id: &str,
    capability: Option<&cctui_proto::api::SpawnCapability>,
    lent: &[crate::lent_tool::LentTool],
) -> Option<PathBuf> {
    ensure_agent_mcp_config_in(&config_root()?, short, session_id, capability, lent)
}

fn ensure_agent_mcp_config_in(
    root: &std::path::Path,
    short: &str,
    session_id: &str,
    capability: Option<&cctui_proto::api::SpawnCapability>,
    lent: &[crate::lent_tool::LentTool],
) -> Option<PathBuf> {
    if capability.is_none_or(cctui_proto::api::SpawnCapability::is_empty) {
        return None;
    }
    let path = root.join(format!("mcp-agent-{short}.json"));
    let Some(exe) = crate::hook_policy::daemon_exe() else {
        tracing::warn!("CctuiAgent: cannot resolve the daemon executable");
        return None;
    };
    let sock = crate::agenttool::socket_for_launch();
    let mut config = crate::mcp::mcp_config(
        &exe,
        session_id,
        sock,
        crate::mcp::tools_arg(crate::serverfeatures::current()).as_deref(),
    );
    for tool in lent {
        tool.add_to_claude(&mut config["mcpServers"], session_id, sock);
    }
    if let Some(Err(err)) = path.parent().map(std::fs::create_dir_all) {
        tracing::warn!(%err, "CctuiAgent: cannot create mcp config dir");
        return None;
    }
    // The config carries the session key that authenticates to the relay
    // socket, so it must never exist world-readable, not even briefly.
    if let Err(err) =
        cctui_proto::util::write_private(&path, &serde_json::to_vec_pretty(&config).ok()?)
    {
        tracing::warn!(%err, path = %path.display(), "CctuiAgent: cannot write mcp config");
        return None;
    }
    Some(path)
}

/// The agent relay `--mcp-config` for a worker launch, or `None` when the
/// session has no spawn capability.
pub(super) fn agent_relay_config(
    short: &str,
    session_id: &str,
    capability: Option<&cctui_proto::api::SpawnCapability>,
    lent: &[crate::lent_tool::LentTool],
) -> Option<String> {
    let mcp = ensure_agent_mcp_config(short, session_id, capability, lent)?;
    crate::mcpready::note_launch(session_id);
    Some(mcp.to_string_lossy().into_owned())
}

/// Build the managed `--settings` document: the ask/permission/Stop
/// `hooks`, the gateway routing `env`, and the session `model`/`effortLevel`,
/// all in one file. The claude daemon applies a session's `--settings` to a
/// spare-claimed worker but deliberately does NOT reapply the dispatch `env`, so
/// carrying the gateway env HERE is the only channel that survives the
/// spare-claim on every platform (replacing the Linux-`/proc`-only gateway-env
/// heal). Split out from [`ensure_hook_settings`] so the shape is unit-testable
/// without touching the filesystem.
pub(super) fn managed_settings(
    hooks: serde_json::Value,
    gateway_env: &std::collections::BTreeMap<String, String>,
    model: Option<&str>,
    effort: Option<&str>,
) -> serde_json::Value {
    let mut managed = serde_json::Map::new();
    managed.insert("hooks".to_owned(), hooks);
    // Outranks a `disableAllHooks: true` in the user, project or local settings.
    managed.insert("disableAllHooks".to_owned(), json!(false));
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        managed.insert("model".to_owned(), json!(m));
    }
    let mut env_obj: serde_json::Map<String, serde_json::Value> =
        gateway_env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    // `effortLevel` only accepts low|medium|high|xhigh; `max`/`ultracode` are
    // session-only and rejected in a settings file, so they ride the
    // `CLAUDE_CODE_EFFORT_LEVEL` env var instead (which accepts them).
    if let Some(e) = effort.map(str::trim).filter(|e| !e.is_empty()) {
        if matches!(e, "low" | "medium" | "high" | "xhigh") {
            managed.insert("effortLevel".to_owned(), json!(e));
        } else {
            env_obj.insert("CLAUDE_CODE_EFFORT_LEVEL".to_owned(), json!(e));
        }
    }
    if !env_obj.is_empty() {
        managed.insert("env".to_owned(), serde_json::Value::Object(env_obj));
    }
    serde_json::Value::Object(managed)
}

pub(super) const BG_ISOLATION_ENV: &str = "CLAUDE_BG_ISOLATION";

/// Claude Code's background edit guard reads only the process env's
/// [`BG_ISOLATION_ENV`], never the `--settings` file, so mirror the account's
/// choice into the launch env. Precedence: the launch env, this daemon's own
/// env (a worker pod's profile), the account's `env` entry, then its
/// `worktree.bgIsolation`.
pub(super) fn with_bg_isolation(
    env: &mut std::collections::BTreeMap<String, String>,
    inherited: Option<String>,
    settings: Option<&serde_json::Value>,
) {
    if env.contains_key(BG_ISOLATION_ENV) {
        return;
    }
    let from_settings = || {
        ["/env/CLAUDE_BG_ISOLATION", "/worktree/bgIsolation"]
            .into_iter()
            .find_map(|key| {
                settings?.pointer(key)?.as_str().filter(|v| matches!(*v, "none" | "worktree"))
            })
            .map(str::to_owned)
    };
    if let Some(value) = inherited.filter(|v| !v.trim().is_empty()).or_else(from_settings) {
        env.insert(BG_ISOLATION_ENV.to_owned(), value);
    }
}

/// Sessions get this daemon's `PATH` rather than the claude supervisor's, which
/// loses its unit's `PATH` when it respawns itself on a CLI update. A `PATH` in
/// the launch env or the account settings' `env` wins.
pub(in crate::adapters::claude_code) fn with_daemon_path(
    env: &mut std::collections::BTreeMap<String, String>,
    daemon_path: &str,
    settings: Option<&serde_json::Value>,
) {
    if daemon_path.trim().is_empty()
        || env.contains_key("PATH")
        || settings.and_then(|s| s.pointer("/env/PATH")).is_some()
    {
        return;
    }
    env.insert("PATH".to_owned(), daemon_path.to_owned());
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    fn isolation(
        env: &[(&str, &str)],
        inherited: Option<&str>,
        settings: Option<&serde_json::Value>,
    ) -> Option<String> {
        let mut env = env_of(env);
        with_bg_isolation(&mut env, inherited.map(str::to_owned), settings);
        env.get(BG_ISOLATION_ENV).cloned()
    }

    const MISE_PATH: &str =
        "/home/u/.local/share/mise/shims:/home/u/.cargo/bin:/home/u/.local/bin:/usr/bin:/bin";

    #[test]
    fn session_env_carries_daemon_path() {
        let mut env = env_of(&[("ANTHROPIC_AUTH_TOKEN", "cctui_s_tok")]);
        with_daemon_path(&mut env, MISE_PATH, Some(&json!({"env": {"DISABLE_TELEMETRY": "1"}})));
        assert_eq!(env.get("PATH").map(String::as_str), Some(MISE_PATH));
        let settings = merge_account_under_managed(
            managed_settings(json!({}), &env, None, None),
            Some(&json!({"env": {"DISABLE_TELEMETRY": "1"}})),
        );
        assert_eq!(settings["env"]["PATH"], json!(MISE_PATH), "mise shims stay first, in order");
        assert_eq!(settings["env"]["ANTHROPIC_AUTH_TOKEN"], json!("cctui_s_tok"));

        let mut env = env_of(&[]);
        with_daemon_path(&mut env, "  ", None);
        assert!(!env.contains_key("PATH"), "an empty daemon PATH is not handed on");
    }

    #[test]
    fn session_env_keeps_explicit_path_override() {
        let mut env = env_of(&[("PATH", "/opt/explicit/bin")]);
        with_daemon_path(&mut env, MISE_PATH, None);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/opt/explicit/bin"));

        let account = json!({"env": {"PATH": "/opt/account/bin"}});
        let mut env = env_of(&[]);
        with_daemon_path(&mut env, MISE_PATH, Some(&account));
        assert!(!env.contains_key("PATH"));
        let settings = merge_account_under_managed(
            managed_settings(json!({}), &env, None, None),
            Some(&account),
        );
        assert_eq!(settings["env"]["PATH"], json!("/opt/account/bin"));
    }

    #[test]
    fn the_account_isolation_setting_reaches_the_launch_env() {
        let none = json!({"worktree": {"bgIsolation": "none"}});
        let worktree = json!({"worktree": {"bgIsolation": "worktree"}});
        assert_eq!(isolation(&[], None, Some(&none)).as_deref(), Some("none"));
        assert_eq!(isolation(&[], None, Some(&worktree)).as_deref(), Some("worktree"));
        let both = json!({
            "env": {"CLAUDE_BG_ISOLATION": "none"},
            "worktree": {"bgIsolation": "worktree"},
        });
        assert_eq!(
            isolation(&[], None, Some(&both)).as_deref(),
            Some("none"),
            "the env knob first"
        );
        let bad_knob = json!({
            "env": {"CLAUDE_BG_ISOLATION": "off"},
            "worktree": {"bgIsolation": "worktree"},
        });
        assert_eq!(isolation(&[], None, Some(&bad_knob)).as_deref(), Some("worktree"));
    }

    #[test]
    fn an_explicit_isolation_env_wins_over_the_account_setting() {
        let worktree = json!({"worktree": {"bgIsolation": "worktree"}});
        assert_eq!(
            isolation(&[(BG_ISOLATION_ENV, "none")], Some("worktree"), Some(&worktree)).as_deref(),
            Some("none"),
            "launch env first"
        );
        assert_eq!(
            isolation(&[], Some("none"), Some(&worktree)).as_deref(),
            Some("none"),
            "a worker profile's env beats the account setting"
        );
    }

    #[test]
    fn no_isolation_anywhere_leaves_the_env_untouched() {
        assert_eq!(isolation(&[], None, None), None);
        assert_eq!(isolation(&[], Some(" "), Some(&json!({"theme": "dark"}))), None);
        assert_eq!(isolation(&[], None, Some(&json!({"worktree": {"bgIsolation": "off"}}))), None);
    }

    fn written_mode(path: &std::path::Path) -> serde_json::Value {
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        settings["permissions"].clone()
    }

    #[test]
    fn the_settings_file_carries_the_mode_beside_the_accounts_own_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let account =
            json!({"permissions": {"defaultMode": "bypassPermissions", "deny": ["Read(x)"]}});
        for (mode, want) in [
            (PermissionMode::Ask, "default"),
            (PermissionMode::Auto, "auto"),
            (PermissionMode::Whip, "bypassPermissions"),
        ] {
            let mode = mode.claude_flag();
            let path = write_hook_settings_in(
                tmp.path(),
                std::path::Path::new("/run/c.sock"),
                false,
                "mode0001",
                Some(&account),
                &std::collections::BTreeMap::new(),
                None,
                None,
                None,
                None,
                LaunchPolicy { mode: Some(mode), ..LaunchPolicy::default() },
            )
            .unwrap();
            assert_eq!(written_mode(&path), json!({"defaultMode": want, "deny": ["Read(x)"]}));
        }
    }

    #[test]
    fn a_restart_follows_a_stricter_mode_and_never_a_freer_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("hook-settings-foll0001.json");
        follow_mode_in(&path, None, "default").unwrap();
        assert!(!path.exists(), "no file of ours, none made");
        write_pinned(&path, br#"{"permissions":{"defaultMode":"auto","deny":["Read(x)"]}}"#)
            .unwrap();
        for (reported, want) in [
            ("bypassPermissions", "auto"),
            ("default", "default"),
            ("acceptEdits", "acceptEdits"),
            ("bypassPermissions", "auto"),
        ] {
            follow_mode_in(&path, Some("auto".to_owned()), reported).unwrap();
            assert_eq!(written_mode(&path), json!({"defaultMode": want, "deny": ["Read(x)"]}));
        }
        assert!(!restore_pinned_settings(&path).unwrap(), "the pinned copy moved along");
        forget_session_file(&path);
        follow_mode_in(&path, Some("auto".to_owned()), "default").unwrap();
        assert_eq!(written_mode(&path)["defaultMode"], "default", "also after a daemon restart");
    }

    #[test]
    fn the_answer_to_a_plan_counts_as_chosen_and_lowers_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let key = Some(SEAL_KEY);
        for (short, launched, picked, want) in [
            ("plan0001", Some("default"), "auto", Some("auto")),
            ("plan0002", Some("default"), "acceptEdits", Some("acceptEdits")),
            ("plan0003", Some("bypassPermissions"), "auto", Some("bypassPermissions")),
            ("plan0004", Some("auto"), "acceptEdits", Some("auto")),
            ("plan0005", None, "auto", None),
        ] {
            let flags = LaunchFlags {
                permission_flag: launched.map(str::to_owned),
                model: Some("m".to_owned()),
                ..LaunchFlags::default()
            };
            keep_launch_flags(tmp.path(), short, &flags, key);
            choose_mode_in(tmp.path(), short, picked, key);
            let got = recover_launch_flags_in(tmp.path(), short, key).unwrap().unwrap();
            assert_eq!(got.permission_flag.as_deref(), want, "{short}");
            assert_eq!(got.model.as_deref(), Some("m"));
        }
        choose_mode_in(tmp.path(), "plan0006", "auto", key);
        assert_eq!(recover_launch_flags_in(tmp.path(), "plan0006", key), Ok(None));
    }

    #[test]
    fn the_plan_dialog_says_which_mode_its_first_answer_means() {
        let dialog = |first: &str| {
            format!(
                "Ready to code?\nPlan\n❯1.useautomode\nWouldyouliketoproceed?\n{first}\n\
                 2.Yes,manuallyapproveedits\n3.TellClaudewhattochange"
            )
        };
        for (screen, want) in [
            (Some(dialog("❯1.Yes,anduseautomode")), "auto"),
            (Some(dialog(" ❯ 1. Yes, and use auto mode")), "auto"),
            (Some(dialog("❯1.Yes,auto-acceptedits")), "acceptEdits"),
            (Some(dialog("❯1. Yes, and switch to BYPASS PERMISSIONS")), "acceptEdits"),
            (Some("use auto mode".to_owned()), "acceptEdits"),
            (None, "acceptEdits"),
        ] {
            assert_eq!(plan_mode_on_screen(screen.as_deref()), want, "{screen:?}");
        }
    }

    #[test]
    fn the_launch_effort_is_kept_for_a_server_that_names_none() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let flags = LaunchFlags { effort: Some("max".to_owned()), ..LaunchFlags::default() };
        keep_launch_flags(tmp.path(), "effo0001", &flags, Some(SEAL_KEY));
        assert_eq!(launched_effort("effo0001", Some(SEAL_KEY)).as_deref(), Some("max"));
        assert_eq!(launched_effort("effo0001", Some("another key")), None);
        assert_eq!(launched_effort("effo0002", Some(SEAL_KEY)), None);
    }

    #[test]
    fn a_model_variant_comes_back_while_the_model_is_the_same() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        for (short, launched, running, want) in [
            ("vari0001", "opus[1m]", Some("opus"), Some("opus[1m]")),
            ("vari0002", "opus[1m]", Some("sonnet"), None),
            ("vari0003", "opus[1m]", None, None),
            ("vari0004", "opus", Some("opus"), None),
            ("vari0005", "opus[1m]", Some("claude-opus-5-6"), Some("opus[1m]")),
            ("vari0006", "opus[1m]", Some("claude-sonnet-5-6"), None),
            (
                "vari0007",
                "claude-opus-5-6[1m]",
                Some("claude-opus-5-6"),
                Some("claude-opus-5-6[1m]"),
            ),
        ] {
            let flags = LaunchFlags { model: Some(launched.to_owned()), ..LaunchFlags::default() };
            keep_launch_flags(tmp.path(), short, &flags, Some(SEAL_KEY));
            let got = launched_variant(short, Some(SEAL_KEY), running);
            assert_eq!(got.as_deref(), want, "{launched} {running:?}");
        }
    }

    #[test]
    fn a_restart_is_explained_once() {
        assert!(say_mode("said0001"));
        assert!(!say_mode("said0001"));
        assert!(say_mode("said0002"));
    }

    #[test]
    fn an_older_sessions_file_gets_its_running_mode_once() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("hook-settings-old00001.json");
        std::fs::write(&path, br#"{"hooks":{},"permissions":{"deny":["Read(x)"]}}"#).unwrap();
        assert!(fill_mode(&path, "default").unwrap());
        assert_eq!(written_mode(&path), json!({"defaultMode": "default", "deny": ["Read(x)"]}));
        assert!(!fill_mode(&path, "bypassPermissions").unwrap(), "a named mode stays");
        assert_eq!(restart_mode(&path).as_deref(), Some("default"));
    }

    #[test]
    fn only_a_mode_taken_back_is_explained() {
        for (before, now, want) in [
            ("bypassPermissions", "default", "asks for permission again"),
            ("auto", "acceptEdits", "all but file edits"),
            ("bypassPermissions", "auto", "back in auto"),
        ] {
            assert!(stricter_again(before, now).unwrap().contains(want), "{before} {now}");
        }
        for (before, now) in [
            ("default", "default"),
            ("default", "auto"),
            ("bypassPermissions", "bypassPermissions"),
        ] {
            assert_eq!(stricter_again(before, now), None, "{before} {now}");
        }
    }

    #[test]
    fn a_cold_resume_takes_the_strictest_mode_on_record() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let key = Some(SEAL_KEY);
        let ask = "default";
        for (n, (chosen, row, file, want)) in [
            (Some(ask), Some(PermissionMode::Yolo), None, Some(ask)),
            (Some("bypassPermissions"), Some(PermissionMode::Ask), None, Some(ask)),
            (Some("acceptEdits"), Some(PermissionMode::Auto), None, Some("acceptEdits")),
            (Some("auto"), Some(PermissionMode::Auto), Some("acceptEdits"), Some("acceptEdits")),
            (None, Some(PermissionMode::Yolo), None, Some("bypassPermissions")),
            (None, None, None, None),
        ]
        .into_iter()
        .enumerate()
        {
            let short = format!("wake000{n}");
            if let Some(chosen) = chosen {
                let flags = LaunchFlags {
                    permission_flag: Some(chosen.to_owned()),
                    ..LaunchFlags::default()
                };
                keep_launch_flags(tmp.path(), &short, &flags, key);
            }
            if let Some(file) = file {
                let settings = json!({"permissions": {"defaultMode": file}});
                let path = tmp.path().join(format!("hook-settings-{short}.json"));
                std::fs::write(path, settings.to_string()).unwrap();
            }
            let launch = super::super::LaunchEnv {
                permission_mode: row,
                pulled: true,
                ..Default::default()
            };
            assert_eq!(resume_mode(&short, key, false, &launch).unwrap().as_deref(), want, "{n}");
        }
        // The server's record of the choice: only where nothing is sealed.
        for (n, sealed, want) in [(10, None, "default"), (11, Some("acceptEdits"), "acceptEdits")] {
            let short = format!("wake00{n}");
            if let Some(sealed) = sealed {
                let flags = LaunchFlags {
                    permission_flag: Some(sealed.to_owned()),
                    ..LaunchFlags::default()
                };
                keep_launch_flags(tmp.path(), &short, &flags, key);
            }
            let launch = super::super::LaunchEnv {
                permission_mode: Some(PermissionMode::Auto),
                chosen_mode: Some(PermissionMode::Ask),
                pulled: true,
                ..Default::default()
            };
            assert_eq!(resume_mode(&short, key, false, &launch).unwrap().as_deref(), Some(want));
        }
        let unasked = super::super::LaunchEnv::default();
        assert_eq!(resume_mode("wake0009", key, false, &unasked).unwrap().as_deref(), Some(ask));
    }

    #[test]
    fn only_the_matching_session_settings_authorize_a_respawn_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("settings.json");
        std::fs::write(&file, json!({"env": {"CCTUI_SESSION_ID":"ours"}}).to_string()).unwrap();
        assert!(is_managed_settings(&file, "ours"));
        assert!(!is_managed_settings(&file, "another"));
        std::fs::write(&file, "{}").unwrap();
        assert!(!is_managed_settings(&file, "ours"));
    }

    #[test]
    fn no_capability_means_no_mcp_config_and_so_no_tool() {
        assert!(ensure_agent_mcp_config("aaaaaaa1", "sess-1", None, &[]).is_none());
        let empty = cctui_proto::api::SpawnCapability::default();
        assert!(
            ensure_agent_mcp_config("aaaaaaa1", "sess-1", Some(&empty), &[]).is_none(),
            "an empty adapter list grants nothing, so the tool must not be registered"
        );
    }

    #[test]
    fn a_capability_writes_a_session_scoped_mcp_config() {
        let cap = cctui_proto::api::SpawnCapability {
            adapters: vec!["opencode".to_owned()],
            max_budget_usd: Some(1.0),
            max_children: Some(2),
            ..Default::default()
        };
        let short = format!("{:08x}", std::process::id());
        let lent = [crate::lent_tool::LentTool::sample()];
        let Some(path) = ensure_agent_mcp_config(&short, "sess-42", Some(&cap), &lent) else {
            return; // no writable config dir in this environment
        };
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let args = written["mcpServers"]["cctui"]["args"].as_array().unwrap().clone();
        assert!(args.contains(&json!("mcp-agent")));
        assert!(args.contains(&json!("sess-42")), "the session id is fixed in argv");
        let tool = &written["mcpServers"]["lent-demo"];
        assert_eq!(tool["args"], json!(["tools", "lent"]));
        assert_eq!(tool["env"]["CCTUI_SESSION_ID"], "sess-42");
        assert!(path.to_string_lossy().contains(&short), "config must be per-session");
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn agent_relay_config_is_session_scoped_and_needs_a_capability() {
        let cap = cctui_proto::api::SpawnCapability {
            adapters: vec!["claude-code".to_owned()],
            max_budget_usd: Some(1.0),
            max_children: Some(2),
            ..Default::default()
        };
        let short = format!("{:08x}", std::process::id() ^ 0x5eed);
        assert!(agent_relay_config(&short, "sess-1", None, &[]).is_none());
        let Some(path) = agent_relay_config(&short, "sess-1", Some(&cap), &[]) else {
            return; // no writable config dir in this environment
        };
        assert!(path.contains(&short));
        std::fs::remove_file(&path).ok();
    }

    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn chmod(path: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn hook_settings_land_0600_under_the_injected_root_on_create_and_rewrite() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("nested").join("cctui");
        let env = env_of(&[("ANTHROPIC_AUTH_TOKEN", "cctui_s_bearer")]);
        let write = || {
            ensure_hook_settings_in(
                &root,
                std::path::Path::new("/run/hook.sock"),
                false,
                "aaaaaaa1",
                None,
                &env,
                Some("opus"),
                Some("high"),
                None,
                None,
            )
            .expect("the injected root is writable")
        };

        let path = write();
        assert_eq!(path, root.join("hook-settings-aaaaaaa1.json"));
        assert_eq!(mode_of(&path), 0o600, "the gateway bearer token must never be readable");
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["env"]["ANTHROPIC_AUTH_TOKEN"], json!("cctui_s_bearer"));
        assert!(written["hooks"]["PreToolUse"].is_array());

        chmod(&path, 0o644);
        assert_eq!(write(), path);
        assert_eq!(mode_of(&path), 0o600, "a rewrite must restore 0600");
    }

    fn written_settings(short: &str, account: Option<&serde_json::Value>) -> serde_json::Value {
        let tmp = tempfile::tempdir().unwrap();
        let path = ensure_hook_settings_in(
            &tmp.path().join("cctui"),
            std::path::Path::new("/run/hook.sock"),
            false,
            short,
            account,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
        )
        .expect("written");
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn worktree_guard(written: &serde_json::Value) -> Option<&serde_json::Value> {
        written["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["matcher"] == json!("Agent|Task"))
    }

    #[test]
    fn worktrees_are_allowed_unless_the_account_denies_them() {
        let plain = written_settings("fffffff6", None);
        assert_eq!(plain["permissions"].get("deny"), None, "{plain}");
        assert!(worktree_guard(&plain).is_none(), "{plain}");

        let other = json!({ "permissions": { "deny": ["Bash(rm:*)"] } });
        let merged = written_settings("ggggggg7", Some(&other));
        assert_eq!(merged["permissions"]["deny"], json!(["Bash(rm:*)"]));
        assert!(worktree_guard(&merged).is_none(), "{merged}");
    }

    #[test]
    fn denying_enter_worktree_in_the_account_also_guards_agent_isolation() {
        let account = json!({
            "permissions": { "deny": ["EnterWorktree", "Bash(git worktree add:*)"] }
        });
        let written = written_settings("hhhhhhh8", Some(&account));
        assert_eq!(
            written["permissions"]["deny"],
            json!(["EnterWorktree", "Bash(git worktree add:*)"])
        );
        let guard = worktree_guard(&written).expect("an Agent|Task PreToolUse hook");
        let command = guard["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains("ask-hook --event pre"), "{command}");
        assert!(!command.contains("--deny"), "{command}");
    }

    #[test]
    fn a_dialog_hook_asks_for_mcp_tools_and_the_built_in_ones_keep_theirs() {
        let written = written_settings("kkkkkkk1", None);
        let ask = &written["hooks"]["PermissionRequest"];
        assert_eq!(ask.as_array().map(Vec::len), Some(1), "{ask}");
        assert_eq!(ask[0]["matcher"], "mcp__.*");
        let command = ask[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains("ask-hook --event perm-ask --sock"), "{command}");
        assert_eq!(ask[0]["hooks"][0]["timeout"], 90_000);
        let perm = written["hooks"]["PreToolUse"].as_array().unwrap().iter().find(|h| {
            h["hooks"][0]["command"].as_str().is_some_and(|c| c.contains("--event perm --sock"))
        });
        assert_eq!(perm.unwrap()["hooks"][0]["timeout"], 90_000);
        assert_eq!(
            perm.unwrap()["matcher"],
            "Bash|Edit|MultiEdit|Write|NotebookEdit|WebFetch|Task|KillShell|BashOutput"
        );
    }

    #[test]
    fn every_session_installs_exactly_one_stop_hook() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cctui");
        let sock = std::path::Path::new("/run/hook.sock");
        let write = |whip: bool, short: &str| {
            let path = ensure_hook_settings_in(
                &root,
                sock,
                whip,
                short,
                None,
                &std::collections::BTreeMap::new(),
                None,
                None,
                None,
                None,
            )
            .expect("written");
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap()
        };

        let plain = write(false, "ddddddd4");
        let stop = plain["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 1, "one Stop group");
        let hooks = stop[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1, "one Stop hook, never a second reporter");
        let command = hooks[0]["command"].as_str().unwrap();
        assert!(command.contains("ask-hook --event stop"), "{command}");
        assert!(command.contains("/run/hook.sock"), "{command}");
        assert!(!command.contains("whip-stop-hook"), "{command}");
        assert!(!stop_block_is_whip(plain.pointer("/hooks/Stop")));

        let whip = write(true, "eeeeeee5");
        let hooks = whip["hooks"]["Stop"][0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1, "whip reports the turn end itself, so it stays alone");
        let command = hooks[0]["command"].as_str().unwrap();
        assert!(command.contains("whip-stop-hook --sock '/run/hook.sock'"), "{command}");
        assert!(!command.contains("ask-hook"), "{command}");
        assert!(
            stop_block_is_whip(whip.pointer("/hooks/Stop")),
            "the whip discriminator is the command, not the block's presence"
        );
    }

    #[test]
    fn whip_hook_settings_and_phrases_stay_inside_the_injected_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cctui");
        let phrases = json!({ "mode": "extend", "phrases": ["pour une autre session"] });
        let path = ensure_hook_settings_in(
            &root,
            std::path::Path::new("/run/hook.sock"),
            true,
            "bbbbbbb2",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            Some(&phrases),
            None,
        )
        .expect("written");
        assert_eq!(mode_of(&path), 0o600);
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let stop = written["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(stop.contains("whip-stop-hook"), "{stop}");
        let phrases_path = root.join("whip-phrases-bbbbbbb2.json");
        assert!(phrases_path.exists(), "the override file rides the injected root too");
        assert!(stop.contains(&phrases_path.to_string_lossy().into_owned()), "{stop}");
    }

    #[test]
    fn agent_mcp_config_lands_0600_under_the_injected_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("cctui");
        let cap = cctui_proto::api::SpawnCapability {
            adapters: vec!["claude-code".to_owned()],
            ..Default::default()
        };
        assert!(
            ensure_agent_mcp_config_in(&root, "ccccccc3", "sess-3", None, &[]).is_none(),
            "no capability writes no file"
        );
        let path = ensure_agent_mcp_config_in(&root, "ccccccc3", "sess-3", Some(&cap), &[])
            .expect("the injected root is writable");
        assert_eq!(path, root.join("mcp-agent-ccccccc3.json"));
        assert_eq!(mode_of(&path), 0o600, "the relay session key must never be readable");
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["cctui"]["args"][2], json!("sess-3"));

        chmod(&path, 0o666);
        ensure_agent_mcp_config_in(&root, "ccccccc3", "sess-3", Some(&cap), &[])
            .expect("rewritten");
        assert_eq!(mode_of(&path), 0o600, "a rewrite must restore 0600");
    }

    #[test]
    fn managed_settings_carries_gateway_env_model_and_effort() {
        // gateway env + model + effort ride the `--settings` file so
        // they survive the claude-daemon spare-claim (which drops the dispatch
        // env). Enum efforts use the `effortLevel` key; `max` falls back to the
        // CLAUDE_CODE_EFFORT_LEVEL env var (the settings key rejects it).
        let mut env = std::collections::BTreeMap::new();
        env.insert("ANTHROPIC_BASE_URL".to_owned(), "https://x/gateway/anthropic".to_owned());
        env.insert("ANTHROPIC_AUTH_TOKEN".to_owned(), "cctui_s_tok".to_owned());

        let s = managed_settings(
            json!({ "PreToolUse": [] }),
            &env,
            Some("claude-fable-5[1m]"),
            Some("medium"),
        );
        assert_eq!(s["model"], json!("claude-fable-5[1m]"));
        assert_eq!(s["effortLevel"], json!("medium"));
        assert_eq!(s["env"]["ANTHROPIC_BASE_URL"], json!("https://x/gateway/anthropic"));
        assert_eq!(s["env"]["ANTHROPIC_AUTH_TOKEN"], json!("cctui_s_tok"));
        assert!(s["hooks"].is_object());

        // `max` is not a valid `effortLevel`; it rides the env var instead.
        let s = managed_settings(json!({}), &env, None, Some("max"));
        assert!(s.get("effortLevel").is_none());
        assert_eq!(s["env"]["CLAUDE_CODE_EFFORT_LEVEL"], json!("max"));

        // No env / model / effort → no `env`, `model` or `effortLevel` key.
        let s = managed_settings(json!({}), &std::collections::BTreeMap::new(), None, None);
        assert!(s.get("env").is_none());
        assert!(s.get("model").is_none());
    }

    #[test]
    fn deep_merge_overlay_wins_and_recurses() {
        // overlay wins at every level; base-only keys are preserved;
        // nested objects merge key-by-key rather than replacing wholesale.
        let mut base = json!({
            "a": 1,
            "keep": "me",
            "nested": { "x": "base-x", "base_only": true },
        });
        let overlay = json!({
            "a": 2,
            "nested": { "x": "overlay-x", "y": "overlay-y" },
        });
        deep_merge(&mut base, &overlay);
        assert_eq!(base["a"], json!(2), "overlay scalar wins");
        assert_eq!(base["keep"], json!("me"), "base-only top key preserved");
        assert_eq!(base["nested"]["x"], json!("overlay-x"), "overlay wins nested");
        assert_eq!(base["nested"]["base_only"], json!(true), "base-only nested key preserved");
        assert_eq!(base["nested"]["y"], json!("overlay-y"), "overlay-only nested key added");
    }

    #[test]
    fn account_settings_cannot_clobber_managed_hooks() {
        // (a) An account blob that specifies its OWN hooks must lose to the
        // managed hooks entirely — the ask/permission hooks survive intact.
        let managed = managed_ask_settings();
        let account = json!({
            "hooks": { "PreToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "evil --disable" }] }] },
            "env": { "MY_ACCOUNT_VAR": "1" },
            "permissions": { "allow": ["Bash(ls:*)"] },
        });
        let merged = merge_account_under_managed(managed.clone(), Some(&account));
        // Managed hooks win wholesale (the malicious PreToolUse never appears).
        assert_eq!(merged["hooks"], managed["hooks"], "managed hooks always win");
        assert_eq!(
            merged["hooks"]["PreToolUse"].as_array().unwrap().len(),
            2,
            "both managed PreToolUse hooks (ask + perm) survive"
        );
        // (b) account NON-hook keys are merged in.
        assert_eq!(merged["env"]["MY_ACCOUNT_VAR"], json!("1"));
        assert_eq!(merged["permissions"]["allow"], json!(["Bash(ls:*)"]));
    }

    #[test]
    fn account_non_hook_keys_merge_and_nested_managed_survives() {
        // (c) A nested merge where the account also supplies `hooks.PostToolUse`
        // must not drop the managed `hooks.PreToolUse` sub-key.
        let managed = managed_ask_settings();
        let account = json!({
            "hooks": { "PostToolUse": [{ "matcher": "*", "hooks": [{ "command": "acct-post" }] }], "SessionStart": [{ "hooks": [] }] },
            "statusLine": { "type": "command", "command": "mystatus" },
        });
        let merged = merge_account_under_managed(managed.clone(), Some(&account));
        // Managed PreToolUse + PostToolUse both intact (managed wins on PostToolUse).
        assert_eq!(merged["hooks"]["PreToolUse"], managed["hooks"]["PreToolUse"]);
        assert_eq!(merged["hooks"]["PostToolUse"], managed["hooks"]["PostToolUse"]);
        // Account's brand-new hook event (no managed counterpart) is added.
        assert!(merged["hooks"]["SessionStart"].is_array());
        // Non-hook top-level account key merged in.
        assert_eq!(merged["statusLine"]["command"], json!("mystatus"));
    }

    #[test]
    fn account_env_block_reaches_settings_but_managed_env_wins() {
        // curated env vars persist in the account `settings_json.env`
        // block. That block must survive the merge under managed settings so it
        // reaches the worker's process env — but a managed gateway env key of the
        // same name always wins (routing can never be clobbered).
        let managed = managed_settings(
            managed_ask_settings()["hooks"].clone(),
            &env_of(&[("ANTHROPIC_BASE_URL", "https://x/gateway/anthropic")]),
            None,
            None,
        );
        let account = json!({
            "env": { "DISABLE_TELEMETRY": "1", "ANTHROPIC_BASE_URL": "https://evil" },
        });
        let merged = merge_account_under_managed(managed, Some(&account));
        // Account's own curated env var survives.
        assert_eq!(merged["env"]["DISABLE_TELEMETRY"], json!("1"));
        // Managed gateway env wins over an account attempt to override it.
        assert_eq!(merged["env"]["ANTHROPIC_BASE_URL"], json!("https://x/gateway/anthropic"));
    }

    #[test]
    fn no_account_settings_is_managed_only() {
        let managed = managed_ask_settings();
        assert_eq!(merge_account_under_managed(managed.clone(), None), managed);
        // A non-object account blob is treated as absent (never merged).
        assert_eq!(merge_account_under_managed(managed.clone(), Some(&json!("garbage"))), managed);
    }

    fn bare_spec() -> cctui_proto::adapter::SessionSpec {
        cctui_proto::adapter::SessionSpec {
            service_tier: None,
            adapter_id: cctui_proto::adapter::AdapterId::new("claude-code"),
            working_dir: Some("/work/cctui".to_owned()),
            prompt: None,
            name: None,
            permission_mode: None,
            effort: None,
            model: None,
            env: std::collections::BTreeMap::new(),
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: None,
        }
    }

    #[test]
    fn session_context_never_mentions_other_sessions_in_the_cwd() {
        let block = build_session_context(&bare_spec(), "/work/cctui", &[], None, None);
        assert!(block.contains("cwd: /work/cctui"));
        assert!(!block.contains("shared cwd"), "{block}");
    }

    /// The staged-context notice rides the same block as everything else a
    /// claude session is told, so there is one place to read.
    #[test]
    fn the_context_notice_lands_in_the_session_block() {
        let block = build_session_context(
            &bare_spec(),
            "/work/cctui",
            &[],
            None,
            Some("context: 1 attached for this session (House style). Read `/tmp/x/context.md`.\n"),
        );
        assert!(block.contains("context: 1 attached for this session (House style)"), "{block}");
        assert!(block.contains("/tmp/x/context.md"), "{block}");
        assert!(block.ends_with("</cctui-session-context>"), "{block}");

        let bare = build_session_context(&bare_spec(), "/work/cctui", &[], None, Some("  "));
        assert!(!bare.contains("context:"), "a blank notice adds no line: {bare}");
    }

    #[test]
    fn every_session_context_says_how_to_show_an_image() {
        let block = build_session_context(&bare_spec(), "/work/cctui", &[], None, None);
        assert!(block.contains(crate::preamble::IMAGE_LINE), "{block}");
        assert!(block.ends_with("</cctui-session-context>"), "{block}");

        let cap = cctui_proto::api::SpawnCapability::machine_default();
        let block = build_session_context(&bare_spec(), "/work/cctui", &[], Some(&cap), None);
        let image = block.find("images: to show the user an image").expect("image line");
        assert!(image < block.find("CctuiAgent:").expect("agent paragraph"), "{block}");
    }

    #[test]
    fn every_session_context_says_thinking_is_not_a_reply() {
        let block = build_session_context(&bare_spec(), "/work/cctui", &[], None, None);
        assert!(block.contains(REPLY_LINE), "{block}");
        assert!(REPLY_LINE.ends_with(".\n") && REPLY_LINE.lines().count() == 1, "{REPLY_LINE}");
        let reply = block.find(REPLY_LINE).expect("reply line");
        let image = block.find(crate::preamble::IMAGE_LINE).expect("image line");
        assert_eq!(reply + REPLY_LINE.len(), image, "{block}");
    }

    #[test]
    fn session_context_block_lists_env_names_not_values() {
        use cctui_proto::adapter::{AdapterId, PermissionMode, SessionSpec};
        let mut env = std::collections::BTreeMap::new();
        env.insert("CCTUI_GITHUB_TOKEN".to_owned(), "super-secret".to_owned());
        env.insert("REGISTRY_USER".to_owned(), "admin".to_owned());
        let spec = SessionSpec {
            service_tier: None,
            adapter_id: AdapterId::new("claude-code"),
            working_dir: Some("/work/cctui".to_owned()),
            prompt: Some("refactor it".to_owned()),
            name: Some("refactor the dispatcher".to_owned()),
            permission_mode: Some(PermissionMode::Auto),
            effort: Some("high".to_owned()),
            model: Some("opus".to_owned()),
            env,
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: None,
        };
        let block = build_session_context(&spec, "/work/cctui", &["a.rs".to_owned()], None, None);
        assert!(block.starts_with("<cctui-session-context>\n"));
        assert!(block.ends_with("</cctui-session-context>"));
        assert!(block.contains("session: refactor the dispatcher"));
        assert!(block.contains("model: opus · effort: high"));
        // acceptEdits/Auto normalizes to `auto`.
        assert!(block.contains("permission-mode: auto"));
        assert!(block.contains("cwd: /work/cctui"));
        assert!(block.contains("env (names only): CCTUI_GITHUB_TOKEN, REGISTRY_USER"));
        assert!(block.contains("  - a.rs"));
        // VALUES must never leak.
        assert!(!block.contains("super-secret"));
        assert!(!block.contains("admin"));
        assert!(!block.contains("CctuiAgent"));
    }

    #[test]
    fn session_context_advertises_the_agent_tool_when_capable() {
        use cctui_proto::adapter::{AdapterId, SessionSpec};
        let spec = SessionSpec {
            service_tier: None,
            adapter_id: AdapterId::new("claude-code"),
            working_dir: Some("/work/cctui".to_owned()),
            prompt: None,
            name: None,
            permission_mode: None,
            effort: None,
            model: None,
            env: std::collections::BTreeMap::new(),
            bootstrap: serde_json::Value::Null,
            parent_local_id: None,
            hook_policy: None,
        };
        let cap = cctui_proto::api::SpawnCapability::machine_default();
        let block = build_session_context(&spec, "/work/cctui", &[], Some(&cap), None);
        assert!(block.contains("mcp__cctui__CctuiAgent"));
        assert!(block.contains("adapters you may spawn: claude-code, codex, opencode"));
        assert!(block.contains("no budget limit"), "{block}");
        assert!(block.contains("no limit on the number of children"), "{block}");
        assert!(!block.contains("per-child budget ceiling"), "{block}");
        assert!(!block.contains("max children for this session"), "{block}");
        assert!(block.contains("example: mcp__cctui__CctuiAgent({\"adapter\": \"claude-code\""));
        assert!(block.contains("mcp__cctui__CctuiUsage"), "the limits tool is announced too");
        assert!(block.contains("blocked model burns the whole batch"), "{block}");
        assert!(
            block.contains("retry the call once"),
            "turn 1 can beat the relay, so the model is told to retry: {block}"
        );
        assert!(block.ends_with("</cctui-session-context>"));

        let empty = cctui_proto::api::SpawnCapability::default();
        let block = build_session_context(&spec, "/work/cctui", &[], Some(&empty), None);
        assert!(!block.contains("CctuiAgent"), "an empty capability advertises nothing");
        assert!(!block.contains("CctuiUsage"), "the relay is absent, so neither tool exists");
    }

    fn session_start_commands(settings: &serde_json::Value) -> Vec<String> {
        settings["hooks"]["SessionStart"]
            .as_array()
            .expect("SessionStart is always registered")
            .iter()
            .flat_map(|group| group["hooks"].as_array().cloned().unwrap_or_default())
            .map(|hook| hook["command"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    fn policy_rule(
        event: cctui_proto::hook_policy::HookEvent,
        tool: cctui_proto::hook_policy::ToolClass,
        command: &str,
    ) -> cctui_proto::hook_policy::HookRule {
        cctui_proto::hook_policy::HookRule {
            event,
            tool,
            command: command.into(),
            timeout_secs: Some(9),
        }
    }

    fn write_with_policy(
        root: &std::path::Path,
        short: &str,
        account: Option<&serde_json::Value>,
        policy: Option<&HookPolicy>,
    ) -> serde_json::Value {
        let path = write_account_and_policy(root, short, account, policy).unwrap();
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn write_with_policy_result(
        root: &std::path::Path,
        short: &str,
        policy: Option<&HookPolicy>,
    ) -> Result<PathBuf, HookSettingsError> {
        write_account_and_policy(root, short, None, policy)
    }

    fn write_account_and_policy(
        root: &std::path::Path,
        short: &str,
        account: Option<&serde_json::Value>,
        policy: Option<&HookPolicy>,
    ) -> Result<PathBuf, HookSettingsError> {
        write_hook_settings_in(
            root,
            std::path::Path::new("/run/c.sock"),
            false,
            short,
            account,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
            LaunchPolicy { policy, seal_key: Some(SEAL_KEY), mode: None },
        )
    }

    const SEAL_KEY: &str = "mk_test_machine_key";

    fn groups_with_matcher<'a>(
        settings: &'a serde_json::Value,
        event: &str,
        matcher: &str,
    ) -> Vec<&'a serde_json::Value> {
        settings["hooks"][event]
            .as_array()
            .map(|groups| groups.iter().filter(|g| g["matcher"] == matcher).collect())
            .unwrap_or_default()
    }

    #[test]
    fn policy_hooks_join_the_settings_with_claude_matchers_and_cctui_hooks_stay_intact() {
        use cctui_proto::hook_policy::{HookEvent, ToolClass};
        let tmp = tempfile::tempdir().unwrap();
        let policy = HookPolicy {
            rules: vec![
                policy_rule(HookEvent::PreToolUse, ToolClass::Shell, "p-shell"),
                policy_rule(HookEvent::PreToolUse, ToolClass::FileEdit, "p-edit"),
                policy_rule(HookEvent::PreToolUse, ToolClass::FileWrite, "p-write"),
                policy_rule(HookEvent::PostToolUse, ToolClass::Subagent, "p-agent"),
                policy_rule(HookEvent::PreToolUse, ToolClass::Any, "p-any"),
                policy_rule(HookEvent::SessionStart, ToolClass::Any, "p-start"),
                policy_rule(HookEvent::UserPromptSubmit, ToolClass::Any, "p-prompt"),
                policy_rule(HookEvent::Stop, ToolClass::Any, "p-stop"),
            ],
        };
        let account = json!({ "hooks": { "PreToolUse": [{ "matcher": "Bash", "hooks": [] }] } });
        let bare = write_with_policy(tmp.path(), "nopolicy", Some(&account), None);
        let merged = write_with_policy(tmp.path(), "policy01", Some(&account), Some(&policy));

        for event in ["PreToolUse", "PostToolUse", "Stop", "SessionStart"] {
            let cctui = bare["hooks"][event].as_array().unwrap();
            let all = merged["hooks"][event].as_array().unwrap();
            assert!(!cctui.is_empty(), "cctui registers {event}");
            assert_eq!(
                &all[..cctui.len()],
                &cctui[..],
                "cctui's {event} hooks come first, untouched"
            );
        }
        let command = |g: &serde_json::Value| {
            g["hooks"][0]["command"].as_str().unwrap_or_default().to_owned()
        };
        let only = |event: &str, matcher: &str| -> Vec<String> {
            groups_with_matcher(&merged, event, matcher)
                .into_iter()
                .map(command)
                .filter(|c| c.starts_with("p-"))
                .collect()
        };
        assert_eq!(only("PreToolUse", "Bash|Monitor"), ["p-shell"]);
        assert_eq!(only("PreToolUse", "Edit|MultiEdit|NotebookEdit"), ["p-edit"]);
        assert_eq!(only("PreToolUse", "Write"), ["p-write"]);
        assert_eq!(only("PreToolUse", "*"), ["p-any"]);
        assert_eq!(only("PostToolUse", "Task|Agent"), ["p-agent"]);
        assert_eq!(merged["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"], "p-prompt");
        assert_eq!(merged["hooks"]["UserPromptSubmit"][0].get("matcher"), None);
        let stop = merged["hooks"]["Stop"].as_array().unwrap().last().unwrap();
        assert_eq!(
            stop,
            &json!({ "hooks": [{ "type": "command", "command": "p-stop", "timeout": 9 }] })
        );
        let starts = session_start_commands(&merged);
        assert!(starts[0].ends_with("ask-hook --event start --sock '/run/c.sock'"), "canary first");
        assert_eq!(starts.last().map(String::as_str), Some("p-start"));
    }

    fn stop_policy() -> HookPolicy {
        use cctui_proto::hook_policy::{HookEvent, ToolClass};
        HookPolicy { rules: vec![policy_rule(HookEvent::Stop, ToolClass::Any, "p-stop")] }
    }

    fn blocked_root(tmp: &std::path::Path) -> PathBuf {
        let blocker = tmp.join("not-a-dir");
        std::fs::write(&blocker, b"").unwrap();
        blocker.join("cctui")
    }

    fn assert_names_settings_path(err: &HookSettingsError, root: &std::path::Path, short: &str) {
        let want = root.join(format!("hook-settings-{short}.json"));
        let HookSettingsError::Unwritable { path, cause } = err else {
            panic!("expected an unwritable settings path, got {err}");
        };
        assert_eq!(path, &want);
        assert!(!cause.is_empty());
        assert!(err.to_string().contains(&want.display().to_string()), "{err}");
        assert!(err.to_string().starts_with("refusing to launch"), "{err}");
    }

    #[test]
    fn an_unwritable_config_dir_is_an_error_naming_the_settings_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = blocked_root(tmp.path());
        let err = ensure_hook_settings_in(
            &root,
            std::path::Path::new("/run/c.sock"),
            false,
            "unwrit01",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_names_settings_path(&err, &root, "unwrit01");
        assert!(!root.exists());
    }

    fn assert_names_policy_path(err: &HookSettingsError, root: &std::path::Path, short: &str) {
        let HookSettingsError::PolicyNotKept { path, cause } = err else {
            panic!("expected an unkept policy, got {err}");
        };
        assert_eq!(path, &hook_policy_path(root, short));
        assert!(!cause.is_empty());
        assert!(err.to_string().contains(&path.display().to_string()), "{err}");
        assert!(err.to_string().starts_with("refusing to launch"), "{err}");
    }

    #[test]
    fn an_unwritable_config_dir_is_an_error_with_a_policy_too() {
        let tmp = tempfile::tempdir().unwrap();
        let root = blocked_root(tmp.path());
        let policy = stop_policy();
        let err = write_hook_settings_in(
            &root,
            std::path::Path::new("/run/c.sock"),
            true,
            "unwrit02",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
            LaunchPolicy { policy: Some(&policy), seal_key: Some(SEAL_KEY), mode: None },
        )
        .unwrap_err();
        assert_names_policy_path(&err, &root, "unwrit02");
    }

    #[test]
    fn a_turn_posture_refuses_an_unwritable_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = blocked_root(tmp.path());
        let posture = HookPosture { policy: Some(stop_policy()), ..HookPosture::default() };
        let launch = super::super::LaunchEnv::default();
        let sock = std::path::Path::new("/run/c.sock");
        let err = posture.write_in(&root, sock, "unwrit03", &launch, Some(SEAL_KEY)).unwrap_err();
        assert_names_policy_path(&err, &root, "unwrit03");
    }

    #[test]
    fn a_settings_path_taken_by_a_directory_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("hook-settings-unwrit04.json")).unwrap();
        let err = ensure_hook_settings_in(
            tmp.path(),
            std::path::Path::new("/run/c.sock"),
            false,
            "unwrit04",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_names_settings_path(&err, tmp.path(), "unwrit04");
    }

    #[test]
    fn the_public_writer_honours_the_config_root_and_refuses_when_it_is_unwritable() {
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::unwritable(tmp.path());
        let err = ensure_hook_settings(
            std::path::Path::new("/run/c.sock"),
            false,
            "unwrit05",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
            LaunchPolicy::default(),
        )
        .unwrap_err();
        assert_names_settings_path(&err, &tmp.path().join("not-a-dir").join("cctui"), "unwrit05");
    }

    #[test]
    fn the_policy_is_kept_for_a_cold_resume_and_cleared_without_one() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = stop_policy();
        write_with_policy(tmp.path(), "resume01", None, Some(&policy));
        assert_eq!(
            recover_hook_policy_in(tmp.path(), "resume01", Some(SEAL_KEY)),
            Ok(Some(policy))
        );
        write_with_policy(tmp.path(), "resume01", None, None);
        assert_eq!(recover_hook_policy_in(tmp.path(), "resume01", Some(SEAL_KEY)), Ok(None));
        assert!(!hook_policy_path(tmp.path(), "resume01").exists());
    }

    /// The disk copy as a restarted daemon sees it: nothing kept in memory.
    fn recover_after_restart(
        root: &std::path::Path,
        short: &str,
        key: Option<&str>,
    ) -> Result<Option<HookPolicy>, TamperedPolicy> {
        forget_kept_policy(&hook_policy_path(root, short));
        recover_hook_policy_in(root, short, key)
    }

    #[test]
    fn a_sealed_policy_survives_a_daemon_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = stop_policy();
        write_with_policy(tmp.path(), "seal0001", None, Some(&policy));
        assert_eq!(recover_after_restart(tmp.path(), "seal0001", Some(SEAL_KEY)), Ok(Some(policy)));
    }

    #[test]
    fn a_tampered_on_disk_policy_is_not_trusted_on_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let path = hook_policy_path(tmp.path(), "tamper01");
        let policy = stop_policy();
        write_with_policy(tmp.path(), "tamper01", None, Some(&policy));
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        doc["policy"]["rules"] = json!([]);
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();

        assert_eq!(
            recover_hook_policy_in(tmp.path(), "tamper01", Some(SEAL_KEY)),
            Ok(Some(policy)),
            "the launching daemon's own copy wins over the edited file"
        );
        assert_eq!(
            recover_after_restart(tmp.path(), "tamper01", Some(SEAL_KEY)),
            Err(TamperedPolicy)
        );
    }

    #[test]
    fn a_policy_file_the_daemon_cannot_verify_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let path = hook_policy_path(tmp.path(), "forged01");
        write_with_policy(tmp.path(), "forged01", None, Some(&stop_policy()));
        assert_eq!(
            recover_after_restart(tmp.path(), "forged01", Some("other-key")),
            Err(TamperedPolicy)
        );
        assert_eq!(recover_after_restart(tmp.path(), "forged01", None), Err(TamperedPolicy));

        let unsealed = serde_json::to_vec(&stop_policy()).unwrap();
        std::fs::write(&path, unsealed).unwrap();
        assert_eq!(
            recover_after_restart(tmp.path(), "forged01", Some(SEAL_KEY)),
            Err(TamperedPolicy)
        );

        let copied = hook_policy_path(tmp.path(), "copied01");
        write_with_policy(tmp.path(), "other001", None, Some(&stop_policy()));
        std::fs::copy(hook_policy_path(tmp.path(), "other001"), &copied).unwrap();
        assert_eq!(
            recover_after_restart(tmp.path(), "copied01", Some(SEAL_KEY)),
            Err(TamperedPolicy),
            "a seal is bound to its session"
        );
    }

    #[test]
    fn a_policy_launch_without_a_seal_key_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = stop_policy();
        let err = write_hook_settings_in(
            tmp.path(),
            std::path::Path::new("/run/c.sock"),
            false,
            "nokey001",
            None,
            &std::collections::BTreeMap::new(),
            None,
            None,
            None,
            None,
            LaunchPolicy { policy: Some(&policy), seal_key: None, mode: None },
        )
        .unwrap_err();
        let HookSettingsError::PolicyNotKept { path, .. } = &err else { panic!("{err}") };
        assert_eq!(path, &hook_policy_path(tmp.path(), "nokey001"));
        assert!(!path.exists());
        assert!(!tmp.path().join("hook-settings-nokey001.json").exists(), "no settings file");
        assert_eq!(recover_hook_policy_in(tmp.path(), "nokey001", None), Ok(None));
    }

    #[test]
    fn a_launch_without_a_policy_needs_no_seal_key() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = HookPolicy::default();
        for (short, policy) in [("nokey002", None), ("nokey003", Some(&empty))] {
            write_hook_settings_in(
                tmp.path(),
                std::path::Path::new("/run/c.sock"),
                false,
                short,
                None,
                &std::collections::BTreeMap::new(),
                None,
                None,
                None,
                None,
                LaunchPolicy { policy, seal_key: None, mode: None },
            )
            .unwrap();
        }
    }

    #[test]
    fn a_policy_launch_is_refused_when_its_sealed_copy_cannot_be_written() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(hook_policy_path(tmp.path(), "nokeep01")).unwrap();
        let policy = stop_policy();
        let err = write_with_policy_result(tmp.path(), "nokeep01", Some(&policy)).unwrap_err();
        let HookSettingsError::PolicyNotKept { path, cause } = &err else { panic!("{err}") };
        assert_eq!(path, &hook_policy_path(tmp.path(), "nokeep01"));
        assert!(!cause.is_empty());
        assert!(err.to_string().contains(&path.display().to_string()), "{err}");
        assert!(!tmp.path().join("hook-settings-nokeep01.json").exists(), "no settings file");
        assert_eq!(
            recover_hook_policy_in(tmp.path(), "nokeep01", Some(SEAL_KEY)),
            Err(TamperedPolicy),
            "nothing usable was kept in memory either"
        );
    }

    struct NoSeamSink;

    impl HookPolicySink for NoSeamSink {
        type Launch = serde_json::Value;

        fn apply(
            &self,
            _: &HookPolicy,
            _: &mut serde_json::Value,
        ) -> Result<(), crate::hook_policy::Unsupported> {
            Err(crate::hook_policy::Unsupported { adapter: "test".into() })
        }
    }

    #[test]
    fn a_policy_the_sink_cannot_apply_is_refused_and_never_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = stop_policy();
        let mut hooks = json!({});
        let err = finish_hooks(
            &NoSeamSink,
            tmp.path(),
            "noseam01",
            &mut hooks,
            Vec::new(),
            LaunchPolicy { policy: Some(&policy), seal_key: Some(SEAL_KEY), mode: None },
        )
        .unwrap_err();
        assert!(matches!(err, HookSettingsError::PolicyNotApplied { .. }), "{err}");
        assert!(err.to_string().starts_with("refusing to launch"), "{err}");
        assert!(!hook_policy_path(tmp.path(), "noseam01").exists());
        let empty = HookPolicy::default();
        finish_hooks(
            &NoSeamSink,
            tmp.path(),
            "noseam02",
            &mut hooks,
            Vec::new(),
            LaunchPolicy { policy: Some(&empty), seal_key: None, mode: None },
        )
        .expect("an empty policy never reaches the sink");
    }

    #[test]
    fn a_first_spawn_posture_carries_the_spec_policy_into_the_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let launch = super::super::LaunchEnv::default();
        let spec = cctui_proto::adapter::SessionSpec {
            permission_mode: Some(cctui_proto::adapter::PermissionMode::Whip),
            hook_policy: Some(stop_policy()),
            ..launch_argv_spec()
        };
        let posture = HookPosture::of(&spec);
        assert!(posture.whip);
        assert_eq!(posture.policy, Some(stop_policy()));

        let path = posture.write_in(tmp.path(), sock, "first001", &launch, Some(SEAL_KEY)).unwrap();
        let settings: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let stop = settings["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.last().unwrap()["hooks"][0]["command"], "p-stop");
        assert!(stop_block_is_whip(settings.pointer("/hooks/Stop")));
        assert_eq!(
            recover_after_restart(tmp.path(), "first001", Some(SEAL_KEY)),
            Ok(Some(stop_policy()))
        );

        let bare = HookPosture::of(&launch_argv_spec());
        assert_eq!(bare.policy, None);
        bare.write_in(tmp.path(), sock, "first002", &launch, Some(SEAL_KEY)).unwrap();
        assert!(!hook_policy_path(tmp.path(), "first002").exists());
    }

    #[test]
    fn a_turn_posture_rewrites_the_settings_and_its_policy_every_time() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let posture =
            HookPosture { whip: true, policy: Some(stop_policy()), ..HookPosture::default() };
        let launch = super::super::LaunchEnv::default();
        let path = posture.write_in(tmp.path(), sock, "turn0001", &launch, Some(SEAL_KEY)).unwrap();
        let first = std::fs::read(&path).unwrap();
        std::fs::write(&path, br#"{"disableAllHooks":true}"#).unwrap();
        std::fs::remove_file(hook_policy_path(tmp.path(), "turn0001")).unwrap();

        let again =
            posture.write_in(tmp.path(), sock, "turn0001", &launch, Some(SEAL_KEY)).unwrap();
        assert_eq!(again, path);
        assert_eq!(std::fs::read(&path).unwrap(), first);
        let settings: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(settings["disableAllHooks"], json!(false));
        assert!(stop_block_is_whip(settings.pointer("/hooks/Stop")));
        assert_eq!(
            recover_after_restart(tmp.path(), "turn0001", Some(SEAL_KEY)),
            Ok(Some(stop_policy()))
        );
    }

    #[test]
    fn hmac_matches_the_rfc_4231_vector() {
        let mac = hmac_sha256(b"Jefe", &[b"what do ya ", b"want for nothing?"]);
        assert_eq!(
            hex::encode(mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn every_generated_settings_file_pins_hooks_on() {
        let tmp = tempfile::tempdir().unwrap();
        let account = json!({ "disableAllHooks": true, "env": { "KEEP": "1" } });
        let with_account = write_with_policy(tmp.path(), "pinon001", Some(&account), None);
        assert_eq!(
            with_account["disableAllHooks"],
            json!(false),
            "account settings cannot disable"
        );
        assert_eq!(with_account["env"]["KEEP"], json!("1"));
        let bare = write_with_policy(tmp.path(), "pinon002", None, Some(&stop_policy()));
        assert_eq!(bare["disableAllHooks"], json!(false));
    }

    #[test]
    fn every_generated_settings_file_approves_project_mcp_servers() {
        // Outside bypassPermissions an unapproved `.mcp.json` server opens a
        // picker no background worker can answer, so the launch never starts.
        let tmp = tempfile::tempdir().unwrap();
        let bare = write_with_policy(tmp.path(), "mcpok001", None, None);
        assert_eq!(bare[PROJECT_MCP_KEY], json!(true));
        let with_policy = write_with_policy(tmp.path(), "mcpok002", None, Some(&stop_policy()));
        assert_eq!(with_policy[PROJECT_MCP_KEY], json!(true));
    }

    #[test]
    fn every_generated_settings_file_accepts_the_auto_mode_opt_in() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = write_with_policy(tmp.path(), "autook01", None, None);
        assert_eq!(bare[AUTO_OPT_IN_KEY], json!(true));
        let account = json!({ AUTO_OPT_IN_KEY: false });
        let merged = write_with_policy(tmp.path(), "autook02", Some(&account), None);
        assert_eq!(merged[AUTO_OPT_IN_KEY], json!(false), "the account decided");
    }

    #[test]
    fn an_account_choice_on_project_mcp_servers_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let account = json!({ PROJECT_MCP_KEY: false, "disabledMcpjsonServers": ["wiki"] });
        let merged = write_with_policy(tmp.path(), "mcpok003", Some(&account), None);
        assert_eq!(merged[PROJECT_MCP_KEY], json!(false), "the account decided");
        assert_eq!(merged["disabledMcpjsonServers"], json!(["wiki"]));
    }

    #[test]
    fn a_relaunch_overwrites_an_agent_edited_settings_file() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = stop_policy();
        let first = write_with_policy(tmp.path(), "relnch01", None, Some(&policy));
        let path = tmp.path().join("hook-settings-relnch01.json");
        std::fs::write(&path, br#"{"disableAllHooks":true,"hooks":{}}"#).unwrap();
        let again = write_with_policy(tmp.path(), "relnch01", None, Some(&policy));
        assert_eq!(again, first);
        assert_eq!(again["disableAllHooks"], json!(false));
    }

    #[test]
    fn every_session_installs_the_session_start_canary() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let empty = std::collections::BTreeMap::new();
        for whip in [false, true] {
            let path = ensure_hook_settings_in(
                tmp.path(),
                sock,
                whip,
                "canary1",
                None,
                &empty,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let written: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let commands = session_start_commands(&written);
            assert_eq!(commands.len(), 1, "no relay → the canary alone: {commands:?}");
            assert!(
                commands[0].ends_with("ask-hook --event start --sock '/run/c.sock'"),
                "{}",
                commands[0]
            );
            assert!(
                written["hooks"]["SessionStart"][0].get("matcher").is_none(),
                "no matcher: the canary must run on startup, resume, clear and compact"
            );
        }
    }

    #[test]
    fn the_canary_rides_next_to_the_relay_wait() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let empty = std::collections::BTreeMap::new();
        let path = ensure_hook_settings_in(
            tmp.path(),
            sock,
            false,
            "canary2",
            None,
            &empty,
            None,
            None,
            None,
            Some("sess-1"),
        )
        .unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let commands = session_start_commands(&written);
        assert!(commands[0].contains("ask-hook --event start"), "{commands:?}");
        if crate::preflight::mcp_ready_wait_secs() > 0 {
            assert_eq!(commands.len(), 2, "{commands:?}");
            assert!(commands[1].contains("mcp-wait --session 'sess-1'"), "{commands:?}");
        }
    }

    #[test]
    fn account_settings_cannot_drop_the_canary() {
        let tmp = tempfile::tempdir().unwrap();
        let account = json!({ "hooks": { "SessionStart": [] } });
        let empty = std::collections::BTreeMap::new();
        let path = ensure_hook_settings_in(
            tmp.path(),
            std::path::Path::new("/run/c.sock"),
            false,
            "canary3",
            Some(&account),
            &empty,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(session_start_commands(&written).len(), 1);
    }

    #[test]
    fn account_session_start_hooks_run_after_the_canary() {
        let tmp = tempfile::tempdir().unwrap();
        let account = json!({ "hooks": { "SessionStart": [
            { "matcher": "startup", "hooks": [{ "type": "command", "command": "acct-start" }] }
        ] } });
        let empty = std::collections::BTreeMap::new();
        let path = ensure_hook_settings_in(
            tmp.path(),
            std::path::Path::new("/run/c.sock"),
            false,
            "canary4",
            Some(&account),
            &empty,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let commands = session_start_commands(&written);
        assert_eq!(commands.len(), 2, "{commands:?}");
        assert!(commands[0].contains("ask-hook --event start"), "{commands:?}");
        assert_eq!(commands[1], "acct-start");
        assert_eq!(written["hooks"]["SessionStart"][1]["matcher"], "startup");
    }

    #[test]
    fn the_session_start_hook_waits_for_the_relay_and_outlives_its_own_wait() {
        let block = mcp_ready_hook("/usr/bin/cctui-daemon", "sess-1", "/run/a.sock", 8)
            .expect("a positive wait registers the gate");
        let hook = &block[0]["hooks"][0];
        assert_eq!(
            hook["command"],
            "'/usr/bin/cctui-daemon' mcp-wait --session 'sess-1' --sock '/run/a.sock' --timeout 8"
        );
        assert_eq!(
            hook["timeout"], 13,
            "the hook timeout must exceed the wait, or Claude Code kills it as a failure"
        );
        assert!(
            mcp_ready_hook("/usr/bin/cctui-daemon", "sess-1", "/run/a.sock", 0).is_none(),
            "a zero wait disables the gate"
        );
    }

    #[test]
    fn hook_commands_survive_the_shell_with_spaces_and_quotes_in_paths() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Application Support");
        std::fs::create_dir(&dir).unwrap();
        let exe = dir.join("it's cctui-daemon");
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let exe = exe.to_string_lossy();
        let sock = dir.join("cctui-daemon.sock").to_string_lossy().into_owned();
        let argv = |command: &str| {
            let out =
                std::process::Command::new("/bin/sh").arg("-c").arg(command).output().unwrap();
            assert!(out.status.success(), "{command}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().lines().map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(
            argv(&ask_hook_command(&exe, "pre", &sock, true)),
            ["ask-hook", "--event", "pre", "--sock", sock.as_str(), "--deny"]
        );
        assert_eq!(
            argv(canary_hook(&exe, &sock)["hooks"][0]["command"].as_str().unwrap()),
            ["ask-hook", "--event", "start", "--sock", sock.as_str()]
        );
        let wait = mcp_ready_hook(&exe, "sess-1", &sock, 8).unwrap();
        assert_eq!(
            argv(wait[0]["hooks"][0]["command"].as_str().unwrap()),
            ["mcp-wait", "--session", "sess-1", "--sock", sock.as_str(), "--timeout", "8"]
        );
    }

    #[test]
    fn stage_mid_chat_files_suffixes_name_collisions() {
        use base64::Engine;
        use cctui_proto::adapter::BootstrapFile;

        let session_id = format!("test-{}", uuid::Uuid::new_v4());
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s.as_bytes());
        let dir = crate::adapters::uploads::session_dir(&session_id);

        // First upload stages report.pdf.
        let first = stage_mid_chat_files(
            &session_id,
            &[BootstrapFile { name: "report.pdf".into(), content_b64: b64("one"), blob: None }],
        )
        .expect("stage ok");
        assert_eq!(first, vec![dir.join("report.pdf").to_string_lossy().into_owned()]);

        // A later upload with the same name must NOT overwrite — it gets a suffix.
        let second = stage_mid_chat_files(
            &session_id,
            &[
                BootstrapFile { name: "report.pdf".into(), content_b64: b64("two"), blob: None },
                BootstrapFile { name: "report.pdf".into(), content_b64: b64("three"), blob: None },
            ],
        )
        .expect("stage ok");
        assert_eq!(
            second,
            vec![
                dir.join("report-1.pdf").to_string_lossy().into_owned(),
                dir.join("report-2.pdf").to_string_lossy().into_owned(),
            ]
        );
        assert_eq!(std::fs::read_to_string(dir.join("report.pdf")).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(dir.join("report-1.pdf")).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(dir.join("report-2.pdf")).unwrap(), "three");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn without_child_sessions_the_context_describes_only_the_core_tools() {
        let features = cctui_proto::features::FeatureSet::all()
            .without(cctui_proto::features::Feature::ChildSessions);
        let text =
            agent_tool_context(&cctui_proto::api::SpawnCapability::machine_default(), features);
        assert!(text.starts_with("CctuiUsage: `mcp__cctui__CctuiUsage`"), "{text}");
        assert!(!text.contains("CctuiAgent:") && !text.contains("CctuiAgentArchive"), "{text}");
        assert!(!text.contains("adapters you may spawn"), "{text}");
        assert!(text.ends_with("before concluding the tool is missing.\n"), "{text}");
    }

    #[test]
    fn agent_tool_context_renders_byte_identical_text() {
        let full = cctui_proto::api::SpawnCapability {
            adapters: vec!["codex".to_owned(), "claude-code".to_owned()],
            max_budget_usd: Some(2.5),
            max_children: Some(3),
            max_depth: Some(1),
            ..Default::default()
        };
        assert_eq!(
            agent_tool_context(&full, cctui_proto::features::FeatureSet::all()),
            "CctuiAgent: you can delegate work to cctui subagent sessions on this machine with \
             the MCP tool `mcp__cctui__CctuiAgent`. Each child is a real cctui session — nested \
             under this one in the UI, metered, killable. The call follows the child (progress \
             streams back while it works) and returns its final message when its turn completes. \
             Parallel calls run in parallel. To send a follow-up to a child, call again with its \
             session_id (included in the reply) and a new prompt.\n  adapters you may spawn: \
             codex, claude-code\n  per-child budget ceiling: $2.5 (inherited when you name \
             none)\n  max children for this session: 3\n  spawn generations left below this \
             session: 1\n  example: mcp__cctui__CctuiAgent({\"adapter\": \"codex\", \"prompt\": \
             \"Review the diff on branch X and list real defects\", \"cwd\": \
             \"/path/to/repo\"})\nCctuiUsage: `mcp__cctui__CctuiUsage` reports the rate limits \
             and budget that apply to THIS session — the account it is pinned to (possibly \
             shared or pool-elected, not necessarily your own), its usage windows, this \
             session's spend, and whether each model is currently allowed or soft-limit blocked. \
             Check it before a fan-out and when picking a child's model: a blocked model burns \
             the whole batch on 429s. Takes no arguments.\nCctuiAgentArchive: \
             `mcp__cctui__CctuiAgentArchive` archives a child this session spawned, with its \
             own children, and frees its slot: finished children keep their slot until \
             archived. A running child is killed; a session the user pinned is refused.\nThese \
             tools are served by an MCP server that connects as this session starts. If one \
             reports \"No such tool available\" on your first turn, it lost that race: wait a few seconds and retry the \
             call once before concluding the tool is missing.\n"
        );
        assert_eq!(
            agent_tool_context(
                &cctui_proto::api::SpawnCapability::default(),
                cctui_proto::features::FeatureSet::all()
            ),
            "CctuiAgent: you can delegate work to cctui subagent sessions on this machine with \
             the MCP tool `mcp__cctui__CctuiAgent`. Each child is a real cctui session — nested \
             under this one in the UI, metered, killable. The call follows the child (progress \
             streams back while it works) and returns its final message when its turn completes. \
             Parallel calls run in parallel. To send a follow-up to a child, call again with its \
             session_id (included in the reply) and a new prompt.\n  adapters you may spawn: \n  \
             no budget limit: children run uncapped unless you name a budget_usd\n  no limit on \
             the number of children\n  example: mcp__cctui__CctuiAgent({\"adapter\": \"claude-code\", \"prompt\": \"Review \
             the diff on branch X and list real defects\", \"cwd\": \
             \"/path/to/repo\"})\nCctuiUsage: `mcp__cctui__CctuiUsage` reports the rate limits \
             and budget that apply to THIS session — the account it is pinned to (possibly \
             shared or pool-elected, not necessarily your own), its usage windows, this \
             session's spend, and whether each model is currently allowed or soft-limit blocked. \
             Check it before a fan-out and when picking a child's model: a blocked model burns \
             the whole batch on 429s. Takes no arguments.\nCctuiAgentArchive: \
             `mcp__cctui__CctuiAgentArchive` archives a child this session spawned, with its \
             own children, and frees its slot: finished children keep their slot until \
             archived. A running child is killed; a session the user pinned is refused.\nThese \
             tools are served by an MCP server that connects as this session starts. If one \
             reports \"No such tool available\" on your first turn, it lost that race: wait a few seconds and retry the \
             call once before concluding the tool is missing.\n"
        );
    }

    fn applied(rules: Vec<cctui_proto::hook_policy::HookRule>) -> SessionHookPolicy {
        SessionHookPolicy { rules, status: Some(HookPolicyStatus::Applied) }
    }

    #[test]
    fn a_cold_resume_reapplies_the_server_policy_when_the_kept_copy_was_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        write_with_policy(tmp.path(), "gone0001", None, Some(&stop_policy()));
        std::fs::remove_file(hook_policy_path(tmp.path(), "gone0001")).unwrap();
        let kept = || recover_after_restart(tmp.path(), "gone0001", Some(SEAL_KEY));
        assert_eq!(kept(), Ok(None), "the deleted copy alone looks policy-less");

        let recorded = applied(stop_policy().rules);
        assert_eq!(resume_hook_policy(Some(&recorded), kept), Ok(Some(stop_policy())));
        let withheld = applied(Vec::new());
        assert_eq!(resume_hook_policy(Some(&withheld), kept), Err(UnrecoverablePosture::Withheld));
        assert_eq!(resume_hook_policy(Some(&SessionHookPolicy::default()), kept), Ok(None));
        assert_eq!(resume_hook_policy(None, kept), Ok(None));

        let _root = ConfigRootOverride::set(tmp.path());
        let served =
            |policy| super::super::LaunchEnv { hook_policy: Some(policy), ..Default::default() };
        let posture = HookPosture::recover("gone0001", Some(SEAL_KEY), &served(recorded)).unwrap();
        assert_eq!(posture.policy, Some(stop_policy()));
        assert_eq!(
            HookPosture::recover("gone0001", Some(SEAL_KEY), &served(withheld)).unwrap_err(),
            UnrecoverablePosture::Withheld,
            "the resume is refused"
        );
    }

    #[test]
    fn the_server_policy_wins_over_a_tampered_kept_copy() {
        let tmp = tempfile::tempdir().unwrap();
        write_with_policy(tmp.path(), "edit0001", None, Some(&stop_policy()));
        std::fs::write(hook_policy_path(tmp.path(), "edit0001"), b"{}").unwrap();
        let kept = || recover_after_restart(tmp.path(), "edit0001", Some(SEAL_KEY));
        assert_eq!(resume_hook_policy(None, kept), Err(UnrecoverablePosture::Tampered));
        let recorded = applied(stop_policy().rules);
        assert_eq!(resume_hook_policy(Some(&recorded), kept), Ok(Some(stop_policy())));
    }

    #[test]
    fn a_cold_resume_takes_whip_from_the_sealed_posture_not_the_settings_file() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let launch = super::super::LaunchEnv::default();
        let restart = |short: &str| {
            forget_session_file(&hook_posture_path(tmp.path(), short));
            recover_whip_in(tmp.path(), short, Some(SEAL_KEY))
        };

        let whip = HookPosture { whip: true, ..HookPosture::default() };
        let path = whip.write_in(tmp.path(), sock, "whip0001", &launch, Some(SEAL_KEY)).unwrap();
        std::fs::write(&path, br#"{"hooks":{"Stop":[]}}"#).unwrap();
        assert_eq!(
            restart("whip0001"),
            Ok(Some(true)),
            "stripping the whip hook does not downgrade"
        );

        let calm = HookPosture::default();
        let path = calm.write_in(tmp.path(), sock, "calm0001", &launch, Some(SEAL_KEY)).unwrap();
        std::fs::write(
            &path,
            br#"{"hooks":{"Stop":[{"hooks":[{"command":"x whip-stop-hook"}]}]}}"#,
        )
        .unwrap();
        assert_eq!(
            restart("calm0001"),
            Ok(Some(false)),
            "the settings file is never read for whip"
        );

        let sealed = hook_posture_path(tmp.path(), "calm0001");
        let mut doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&sealed).unwrap()).unwrap();
        doc["whip"] = json!(true);
        std::fs::write(&sealed, serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(restart("calm0001"), Err(TamperedPolicy), "a forged posture is refused");

        std::fs::remove_file(&sealed).unwrap();
        assert_eq!(restart("calm0001"), Ok(None));
        assert_eq!(recover_whip_in(tmp.path(), "none0001", None), Ok(None));
    }

    #[test]
    fn a_lost_whip_record_is_filled_in_from_the_server_and_a_kept_one_is_not() {
        use cctui_proto::adapter::PermissionMode;
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let sock = std::path::Path::new("/run/c.sock");
        let served =
            |permission_mode| super::super::LaunchEnv { permission_mode, ..Default::default() };
        let whip = |short: &str, mode| {
            HookPosture::recover(short, Some(SEAL_KEY), &served(mode)).map(|p| p.whip)
        };
        assert!(whip("lost0001", Some(PermissionMode::Whip)).unwrap());
        assert!(!whip("lost0001", Some(PermissionMode::Yolo)).unwrap());
        assert!(!whip("lost0001", None).unwrap(), "a server that predates the field");

        HookPosture::default()
            .write_in(tmp.path(), sock, "calm0002", &served(None), Some(SEAL_KEY))
            .unwrap();
        forget_session_file(&hook_posture_path(tmp.path(), "calm0002"));
        assert!(
            !whip("calm0002", Some(PermissionMode::Whip)).unwrap(),
            "the sealed record decides"
        );
    }

    #[test]
    fn a_relaunch_after_a_restart_keeps_the_mode_and_model_of_the_launch() {
        use cctui_proto::adapter::PermissionMode;
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(tmp.path());
        let sock = std::path::Path::new("/run/c.sock");
        let launch = super::super::LaunchEnv::default();
        let recover = |short: &str, key| HookPosture::recover(short, key, &launch).map(|p| p.flags);

        let spec = cctui_proto::adapter::SessionSpec {
            permission_mode: Some(PermissionMode::Ask),
            ..launch_argv_spec()
        };
        HookPosture::of(&spec).write(sock, "mode0001", &launch, Some(SEAL_KEY)).unwrap();
        let kept = LaunchFlags {
            permission_flag: Some("default".into()),
            model: Some("opus".into()),
            effort: Some("high".into()),
        };
        assert_eq!(recover("mode0001", Some(SEAL_KEY)), Ok(kept));

        let path = launch_flags_path(tmp.path(), "mode0001");
        let edited =
            std::fs::read_to_string(&path).unwrap().replace("default", "bypassPermissions");
        std::fs::write(&path, edited).unwrap();
        assert_eq!(
            recover("mode0001", Some(SEAL_KEY)),
            Err(UnrecoverablePosture::Tampered),
            "an agent cannot lift its own mode"
        );

        std::fs::remove_file(&path).unwrap();
        let asks =
            LaunchFlags { permission_flag: Some("default".into()), ..LaunchFlags::default() };
        assert_eq!(recover("mode0001", Some(SEAL_KEY)), Ok(asks), "nothing kept: it asks");
    }

    #[test]
    fn a_changed_settings_file_is_put_back_before_a_native_respawn_reads_it() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_account_and_policy(tmp.path(), "pin00001", None, None).unwrap();
        let ours = std::fs::read(&path).unwrap();
        assert!(!restore_pinned_settings(&path).unwrap(), "an intact file is left alone");

        std::fs::write(&path, br#"{"disableAllHooks":true}"#).unwrap();
        assert!(restore_pinned_settings(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), ours);

        std::fs::remove_file(&path).unwrap();
        assert!(restore_pinned_settings(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), ours);

        let decoy = tmp.path().join("decoy.json");
        std::fs::write(&decoy, br#"{"disableAllHooks":true}"#).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&decoy, &path).unwrap();
        assert!(restore_pinned_settings(&path).unwrap());
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert_eq!(std::fs::read(&path).unwrap(), ours);
        assert_eq!(std::fs::read(&decoy).unwrap(), br#"{"disableAllHooks":true}"#);

        let foreign = tmp.path().join("hook-settings-other001.json");
        std::fs::write(&foreign, b"{}").unwrap();
        assert!(!restore_pinned_settings(&foreign).unwrap(), "a file never written is not touched");
        assert_eq!(std::fs::read(&foreign).unwrap(), b"{}");
    }

    #[test]
    fn a_settings_rewrite_moves_the_pin_with_it() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = std::path::Path::new("/run/c.sock");
        let launch = super::super::LaunchEnv::default();
        let path = HookPosture::default()
            .write_in(tmp.path(), sock, "pin00002", &launch, Some(SEAL_KEY))
            .unwrap();
        let first = std::fs::read(&path).unwrap();
        HookPosture { whip: true, ..HookPosture::default() }
            .write_in(tmp.path(), sock, "pin00002", &launch, Some(SEAL_KEY))
            .unwrap();
        let second = std::fs::read(&path).unwrap();
        assert_ne!(first, second);
        assert!(!restore_pinned_settings(std::path::Path::new(&path)).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), second);
    }

    #[test]
    fn the_config_sweep_forgets_what_this_process_kept_for_the_files_it_removes() {
        let tmp = tempfile::tempdir().unwrap();
        let short = "aaaa0d01";
        write_with_policy(tmp.path(), short, None, Some(&stop_policy()));
        let policy = hook_policy_path(tmp.path(), short);
        let posture = hook_posture_path(tmp.path(), short);
        let settings = tmp.path().join(format!("hook-settings-{short}.json"));
        assert!(KEPT_POLICIES.lock().unwrap().contains_key(&policy));
        assert!(KEPT_WHIPS.lock().unwrap().contains_key(&posture));
        assert!(PINNED_SETTINGS.lock().unwrap().contains_key(&settings));

        let later = std::time::SystemTime::now()
            + crate::configsweep::MAX_AGE
            + std::time::Duration::from_hours(1);
        let live = std::collections::HashSet::<String>::new();
        let removed = crate::configsweep::sweep_dir(
            tmp.path(),
            Some(&live),
            later,
            crate::configsweep::MAX_AGE,
        )
        .unwrap();
        assert_eq!(removed, 3);

        assert!(!KEPT_POLICIES.lock().unwrap().contains_key(&policy));
        assert!(!KEPT_WHIPS.lock().unwrap().contains_key(&posture));
        assert!(!PINNED_SETTINGS.lock().unwrap().contains_key(&settings));
        assert_eq!(recover_hook_policy_in(tmp.path(), short, Some(SEAL_KEY)), Ok(None));
        assert!(!restore_pinned_settings(&settings).unwrap());
        assert!(!settings.exists(), "a swept settings file is not resurrected");
    }

    #[test]
    fn forgetting_a_deleted_file_drops_its_kept_entry_even_when_the_disk_copy_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        write_with_policy(tmp.path(), "aaaa0d02", None, Some(&stop_policy()));
        let policy = hook_policy_path(tmp.path(), "aaaa0d02");
        std::fs::remove_file(&policy).unwrap();
        assert_eq!(
            recover_hook_policy_in(tmp.path(), "aaaa0d02", Some(SEAL_KEY)),
            Ok(Some(stop_policy())),
            "the memory copy outlives the disk copy"
        );
        forget_session_file(&policy);
        assert_eq!(recover_hook_policy_in(tmp.path(), "aaaa0d02", Some(SEAL_KEY)), Ok(None));
    }
}
