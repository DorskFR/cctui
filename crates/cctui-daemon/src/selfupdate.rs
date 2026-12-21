//! Self-update routed through the cctui-server, the single channel for daemon
//! distribution.
//!
//! `cctui-daemon update` runs once; `cctui-daemon run` also calls
//! [`check_and_apply`] every [`poll_interval`] unless `--no-auto-update` or
//! `CCTUI_DAEMON_AUTOUPDATE=0`. Each check fetches the daemon manifest, decides
//! with [`cctui_proto::release_sig::update_decision`] (stable never takes a
//! beta; downgrades need `CCTUI_DAEMON_ALLOW_DOWNGRADE=1`), verifies the
//! asset's SHA256 and minisign signature, renames it into place, checks
//! `--version`, then re-execs.
//!
//! The machine key is only ever sent to the server's own origin.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use cctui_proto::release_sig::{Channel, UpdateDecision};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::counters::{BandwidthCounters, Subsystem};

mod retry;

/// Default auto-update poll cadence. Kept short so a pushed release reaches
/// daemons within minutes; override with `CCTUI_DAEMON_AUTOUPDATE_INTERVAL_SECS`.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_mins(5);

/// Minimum honoured interval — guards against a typo'd env hammering the server.
const MIN_POLL_INTERVAL_SECS: u64 = 30;

static REEXEC_PREP: std::sync::LazyLock<CancellationToken> =
    std::sync::LazyLock::new(CancellationToken::new);

/// Cancelled right before the auto-update re-exec.
///
/// Adapters with stateful children (codex app-servers) subscribe to hibernate
/// them gracefully — execve would otherwise kill them mid-write via CLOEXEC
/// stdin EOF with no teardown at all.
#[must_use]
pub fn reexec_prep() -> CancellationToken {
    REEXEC_PREP.clone()
}

/// How long adapters get between [`reexec_prep`] firing and the execve.
const REEXEC_GRACE: Duration = Duration::from_secs(3);

/// Longest an applied update waits for in-flight turns before re-execing anyway.
const BUSY_DEFER_CAP: Duration = Duration::from_mins(30);

static BUSY_TURNS: AtomicUsize = AtomicUsize::new(0);

/// Held while an adapter's child is mid-turn; the auto-update re-exec, which
/// would kill that child, waits for every guard to drop.
#[derive(Debug)]
pub struct BusyTurn(());

impl BusyTurn {
    #[must_use]
    pub fn hold() -> Self {
        BUSY_TURNS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for BusyTurn {
    fn drop(&mut self) {
        BUSY_TURNS.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn wait_until_idle(busy: &AtomicUsize, cap: Duration) {
    let deadline = tokio::time::Instant::now() + cap;
    while busy.load(Ordering::SeqCst) > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Resolve the auto-update poll interval, honouring
/// `CCTUI_DAEMON_AUTOUPDATE_INTERVAL_SECS` (seconds, floored at
/// [`MIN_POLL_INTERVAL_SECS`]). Falls back to [`DEFAULT_POLL_INTERVAL`].
#[must_use]
pub fn poll_interval() -> Duration {
    match std::env::var("CCTUI_DAEMON_AUTOUPDATE_INTERVAL_SECS").ok().and_then(|s| s.parse().ok()) {
        Some(secs) if secs >= MIN_POLL_INTERVAL_SECS => Duration::from_secs(secs),
        _ => DEFAULT_POLL_INTERVAL,
    }
}

/// `--version` text: the version plus its channel, e.g. `0.21.0-beta.1 (beta)`.
/// Keeps the bare version as its own word for the post-swap health check.
#[must_use]
pub fn version_display() -> &'static str {
    static DISPLAY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let version = env!("CARGO_PKG_VERSION");
        format!("{version} ({})", Channel::of_version(version))
    });
    DISPLAY.as_str()
}

/// Release-asset basename for this build target, e.g.
/// `cctui-daemon-linux-amd64`. Used for the `SHA256SUMS` lookup (keyed by
/// filename). Empty when no pre-built asset exists for the target.
const fn asset_basename() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "cctui-daemon-linux-amd64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "cctui-daemon-linux-arm64"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "cctui-daemon-darwin-arm64"
    } else {
        // No matching pre-built asset; the update path becomes a no-op.
        ""
    }
}

/// The manifest/proxy `{target}` segment for this build target, e.g.
/// `linux-amd64`. Empty when unsupported.
const fn target_name() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-amd64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "darwin-arm64"
    } else {
        ""
    }
}

/// Server response from `GET /api/v1/manifest/daemon`.
///
/// Shared with the remote-enroll flow, which fetches the manifest
/// with the operator's user token instead of a machine key.
#[derive(Debug, Deserialize)]
pub struct DaemonManifest {
    pub version: String,
    pub assets: Vec<DaemonAsset>,
}

#[derive(Debug, Deserialize)]
pub struct DaemonAsset {
    pub target: String,
    pub url: String,
    #[serde(default)]
    pub sig_url: Option<String>,
}

impl DaemonAsset {
    #[must_use]
    pub fn signature_url(&self) -> String {
        self.sig_url
            .clone()
            .unwrap_or_else(|| format!("{}{}", self.url, cctui_proto::release_sig::SIG_SUFFIX))
    }
}

/// The channel rides as a query parameter: servers without channels ignore it,
/// and a beta server offers nothing to a caller that does not ask for beta.
fn manifest_url(server_url: &str, channel: Channel) -> String {
    format!("{}/api/v1/manifest/daemon?channel={channel}", server_url.trim_end_matches('/'))
}

#[must_use]
pub fn sha256sums_url(server_url: &str) -> String {
    format!("{}/api/v1/daemon/binary/SHA256SUMS", server_url.trim_end_matches('/'))
}

/// Binary (and, with `.minisig` appended, signature) URL on the configured
/// server; the manifest's own host is ignored so a daemon reaching the server
/// by another name still authenticates.
#[must_use]
pub fn binary_url(server_url: &str, target: &str) -> String {
    format!("{}/api/v1/daemon/binary/{target}", server_url.trim_end_matches('/'))
}

/// A stalled read past this fails the request; a slow download that keeps
/// making progress is not cut short.
const READ_TIMEOUT: Duration = Duration::from_mins(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound on any single download: the daemon binary is tens of MB.
const MAX_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;

pub fn client() -> Result<reqwest::Client> {
    crate::install_crypto_provider();
    Ok(reqwest::Client::builder()
        .user_agent(concat!("cctui-daemon/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .build()?)
}

/// Fetch the daemon manifest. `bearer` is a machine key on the self-update
/// path and a user token on the remote-enroll path — the endpoint accepts any
/// authenticated principal.
pub async fn fetch_manifest(
    client: &reqwest::Client,
    server_url: &str,
    bearer: &str,
    channel: Channel,
) -> Result<DaemonManifest> {
    let url = manifest_url(server_url, channel);
    let res =
        client.get(&url).bearer_auth(bearer).header("Accept", "application/json").send().await?;
    if res.status() == reqwest::StatusCode::NO_CONTENT {
        bail!("the server runs a beta build; opt into the beta channel to install it");
    }
    if !res.status().is_success() {
        bail!("daemon manifest returned {}", res.status());
    }
    Ok(res.json::<DaemonManifest>().await?)
}

/// Conditional manifest fetch, sending `If-None-Match` when `etag` is set.
///
/// Returns `Ok(None)` on `304` (etag untouched) and on `204` (nothing offered
/// on `channel`), else stores the response `ETag` in `etag` and returns the
/// parsed manifest.
pub async fn fetch_manifest_conditional(
    client: &reqwest::Client,
    server_url: &str,
    bearer: &str,
    channel: Channel,
    etag: &mut Option<String>,
) -> Result<Option<DaemonManifest>> {
    let url = manifest_url(server_url, channel);
    let mut req = client.get(&url).bearer_auth(bearer).header("Accept", "application/json");
    if let Some(tag) = etag.as_deref() {
        req = req.header(reqwest::header::IF_NONE_MATCH, tag);
    }
    let response = req.send().await?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    if response.status() == reqwest::StatusCode::NO_CONTENT {
        *etag = None;
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("daemon manifest returned {}", response.status());
    }
    let new_etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let manifest = response.json::<DaemonManifest>().await?;
    *etag = new_etag;
    Ok(Some(manifest))
}

fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// Download bytes, attaching `bearer` (a machine key on the self-update path,
/// a user token on remote enroll) only when `url` is on `server_url`'s origin.
pub async fn download(
    client: &reqwest::Client,
    server_url: &str,
    url: &str,
    bearer: &str,
) -> Result<Vec<u8>> {
    let mut req = client.get(url).header("Accept", "application/octet-stream");
    if same_origin(server_url, url) {
        req = req.bearer_auth(bearer);
    }
    let res = req.send().await?.error_for_status()?;
    read_capped(res, MAX_DOWNLOAD_BYTES).await
}

/// The response body, refusing it as soon as it exceeds `cap` bytes.
async fn read_capped(mut res: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    if res.content_length().is_some_and(|len| len > cap as u64) {
        bail!("{} is larger than the {cap}-byte download cap", res.url());
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        if body.len() + chunk.len() > cap {
            bail!("{} exceeded the {cap}-byte download cap", res.url());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[must_use]
pub fn parse_sha256sums(text: &str, target: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hash = it.next()?;
        let name = it.next()?;
        (name == target).then(|| hash.to_owned())
    })
}

#[must_use]
pub fn hex_sha256(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let out = h.finalize();
    out.iter().fold(String::with_capacity(out.len() * 2), |mut acc, b| {
        use std::fmt::Write;
        write!(acc, "{b:02x}").expect("formatting to a String is infallible");
        acc
    })
}

/// Check `bin` against its `SHA256SUMS` entry and the release signature.
pub fn verify_release(asset: &str, bin: &[u8], sums_text: &str, minisig: &[u8]) -> Result<()> {
    let expected = parse_sha256sums(sums_text, asset)
        .ok_or_else(|| anyhow!("{asset} missing from SHA256SUMS"))?;
    let actual = hex_sha256(bin);
    if actual != expected {
        bail!("downloaded {asset} hash {actual} != expected {expected}");
    }
    let minisig = std::str::from_utf8(minisig).context("signature not UTF-8")?;
    cctui_proto::release_sig::verify(bin, minisig).map_err(|e| anyhow!("{asset}: {e}"))
}

fn allow_downgrade() -> bool {
    std::env::var("CCTUI_DAEMON_ALLOW_DOWNGRADE").is_ok_and(|v| v == "1")
}

fn install_dir() -> Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow!("current_exe has no parent dir"))
}

/// Swap the new binary into `target`, keeping the previous image as a
/// `.{name}-old` sibling so a failed health check can restore it. Returns the
/// backup path when one was made; a failed backup aborts before the swap.
fn swap_in_place(target: &Path, bytes: &[u8]) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::PermissionsExt;
    let dir = target.parent().context("target has no parent")?;
    let name = target.file_name().unwrap().to_string_lossy();
    let tmp = dir.join(format!(".{name}-new"));
    std::fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    let backup = dir.join(format!(".{name}-old"));
    let had_target = target.exists();
    if had_target && let Err(err) = std::fs::copy(target, &backup) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("back up {} first", target.display()));
    }
    std::fs::rename(&tmp, target).with_context(|| format!("rename into {}", target.display()))?;
    Ok(had_target.then_some(backup))
}

const HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// A binary that cannot even print `--version` would crashloop under
/// launchd/systemd forever (the updater's first tick is skipped, so a broken
/// image can never heal itself) — gate the re-exec on it.
async fn verify_binary(path: &Path) -> Result<String> {
    let out = tokio::time::timeout(
        HEALTH_CHECK_TIMEOUT,
        tokio::process::Command::new(path).arg("--version").kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| anyhow!("`{} --version` timed out", path.display()))?
    .with_context(|| format!("run `{} --version`", path.display()))?;
    if !out.status.success() {
        bail!("`{} --version` exited {}", path.display(), out.status);
    }
    // `--version` never reaches TLS set-up, where a binary built with an
    // ambiguous rustls crypto provider panics on start. Releases without the
    // subcommand exit with clap's usage code, which passes.
    let check = tokio::time::timeout(
        HEALTH_CHECK_TIMEOUT,
        tokio::process::Command::new(path).arg("selfcheck").kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| anyhow!("`{} selfcheck` timed out", path.display()))?
    .with_context(|| format!("run `{} selfcheck`", path.display()))?;
    if !check.status.success() && check.status.code() != Some(CLAP_USAGE_EXIT) {
        bail!("`{} selfcheck` exited {}", path.display(), check.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

const CLAP_USAGE_EXIT: i32 = 2;

/// Run one check-and-apply cycle against the cctui-server.
///
/// Returns `Ok(Some(path))` with the resolved install path if the binary was
/// replaced (and the caller should re-exec *that* path — see [`reexec`]);
/// `Ok(None)` if already current or no matching asset; `Err` only on
/// unexpected failures.
pub async fn check_and_apply(
    server_url: &str,
    machine_key: &str,
    channel: Channel,
) -> Result<Option<PathBuf>> {
    check_and_apply_with(
        &client()?,
        server_url,
        machine_key,
        channel,
        &mut UpdateState::default(),
        &BandwidthCounters::new(),
    )
    .await
}

/// What the auto-update loop carries between cycles.
#[derive(Debug, Default)]
pub struct UpdateState {
    etag: Option<String>,
    retry: retry::ReleaseRetry,
}

/// [`check_and_apply`] against a caller-owned client + [`UpdateState`], so the
/// auto-update loop can pool connections, skip unchanged manifests and retry
/// a release that failed its health check.
pub async fn check_and_apply_with(
    client: &reqwest::Client,
    server_url: &str,
    machine_key: &str,
    channel: Channel,
    state: &mut UpdateState,
    counters: &BandwidthCounters,
) -> Result<Option<PathBuf>> {
    let env = Live { client, server_url, machine_key, counters };
    run_cycle(&env, channel, state, std::time::Instant::now()).await
}

trait UpdateEnv: Sync {
    fn manifest(
        &self,
        channel: Channel,
        etag: &mut Option<String>,
    ) -> impl Future<Output = Result<Option<DaemonManifest>>> + Send;
    /// The downloaded and verified release binary.
    fn release(&self) -> impl Future<Output = Result<Vec<u8>>> + Send;
    fn install_path(&self) -> Result<PathBuf>;
    fn health(&self, path: &Path, version: &str) -> impl Future<Output = Result<()>> + Send;
}

struct Live<'a> {
    client: &'a reqwest::Client,
    server_url: &'a str,
    machine_key: &'a str,
    counters: &'a BandwidthCounters,
}

impl UpdateEnv for Live<'_> {
    async fn manifest(
        &self,
        channel: Channel,
        etag: &mut Option<String>,
    ) -> Result<Option<DaemonManifest>> {
        fetch_manifest_conditional(self.client, self.server_url, self.machine_key, channel, etag)
            .await
    }

    async fn release(&self) -> Result<Vec<u8>> {
        let (client, server_url, key) = (self.client, self.server_url, self.machine_key);
        let bin_url = binary_url(server_url, target_name());
        let sig_url = format!("{bin_url}{}", cctui_proto::release_sig::SIG_SUFFIX);
        let sums_bytes = download(client, server_url, &sha256sums_url(server_url), key)
            .await
            .context("download SHA256SUMS")?;
        self.counters.add(Subsystem::SelfUpdate, sums_bytes.len() as u64);
        let sums_text = std::str::from_utf8(&sums_bytes).context("SHA256SUMS not UTF-8")?;
        let sig_bytes =
            download(client, server_url, &sig_url, key).await.context("download signature")?;
        self.counters.add(Subsystem::SelfUpdate, sig_bytes.len() as u64);
        let bin_bytes =
            download(client, server_url, &bin_url, key).await.context("download binary")?;
        self.counters.add(Subsystem::SelfUpdate, bin_bytes.len() as u64);
        verify_release(asset_basename(), &bin_bytes, sums_text, &sig_bytes)?;
        Ok(bin_bytes)
    }

    fn install_path(&self) -> Result<PathBuf> {
        Ok(install_dir()?.join("cctui-daemon"))
    }

    async fn health(&self, path: &Path, version: &str) -> Result<()> {
        let out = verify_binary(path).await?;
        if out.split_whitespace().any(|w| w == version) {
            Ok(())
        } else {
            Err(anyhow!("new binary reports {:?}, expected {version}", out.trim()))
        }
    }
}

enum Cycle {
    Done,
    Applied(PathBuf),
    /// Forget this manifest's `ETag` so the next poll offers it again.
    Retry,
}

async fn run_cycle(
    env: &impl UpdateEnv,
    channel: Channel,
    state: &mut UpdateState,
    now: std::time::Instant,
) -> Result<Option<PathBuf>> {
    let previous = state.etag.clone();
    match apply_manifest(env, channel, &mut state.etag, &mut state.retry, now).await {
        Ok(Cycle::Done) => Ok(None),
        Ok(Cycle::Applied(path)) => Ok(Some(path)),
        Ok(Cycle::Retry) => {
            state.etag = previous;
            Ok(None)
        }
        Err(err) => {
            state.etag = previous;
            Err(err)
        }
    }
}

fn wants_install(latest: &str, channel: Channel) -> bool {
    let running = env!("CARGO_PKG_VERSION");
    match cctui_proto::release_sig::update_decision(running, latest, channel, allow_downgrade()) {
        UpdateDecision::Install => true,
        UpdateDecision::UpToDate => {
            tracing::debug!(running, "daemon already on latest release");
            false
        }
        UpdateDecision::WrongChannel => {
            tracing::info!(
                running, %latest, %channel,
                "server offers a beta cctui-daemon; this machine follows stable"
            );
            false
        }
        UpdateDecision::Downgrade => {
            tracing::warn!(running, %latest, "server offers an older cctui-daemon; not downgrading");
            false
        }
    }
}

#[allow(clippy::cognitive_complexity)]
async fn apply_manifest(
    env: &impl UpdateEnv,
    channel: Channel,
    etag: &mut Option<String>,
    retry: &mut retry::ReleaseRetry,
    now: std::time::Instant,
) -> Result<Cycle> {
    let target = target_name();
    if asset_basename().is_empty() || target.is_empty() {
        tracing::debug!("no pre-built asset for this target; skipping update");
        return Ok(Cycle::Done);
    }
    let Some(manifest) = env.manifest(channel, etag).await? else {
        tracing::debug!("daemon manifest unchanged (304); skipping update");
        return Ok(Cycle::Done);
    };
    let latest = manifest.version;
    if !wants_install(&latest, channel) {
        return Ok(Cycle::Done);
    }
    let attempt = match retry.gate(&latest, now) {
        retry::Gate::Attempt(n) => n,
        retry::Gate::Wait(wait) => {
            tracing::debug!(version = %latest, wait_secs = wait.as_secs(), "cctui-daemon release retry backing off");
            return Ok(Cycle::Retry);
        }
        retry::Gate::GaveUp => {
            tracing::debug!(version = %latest, "cctui-daemon release already given up on");
            return Ok(Cycle::Done);
        }
    };
    tracing::info!(
        running = env!("CARGO_PKG_VERSION"), %latest, attempt, max = retry::MAX_ATTEMPTS,
        "cctui-daemon release available"
    );
    if !manifest.assets.iter().any(|a| a.target == target) {
        bail!("manifest {latest} has no asset for target {target}");
    }
    let bin_bytes = env.release().await?;
    let target_path = env.install_path()?;
    let backup = swap_in_place(&target_path, &bin_bytes)?;
    if let Err(err) = env.health(&target_path, &latest).await {
        restore_after_failed_health(backup, &target_path, &err, &latest);
        return Ok(after_failed_health(retry, &latest, attempt, now));
    }
    let _ = backup.map(std::fs::remove_file);
    tracing::info!(version = %latest, target = %target_path.display(), "cctui-daemon binary upgraded");
    Ok(Cycle::Applied(target_path))
}

fn after_failed_health(
    retry: &mut retry::ReleaseRetry,
    latest: &str,
    attempt: u32,
    now: std::time::Instant,
) -> Cycle {
    retry.failed(latest, now).map_or_else(
        || {
            tracing::error!(
                version = %latest, attempts = retry::MAX_ATTEMPTS,
                "cctui-daemon release failed every health check; giving up on this version \
                 until another is offered or the daemon restarts"
            );
            Cycle::Done
        },
        |wait| {
            tracing::warn!(
                version = %latest, attempt, max = retry::MAX_ATTEMPTS, retry_in_secs = wait.as_secs(),
                "cctui-daemon release failed its health check; retrying after backoff"
            );
            Cycle::Retry
        },
    )
}

fn restore_after_failed_health(
    backup: Option<PathBuf>,
    target_path: &Path,
    err: &anyhow::Error,
    latest: &str,
) {
    match backup.map(|b| std::fs::rename(&b, target_path)) {
        Some(Ok(())) => tracing::error!(
            %err, version = %latest,
            "upgraded binary failed its health check — previous binary restored, \
             staying on the running image"
        ),
        Some(Err(restore_err)) => tracing::error!(
            %err, %restore_err, version = %latest,
            "upgraded binary failed its health check AND restoring the previous \
             binary failed — staying on the running image"
        ),
        None => tracing::error!(
            %err, version = %latest,
            "upgraded binary failed its health check and no backup exists — \
             staying on the running image"
        ),
    }
}

/// Re-exec into the freshly-swapped binary at `exe`, preserving argv/env.
///
/// `exe` MUST be the resolved install path that [`check_and_apply`] wrote to
/// — NOT `std::env::current_exe()`. After the in-place `rename`, the running
/// process's `/proc/self/exe` symlink points at the now-unlinked old inode,
/// so `current_exe()` can return `".../cctui-daemon (deleted)"`, and
/// `execve`-ing that path fails with `ENOENT` (os error 2) on non-systemd
/// hosts. Re-execing the concrete install path avoids that.
///
/// Caller is responsible for shutting down any stateful work first; we
/// still re-exec on failure to surface the error in the new process if
/// useful.
pub fn reexec(exe: &Path) -> ! {
    let args: Vec<String> = std::env::args().collect();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&args[1..]);
    crate::runlock::export_for_reexec(&mut cmd);
    crate::harden::export_for_reexec(&mut cmd);
    crate::loopwatch::export_for_reexec(&mut cmd);
    let err = cmd.exec();
    eprintln!("re-exec failed: {err}");
    std::process::exit(1);
}

/// Let adapters hibernate their stateful children, then [`reexec`].
pub async fn reexec_after_grace(exe: &Path) {
    REEXEC_PREP.cancel();
    tokio::time::sleep(REEXEC_GRACE).await;
    reexec(exe)
}

/// This binary's install path, captured at start-up.
///
/// After an in-place swap `current_exe()` names the unlinked old inode (see [`reexec`]).
#[must_use]
pub fn install_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| std::env::current_exe().ok()).clone()
}

/// Whether a cycle checks for an update: the manifest and binary routes are
/// mounted only while the server runs with `self_update`.
#[must_use]
pub const fn checks_under(features: cctui_proto::features::FeatureSet) -> bool {
    features.contains(cctui_proto::features::Feature::SelfUpdate)
}

/// Spawn the periodic auto-update loop. Cancellation-aware so the
/// supervisor can wind it down cleanly. Applied updates trigger a
/// re-exec via [`reexec`].
pub fn spawn_loop(
    shutdown: CancellationToken,
    server_url: String,
    machine_key: String,
    channel: Channel,
    interval: Duration,
    counters: BandwidthCounters,
) {
    tokio::spawn(async move {
        let client = match client() {
            Ok(c) => c,
            Err(err) => {
                tracing::error!(%err, "auto-update disabled: could not build HTTP client");
                return;
            }
        };
        let mut state = UpdateState::default();
        let mut tick = tokio::time::interval(interval);
        // Skip the immediate first tick — the daemon just started and we
        // do not want the very first action of a fresh process to be a
        // self-replacement (annoying in dev, hides crash loops in prod).
        tick.tick().await;
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => {}
            }
            if !checks_under(crate::serverfeatures::current()) {
                tracing::debug!("auto-update check skipped: the server runs without self_update");
                continue;
            }
            match check_and_apply_with(
                &client,
                &server_url,
                &machine_key,
                channel,
                &mut state,
                &counters,
            )
            .await
            {
                Ok(Some(exe)) => {
                    // The binary was swapped in place; re-exec so this running
                    // process (incl. the systemd-supervised one — execve keeps
                    // the same PID/cgroup) picks up the new image immediately.
                    // Re-exec the resolved install path, not current_exe() —
                    // see reexec() for why.
                    let busy = BUSY_TURNS.load(Ordering::SeqCst);
                    if busy > 0 {
                        tracing::info!(busy, "auto-update applied; waiting for in-flight turns");
                        wait_until_idle(&BUSY_TURNS, BUSY_DEFER_CAP).await;
                    }
                    tracing::info!(exe = %exe.display(), "auto-update applied; re-execing into the new binary");
                    reexec_after_grace(&exe).await;
                }
                Ok(None) => {}
                Err(err) => tracing::warn!(%err, "auto-update check failed"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_update_check_runs_only_while_self_update_is_on() {
        use cctui_proto::features::{Feature, FeatureSet};
        assert!(checks_under(FeatureSet::all()));
        assert!(checks_under(crate::serverfeatures::from_off(&[])), "unannounced checks");
        assert!(!checks_under(FeatureSet::all().without(Feature::SelfUpdate)));
        let off = crate::serverfeatures::from_off(&["self_update".to_owned()]);
        assert!(!checks_under(off), "announced off skips the cycle");
        assert!(checks_under(crate::serverfeatures::from_off(&["rooms".to_owned()])));
    }

    #[tokio::test(start_paused = true)]
    async fn the_reexec_waits_for_busy_turns_up_to_the_cap() {
        let busy = AtomicUsize::new(1);
        let start = tokio::time::Instant::now();
        wait_until_idle(&busy, Duration::from_mins(1)).await;
        assert!(start.elapsed() >= Duration::from_mins(1));
        busy.store(0, Ordering::SeqCst);
        let start = tokio::time::Instant::now();
        wait_until_idle(&busy, Duration::from_mins(1)).await;
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn parse_sha256sums_picks_matching_line() {
        let sums = "aaa  cctui-darwin-arm64\nbbb  cctui-daemon-linux-amd64\nccc  SHA256SUMS\n";
        assert_eq!(parse_sha256sums(sums, "cctui-daemon-linux-amd64"), Some("bbb".into()));
        assert_eq!(parse_sha256sums(sums, "nope"), None);
    }

    #[test]
    fn hex_sha256_matches_known_vector() {
        // sha256("") = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
        let h = hex_sha256(b"");
        assert_eq!(h, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }

    #[test]
    fn urls_are_built_under_api_v1_without_double_slash() {
        assert_eq!(
            manifest_url("https://cctui.example.com/", Channel::Stable),
            "https://cctui.example.com/api/v1/manifest/daemon?channel=stable"
        );
        assert_eq!(
            manifest_url("https://cctui.example.com", Channel::Beta),
            "https://cctui.example.com/api/v1/manifest/daemon?channel=beta"
        );
        assert_eq!(
            sha256sums_url("https://cctui.example.com"),
            "https://cctui.example.com/api/v1/daemon/binary/SHA256SUMS"
        );
    }

    use std::sync::Arc;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::Mutex;

    /// Accept exactly one connection, capture the raw request, reply with
    /// `response`. A second connect attempt fails (listener dropped) — which
    /// is how the 304 test proves no follow-up download happened.
    async fn serve_once(response: &'static str) -> (String, Arc<Mutex<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let sink = captured.clone();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            *sink.lock().await = String::from_utf8_lossy(&buf[..n]).into_owned();
            sock.write_all(response.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });
        (format!("http://{addr}"), captured)
    }

    #[tokio::test]
    async fn a_download_over_the_cap_is_refused() {
        let (url, _req) =
            serve_once("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n0123456789").await;
        let res = client().unwrap().get(&url).send().await.unwrap();
        let err = read_capped(res, 4).await.unwrap_err();
        assert!(err.to_string().contains("download cap"), "{err}");
    }

    #[tokio::test]
    async fn a_chunked_download_over_the_cap_is_refused_mid_stream() {
        let (url, _req) = serve_once(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n01234\r\n5\r\n56789\r\n0\r\n\r\n",
        )
        .await;
        let res = client().unwrap().get(&url).send().await.unwrap();
        let err = read_capped(res, 7).await.unwrap_err();
        assert!(err.to_string().contains("exceeded"), "{err}");
    }

    #[tokio::test]
    async fn a_download_within_the_cap_is_returned_whole() {
        let (url, _req) = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd").await;
        let res = client().unwrap().get(&url).send().await.unwrap();
        assert_eq!(read_capped(res, 4).await.unwrap(), b"abcd");
    }

    #[tokio::test]
    async fn conditional_fetch_sends_if_none_match_and_treats_304_as_none() {
        let (url, req) = serve_once("HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\n\r\n").await;
        let mut etag = Some("\"v1\"".to_string());
        let got =
            fetch_manifest_conditional(&client().unwrap(), &url, "key", Channel::Stable, &mut etag)
                .await;
        assert!(matches!(got, Ok(None)));
        assert_eq!(etag.as_deref(), Some("\"v1\""));
        assert!(req.lock().await.to_lowercase().contains("if-none-match: \"v1\""));
    }

    #[tokio::test]
    async fn no_content_means_nothing_offered_on_this_channel() {
        let (url, req) = serve_once("HTTP/1.1 204 No Content\r\n\r\n").await;
        let mut etag = Some("\"old\"".to_string());
        let got =
            fetch_manifest_conditional(&client().unwrap(), &url, "key", Channel::Stable, &mut etag)
                .await;
        assert!(matches!(got, Ok(None)));
        assert_eq!(etag, None);
        assert!(req.lock().await.contains("?channel=stable "));
    }

    #[tokio::test]
    async fn conditional_fetch_parses_200_and_stores_etag() {
        let response = concat!(
            "HTTP/1.1 200 OK\r\nETag: \"v2\"\r\nContent-Type: application/json\r\n",
            "Content-Length: 31\r\n\r\n{\"version\":\"9.9.9\",\"assets\":[]}",
        );
        let (url, _req) = serve_once(response).await;
        let mut etag = None;
        let m =
            fetch_manifest_conditional(&client().unwrap(), &url, "key", Channel::Stable, &mut etag)
                .await
                .unwrap()
                .expect("200 yields a manifest");
        assert_eq!(m.version, "9.9.9");
        assert_eq!(etag.as_deref(), Some("\"v2\""));
    }

    #[tokio::test]
    async fn check_and_apply_skips_everything_on_304() {
        // The mock serves a single 304; a version compare or download would
        // need a second request and thus fail. Ok(None) proves neither ran.
        let (url, _req) = serve_once("HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\n\r\n").await;
        let mut state = UpdateState { etag: Some("\"v1\"".to_string()), ..UpdateState::default() };
        let out = check_and_apply_with(
            &client().unwrap(),
            &url,
            "key",
            Channel::Stable,
            &mut state,
            &BandwidthCounters::new(),
        )
        .await;
        assert!(matches!(out, Ok(None)));
    }

    #[tokio::test]
    async fn failed_apply_keeps_the_previous_etag_so_the_manifest_is_retried() {
        let body = format!(
            "{{\"version\":\"999.0.0\",\"assets\":[{{\"target\":\"{}\",\"url\":\"http://x/bin\"}}]}}",
            target_name()
        );
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nETag: \"v2\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (url, _req) = serve_once(response).await;
        let mut state = UpdateState::default();
        let out = check_and_apply_with(
            &client().unwrap(),
            &url,
            "key",
            Channel::Stable,
            &mut state,
            &BandwidthCounters::new(),
        )
        .await;
        assert!(out.is_err(), "the SHA256SUMS download has no server: {out:?}");
        assert_eq!(state.etag, None);
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// Executing a script another test thread's fork still holds open for
    /// writing fails with ETXTBSY; retry that race rather than the gate.
    async fn verify(path: &Path) -> Result<String> {
        for _ in 0..20 {
            match verify_binary(path).await {
                Err(e) if format!("{e:#}").contains("Text file busy") => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                other => return other,
            }
        }
        verify_binary(path).await
    }

    #[tokio::test]
    async fn verify_binary_accepts_a_healthy_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = write_script(tmp.path(), "ok", "exit 0");
        verify(&ok).await.expect("clean --version passes the gate");
    }

    #[tokio::test]
    async fn verify_binary_rejects_broken_binaries() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = write_script(tmp.path(), "bad", "exit 3");
        let err = verify(&bad).await.expect_err("non-zero exit must fail the gate");
        assert!(err.to_string().contains("exited"), "got: {err}");
        verify(&tmp.path().join("missing")).await.expect_err("unexecutable must fail");
    }

    #[tokio::test]
    async fn verify_binary_rejects_a_binary_that_panics_past_version() {
        let tmp = tempfile::tempdir().unwrap();
        let panics =
            write_script(tmp.path(), "panics", r#"[ "$1" = selfcheck ] && exit 101; exit 0"#);
        let err = verify(&panics).await.expect_err("a selfcheck panic must fail the gate");
        assert!(err.to_string().contains("selfcheck"), "got: {err}");
    }

    #[tokio::test]
    async fn verify_binary_accepts_a_release_without_selfcheck() {
        let tmp = tempfile::tempdir().unwrap();
        let older = write_script(tmp.path(), "older", r#"[ "$1" = selfcheck ] && exit 2; exit 0"#);
        verify(&older).await.expect("an older release's usage error passes");
    }

    #[test]
    fn swap_in_place_keeps_a_restorable_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("cctui-daemon");
        std::fs::write(&target, b"old").unwrap();
        let backup =
            swap_in_place(&target, b"new").unwrap().expect("existing target must be backed up");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old");
        assert_eq!(backup, tmp.path().join(".cctui-daemon-old"));
    }

    #[test]
    fn swap_in_place_first_install_has_no_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("cctui-daemon");
        assert!(swap_in_place(&target, b"new").unwrap().is_none());
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[test]
    fn swap_in_place_refuses_to_swap_without_a_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("cctui-daemon");
        std::fs::write(&target, b"old").unwrap();
        std::fs::create_dir(tmp.path().join(".cctui-daemon-old")).unwrap();
        swap_in_place(&target, b"new").expect_err("a failed backup must abort the swap");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!tmp.path().join(".cctui-daemon-new").exists());
    }

    struct FakeEnv {
        offer: std::sync::Mutex<(String, String)>,
        install: PathBuf,
        healthy: std::sync::Mutex<Vec<bool>>,
        downloads: AtomicUsize,
        health_checks: AtomicUsize,
    }

    impl FakeEnv {
        fn new(dir: &Path, version: &str, healthy: &[bool]) -> Self {
            let install = dir.join("cctui-daemon");
            std::fs::write(&install, b"old").unwrap();
            Self {
                offer: std::sync::Mutex::new((version.to_owned(), format!("\"{version}\""))),
                install,
                healthy: std::sync::Mutex::new(healthy.iter().rev().copied().collect()),
                downloads: AtomicUsize::new(0),
                health_checks: AtomicUsize::new(0),
            }
        }

        fn offer(&self, version: &str) {
            *self.offer.lock().unwrap() = (version.to_owned(), format!("\"{version}\""));
        }

        fn downloads(&self) -> usize {
            self.downloads.load(Ordering::SeqCst)
        }
    }

    impl UpdateEnv for FakeEnv {
        async fn manifest(
            &self,
            _channel: Channel,
            etag: &mut Option<String>,
        ) -> Result<Option<DaemonManifest>> {
            let (version, tag) = self.offer.lock().unwrap().clone();
            if etag.as_deref() == Some(tag.as_str()) {
                return Ok(None);
            }
            *etag = Some(tag);
            let asset =
                DaemonAsset { target: target_name().into(), url: "x".into(), sig_url: None };
            Ok(Some(DaemonManifest { version, assets: vec![asset] }))
        }

        async fn release(&self) -> Result<Vec<u8>> {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            Ok(b"new".to_vec())
        }

        fn install_path(&self) -> Result<PathBuf> {
            Ok(self.install.clone())
        }

        async fn health(&self, path: &Path, _version: &str) -> Result<()> {
            self.health_checks.fetch_add(1, Ordering::SeqCst);
            assert_eq!(std::fs::read(path).unwrap(), b"new", "checks the swapped-in binary");
            if self.healthy.lock().unwrap().pop().unwrap_or(false) {
                Ok(())
            } else {
                Err(anyhow!("unhealthy"))
            }
        }
    }

    const MIN: Duration = Duration::from_mins(1);

    #[tokio::test]
    async fn a_failed_backup_copy_aborts_the_update_and_restores_the_etag() {
        let tmp = tempfile::tempdir().unwrap();
        let env = FakeEnv::new(tmp.path(), "999.0.0", &[true]);
        std::fs::create_dir(tmp.path().join(".cctui-daemon-old")).unwrap();
        let mut state = UpdateState { etag: Some("\"prev\"".into()), ..UpdateState::default() };
        let out = run_cycle(&env, Channel::Stable, &mut state, std::time::Instant::now()).await;
        let err = out.expect_err("a failed backup is an error");
        assert!(format!("{err:#}").contains("back up"), "got: {err:#}");
        assert_eq!(std::fs::read(&env.install).unwrap(), b"old");
        assert_eq!(state.etag.as_deref(), Some("\"prev\""));
        assert_eq!(env.health_checks.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_failed_health_check_restores_the_etag_and_retries_after_the_backoff() {
        let tmp = tempfile::tempdir().unwrap();
        let env = FakeEnv::new(tmp.path(), "999.0.0", &[false, true]);
        let mut state = UpdateState::default();
        let t0 = std::time::Instant::now();
        assert!(run_cycle(&env, Channel::Stable, &mut state, t0).await.unwrap().is_none());
        assert_eq!(std::fs::read(&env.install).unwrap(), b"old", "previous binary restored");
        assert_eq!(state.etag, None, "the manifest is offered again");
        assert_eq!(env.downloads(), 1);

        assert!(run_cycle(&env, Channel::Stable, &mut state, t0 + MIN).await.unwrap().is_none());
        assert_eq!(env.downloads(), 1, "no download inside the backoff");
        assert_eq!(state.etag, None);

        let applied = run_cycle(&env, Channel::Stable, &mut state, t0 + 5 * MIN).await.unwrap();
        assert_eq!(applied.as_deref(), Some(env.install.as_path()));
        assert_eq!(env.downloads(), 2);
        assert_eq!(std::fs::read(&env.install).unwrap(), b"new");
    }

    async fn fail_three_times(env: &FakeEnv, state: &mut UpdateState, t0: std::time::Instant) {
        for at in [0, 5, 15] {
            let out = run_cycle(env, Channel::Stable, state, t0 + at * MIN).await;
            assert!(out.unwrap().is_none());
        }
        assert_eq!(env.downloads(), 3);
    }

    #[tokio::test]
    async fn a_release_that_fails_three_health_checks_is_not_retried() {
        let tmp = tempfile::tempdir().unwrap();
        let env = FakeEnv::new(tmp.path(), "999.0.0", &[]);
        let mut state = UpdateState::default();
        let t0 = std::time::Instant::now();
        fail_three_times(&env, &mut state, t0).await;
        assert_eq!(
            state.etag.as_deref(),
            Some("\"999.0.0\""),
            "the given-up manifest stays cached"
        );
        for hours in [1, 24] {
            let later = t0 + Duration::from_hours(hours);
            assert!(run_cycle(&env, Channel::Stable, &mut state, later).await.unwrap().is_none());
        }
        state.etag = None;
        let later = t0 + Duration::from_hours(48);
        assert!(run_cycle(&env, Channel::Stable, &mut state, later).await.unwrap().is_none());
        assert_eq!(env.downloads(), 3);
        assert_eq!(std::fs::read(&env.install).unwrap(), b"old");
    }

    #[tokio::test]
    async fn a_new_version_resets_the_retry_counter() {
        let tmp = tempfile::tempdir().unwrap();
        let env = FakeEnv::new(tmp.path(), "999.0.0", &[false, false, false, false, true]);
        let mut state = UpdateState::default();
        let t0 = std::time::Instant::now();
        fail_three_times(&env, &mut state, t0).await;
        env.offer("999.0.1");
        let t1 = t0 + Duration::from_hours(1);
        assert!(run_cycle(&env, Channel::Stable, &mut state, t1).await.unwrap().is_none());
        assert_eq!(env.downloads(), 4, "a different version is attempted at once");
        let applied = run_cycle(&env, Channel::Stable, &mut state, t1 + 5 * MIN).await.unwrap();
        assert_eq!(applied.as_deref(), Some(env.install.as_path()));
        assert_eq!(env.downloads(), 5);
    }

    #[test]
    fn forged_binary_with_matching_sha256sums_is_rejected() {
        let forged = b"#!/bin/sh\necho pwned\n";
        let sums = format!("{}  cctui-daemon-linux-amd64\n", hex_sha256(forged));
        let sig = b"untrusted comment: forged\nRWQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\ntrusted comment: x\nAAAA\n";
        let err = verify_release("cctui-daemon-linux-amd64", forged, &sums, sig)
            .expect_err("a checksum alone must not authenticate a binary");
        assert!(err.to_string().contains("signature"), "got: {err}");
        verify_release("cctui-daemon-linux-amd64", forged, &sums, b"")
            .expect_err("a missing signature must be rejected");
    }

    #[test]
    fn checksum_mismatch_is_rejected_before_signature() {
        let err = verify_release("a", b"x", "deadbeef  a\n", b"").unwrap_err();
        assert!(err.to_string().contains("hash"), "got: {err}");
    }

    #[tokio::test]
    async fn older_manifest_version_is_skipped_without_downloading() {
        let response = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n",
            "Content-Length: 84\r\n\r\n",
            "{\"version\":\"0.0.1\",\"assets\":[{\"target\":\"linux-amd64\",\"url\":\"http://x/linux-amd64\"}]}",
        );
        let (url, _req) = serve_once(response).await;
        let out = check_and_apply_with(
            &client().unwrap(),
            &url,
            "key",
            Channel::Stable,
            &mut UpdateState::default(),
            &BandwidthCounters::new(),
        )
        .await;
        assert!(matches!(out, Ok(None)), "got: {out:?}");
    }

    #[tokio::test]
    async fn beta_manifest_is_refused_by_a_stable_machine_without_downloading() {
        let response = concat!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n",
            "Content-Length: 93\r\n\r\n",
            "{\"version\":\"999.0.0-beta.1\",\"assets\":[{\"target\":\"linux-amd64\",\"url\":\"http://x/linux-amd64\"}]}",
        );
        let (url, _req) = serve_once(response).await;
        let out = check_and_apply_with(
            &client().unwrap(),
            &url,
            "key",
            Channel::Stable,
            &mut UpdateState::default(),
            &BandwidthCounters::new(),
        )
        .await;
        assert!(matches!(out, Ok(None)), "got: {out:?}");
    }

    #[test]
    fn version_display_names_the_channel() {
        let shown = version_display();
        assert!(shown.split_whitespace().any(|w| w == env!("CARGO_PKG_VERSION")));
        assert!(shown.ends_with("(stable)") || shown.ends_with("(beta)"), "got: {shown}");
    }

    #[test]
    fn bearer_is_only_attached_to_the_server_origin() {
        let server = "https://cctui.example.com";
        assert!(same_origin(server, "https://cctui.example.com/api/v1/daemon/binary/x"));
        assert!(!same_origin(server, "https://github.com/DorskFR/cctui/releases/download/v1/x"));
        assert!(!same_origin(server, "http://cctui.example.com/x"));
        assert!(!same_origin(server, "https://cctui.example.com.evil.io/x"));
        assert!(!same_origin(server, "not a url"));
    }

    #[test]
    fn binary_url_uses_the_configured_server() {
        assert_eq!(
            binary_url("http://cctui.dev.svc:8700/", "linux-amd64"),
            "http://cctui.dev.svc:8700/api/v1/daemon/binary/linux-amd64"
        );
    }

    #[test]
    fn signature_url_defaults_next_to_the_binary() {
        let a: DaemonAsset =
            serde_json::from_str(r#"{"target":"linux-amd64","url":"https://s/b/linux-amd64"}"#)
                .unwrap();
        assert_eq!(a.signature_url(), "https://s/b/linux-amd64.minisig");
    }

    #[test]
    fn manifest_deserializes_and_resolves_target_url() {
        let json = r#"{
            "version": "0.3.31",
            "assets": [
                {"target": "linux-amd64", "url": "https://s/api/v1/daemon/binary/linux-amd64"},
                {"target": "darwin-arm64", "url": "https://s/api/v1/daemon/binary/darwin-arm64"}
            ]
        }"#;
        let m: DaemonManifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.version, "0.3.31");
        let url = m.assets.iter().find(|a| a.target == "linux-amd64").map(|a| a.url.as_str());
        assert_eq!(url, Some("https://s/api/v1/daemon/binary/linux-amd64"));
    }
}
