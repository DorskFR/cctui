//! Probes the macOS privacy grants that a binary change silently drops.
//!
//! macOS ties folder and Local Network grants to a binary's code signature:
//! a harness auto-update or an ad-hoc-signed self-update drops them and the
//! next worker is denied with no output cctui can see, so the daemon probes
//! the grants itself. The probe runs in this process, whose TCC attribution a
//! forked child inherits; the `claude` binary's own grants are only exercised
//! by a real spawn, which the spawn watchdog classifies.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use cctui_proto::harness::{MachineHealth, folders_detail};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// A listing the kernel holds longer than this is a blocked folder: on macOS
/// a lost Full Disk Access grant can park `open()` instead of failing it.
const LIST_TIMEOUT: Duration = Duration::from_secs(5);
const PERIOD: Duration = Duration::from_mins(10);
/// How often the daemon looks whether `doctor` wants a new probe.
const ASKED_EVERY: Duration = Duration::from_secs(2);
/// A probe, its longest listing and the look for the request.
const ANSWER_WAIT: Duration = Duration::from_secs(14);
const TOLD: &str = "machine-health.json";
const REQUEST: &str = "machine-health.request";

static LAST: Mutex<Option<MachineHealth>> = Mutex::new(None);
static SERVER_URL: OnceLock<String> = OnceLock::new();
/// Folders whose listing overran [`LIST_TIMEOUT`] and has not returned yet.
/// A blocked `open()` cannot be cancelled, so they are not listed again until
/// it does.
static STUCK: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// One folder listing or one connect attempt, as the classifier sees it.
pub type Observation<T> = (T, io::Result<()>);

/// The last verdict, for the heartbeat. `None` before the first probe.
#[must_use]
pub fn last() -> Option<MachineHealth> {
    LAST.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Why a session in `working_dir` must not start here, or `None`.
#[must_use]
pub fn spawn_refusal(working_dir: &str) -> Option<String> {
    last()?.refusal("this machine", working_dir)
}

/// Only an explicit refusal or a blocked listing is a denial.
///
/// A folder listing refused with `EPERM`/`EACCES`, or one that never returns,
/// is a dropped grant; a connect refused with `EHOSTUNREACH`/`ENETUNREACH` is
/// a Local Network denial. Anything else (a missing folder, a closed port, a
/// connect timeout) says nothing about grants and is healthy here.
#[must_use]
pub fn classify(
    folders: &[Observation<PathBuf>],
    network: Option<&Observation<SocketAddr>>,
) -> MachineHealth {
    if let Some((addr, Err(err))) = network
        && matches!(err.kind(), io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable)
    {
        return MachineHealth::NetworkDenied { detail: format!("connect to {addr}: {err}") };
    }
    let denied = folders.iter().filter_map(|(path, res)| match res {
        Err(err)
            if matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::TimedOut) =>
        {
            Some((path.to_str()?, err.to_string()))
        }
        _ => None,
    });
    match folders_detail(denied) {
        none if none.is_empty() => MachineHealth::Ok,
        detail => MachineHealth::FolderDenied { detail },
    }
}

/// The folders a probe lists. macOS: the TCC-gated user folders that exist.
/// Elsewhere there is no grant to lose, so only the daemon's cwd is checked.
#[must_use]
pub fn probe_folders() -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return std::env::current_dir().into_iter().collect();
    }
    let Some(home) = dirs::home_dir() else { return Vec::new() };
    ["Desktop", "Documents", "Downloads"]
        .iter()
        .map(|d| home.join(d))
        .filter(|p| p.is_dir())
        .collect()
}

fn list(path: &Path) -> io::Result<()> {
    std::fs::read_dir(path).map(|_| ())
}

fn blocked(bound: Duration) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("access blocked: no answer within {}s", bound.as_secs_f32()),
    ))
}

fn stuck() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    STUCK.lock().unwrap_or_else(PoisonError::into_inner)
}

type Lister = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// List each folder on its own blocking thread under `bound`.
async fn list_folders(
    folders: Vec<PathBuf>,
    lister: Lister,
    bound: Duration,
) -> Vec<Observation<PathBuf>> {
    let listings = folders.into_iter().map(|path| {
        let lister = lister.clone();
        async move {
            if stuck().contains(&path) {
                return (path, blocked(bound));
            }
            let target = path.clone();
            let read = tokio::task::spawn_blocking(move || {
                let res = lister(&target);
                stuck().retain(|p| p != &target);
                res
            });
            if let Ok(res) = tokio::time::timeout(bound, read).await {
                (path, res.unwrap_or(Ok(())))
            } else {
                stuck().push(path.clone());
                (path, blocked(bound))
            }
        }
    });
    futures_util::future::join_all(listings).await
}

async fn resolve(server_url: &str) -> Option<SocketAddr> {
    let url = reqwest::Url::parse(server_url).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_owned();
    let port = url.port_or_known_default()?;
    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host.as_str(), port)))
        .await
        .ok()?
        .ok()?
        .next()
}

async fn connect(addr: SocketAddr) -> io::Result<()> {
    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await.map_or_else(
        |_| Err(io::Error::new(io::ErrorKind::TimedOut, "connect timed out")),
        |res| res.map(|_| ()),
    )
}

/// macOS only: elsewhere an unreachable host is a network fault, not a grant.
async fn probe_network(server_url: Option<&str>) -> Option<Observation<SocketAddr>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let addr = resolve(server_url?).await?;
    Some((addr, connect(addr).await))
}

/// Record and return the verdict; logs only when it changes.
pub async fn probe(folders: Vec<PathBuf>, server_url: Option<&str>) -> MachineHealth {
    let listed = list_folders(folders, Arc::new(list), LIST_TIMEOUT).await;
    let network = probe_network(server_url).await;
    let verdict = classify(&listed, network.as_ref());
    let previous = LAST.lock().unwrap_or_else(PoisonError::into_inner).replace(verdict.clone());
    if previous.as_ref() != Some(&verdict) {
        match &verdict {
            MachineHealth::Ok => tracing::info!("machine health probe ok"),
            other => {
                tracing::warn!(detail = ?other.detail(), "machine health probe found a denial");
            }
        }
        crate::harness_update::bump_revision();
    }
    verdict
}

#[must_use]
pub fn server_url() -> Option<&'static str> {
    SERVER_URL.get().map(String::as_str)
}

/// Re-run the probe with the daemon's configured server.
pub async fn refresh() -> MachineHealth {
    let verdict = probe(probe_folders(), server_url()).await;
    tell(&crate::runtime::state_candidates(TOLD), &verdict);
    verdict
}

/// The running daemon's verdict, for a CLI: macOS judges a program started from a
/// terminal by the terminal's grants.
#[derive(Debug, Serialize, Deserialize)]
struct Told {
    at_ms: i64,
    verdict: MachineHealth,
}

fn tell(files: &[PathBuf], verdict: &MachineHealth) {
    let told = Told { at_ms: chrono::Utc::now().timestamp_millis(), verdict: verdict.clone() };
    if let Ok(json) = serde_json::to_string(&told) {
        crate::runtime::record_at(files, &json);
    }
}

fn told(files: &[PathBuf], since_ms: i64) -> Option<MachineHealth> {
    let newest =
        files.iter().filter_map(|f| serde_json::from_slice::<Told>(&std::fs::read(f).ok()?).ok());
    newest.filter(|t| t.at_ms >= since_ms).max_by_key(|t| t.at_ms).map(|t| t.verdict)
}

fn take_request(files: &[PathBuf]) -> bool {
    files.iter().filter(|f| std::fs::remove_file(f).is_ok()).count() > 0
}

/// Make the running daemon probe again and return what it finds. `None` when it
/// does not answer, as one from before this does.
pub async fn ask_the_daemon() -> Option<MachineHealth> {
    let asked = chrono::Utc::now().timestamp_millis();
    let request = crate::runtime::state_candidates(REQUEST);
    crate::runtime::record_at(&request, "")?;
    let answers = crate::runtime::state_candidates(TOLD);
    let answer = tokio::time::timeout(ANSWER_WAIT, async {
        loop {
            if let Some(verdict) = told(&answers, asked) {
                return verdict;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .ok();
    take_request(&request);
    answer
}

/// A working WS to the server disproves a Local Network denial.
#[must_use]
pub const fn stale_after_connect(verdict: Option<&MachineHealth>) -> bool {
    matches!(verdict, Some(MachineHealth::NetworkDenied { .. }))
}

/// Re-probe now rather than at the next `PERIOD` tick.
pub fn on_connected() {
    if stale_after_connect(last().as_ref()) {
        tokio::spawn(refresh());
    }
}

/// Probe now, then every `PERIOD`.
pub fn spawn_loop(shutdown: CancellationToken, server_url: String) {
    let _ = SERVER_URL.set(server_url);
    // Said once per process, so also right after every self-update.
    if crate::launcher::is_missing() {
        tracing::warn!("{}", crate::launcher::INSTALL_ONCE_MORE);
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(PERIOD);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let requests = crate::runtime::state_candidates(REQUEST);
        let mut look = tokio::time::interval(ASKED_EVERY);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = tick.tick() => {}
                _ = look.tick() => if !take_request(&requests) { continue },
            }
            refresh().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(kind: io::ErrorKind) -> io::Result<()> {
        Err(io::Error::from(kind))
    }

    fn addr() -> SocketAddr {
        "192.168.1.10:8080".parse().unwrap()
    }

    #[test]
    fn only_a_permission_error_on_a_folder_is_a_dropped_grant() {
        let docs = PathBuf::from("/Users/me/Documents");
        let denied = classify(&[(docs.clone(), err(io::ErrorKind::PermissionDenied))], None);
        match denied {
            MachineHealth::FolderDenied { detail } => {
                assert!(detail.starts_with("list /Users/me/Documents:"), "{detail}");
            }
            other => panic!("expected FolderDenied, got {other:?}"),
        }
        assert!(classify(&[(docs.clone(), err(io::ErrorKind::NotFound))], None).is_ok());
        assert!(classify(&[(docs, Ok(()))], None).is_ok());
        assert!(classify(&[], None).is_ok());
    }

    #[test]
    fn only_an_unreachable_host_is_a_local_network_denial() {
        for kind in [io::ErrorKind::HostUnreachable, io::ErrorKind::NetworkUnreachable] {
            match classify(&[], Some(&(addr(), err(kind)))) {
                MachineHealth::NetworkDenied { detail } => {
                    assert!(detail.starts_with("connect to 192.168.1.10:8080:"), "{detail}");
                }
                other => panic!("expected NetworkDenied, got {other:?}"),
            }
        }
        for kind in [io::ErrorKind::ConnectionRefused, io::ErrorKind::TimedOut] {
            assert!(classify(&[], Some(&(addr(), err(kind)))).is_ok(), "{kind:?}");
        }
        assert!(classify(&[], Some(&(addr(), Ok(())))).is_ok());
    }

    /// The network denial names the capability every worker needs first.
    #[test]
    fn a_network_denial_outranks_a_folder_denial() {
        let both = classify(
            &[(PathBuf::from("/x"), err(io::ErrorKind::PermissionDenied))],
            Some(&(addr(), err(io::ErrorKind::HostUnreachable))),
        );
        assert!(matches!(both, MachineHealth::NetworkDenied { .. }), "{both:?}");
    }

    /// The one test touching the shared verdict: healthy refuses nothing, a
    /// denial refuses with the fix.
    #[tokio::test]
    async fn the_recorded_verdict_drives_the_spawn_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let verdict = probe(vec![dir.path().to_path_buf()], None).await;
        assert!(verdict.is_ok());
        assert_eq!(last(), Some(MachineHealth::Ok));
        assert!(spawn_refusal("/x").is_none());

        let folder =
            classify(&[(PathBuf::from("/Users/me/Downloads"), blocked(LIST_TIMEOUT))], None);
        *LAST.lock().unwrap() = Some(folder);
        assert!(spawn_refusal("/Users/me/code").is_none(), "one blocked folder stops no other");
        assert!(spawn_refusal("/Users/me/Downloads/x").is_some());

        let denied = MachineHealth::NetworkDenied { detail: "connect to x: EHOSTUNREACH".into() };
        *LAST.lock().unwrap() = Some(denied);
        let refusal = spawn_refusal("/x").expect("refused");
        assert!(refusal.contains("cctui-daemon doctor --grant"), "{refusal}");
        assert!(refusal.contains("EHOSTUNREACH"), "{refusal}");

        #[cfg(not(target_os = "macos"))]
        {
            on_connected();
            tokio::time::timeout(Duration::from_secs(5), async {
                while last() != Some(MachineHealth::Ok) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("a reconnect re-probes a stale network denial");
            assert!(spawn_refusal("/x").is_none());
        }
        *LAST.lock().unwrap() = None;
    }

    #[test]
    fn a_cli_reads_only_a_verdict_given_after_it_asked() {
        let dir = tempfile::tempdir().expect("tempdir");
        let files = [dir.path().join("none/there"), dir.path().join("told")];
        let request = [dir.path().join("request")];
        assert!(!take_request(&request));
        std::fs::write(&request[0], "").unwrap();
        assert!(take_request(&request) && !take_request(&request), "one request, one probe");

        let before = chrono::Utc::now().timestamp_millis();
        assert_eq!(told(&files, 0), None);
        let denied = MachineHealth::FolderDenied { detail: "list /d: EPERM".into() };
        tell(&files[1..], &denied);
        assert_eq!(told(&files, before), Some(denied));
        assert_eq!(told(&files, before + 60_000), None, "an old verdict is no answer");
    }

    #[test]
    fn only_a_network_denial_is_stale_once_the_ws_connects() {
        let network = MachineHealth::NetworkDenied { detail: "x".into() };
        let folder = MachineHealth::FolderDenied { detail: "x".into() };
        assert!(stale_after_connect(Some(&network)));
        assert!(!stale_after_connect(Some(&folder)));
        assert!(!stale_after_connect(Some(&MachineHealth::Ok)));
        assert!(!stale_after_connect(None));
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn off_macos_the_network_is_not_probed() {
        assert!(probe_network(Some("http://192.0.2.1:9")).await.is_none());
    }

    /// A folder whose `open()` never returns, released at the end.
    #[tokio::test]
    async fn a_listing_that_never_returns_is_a_blocked_folder_and_is_not_retried() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().expect("tempdir");
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let probe_list: Lister = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = held.lock().unwrap().recv();
            Ok(())
        });
        let bound = Duration::from_millis(200);
        let folders = vec![dir.path().to_path_buf()];

        for _ in 0..2 {
            let listed = tokio::time::timeout(
                Duration::from_secs(2),
                list_folders(folders.clone(), probe_list.clone(), bound),
            )
            .await
            .expect("the probe returns while the listing is blocked");
            match classify(&listed, None) {
                MachineHealth::FolderDenied { detail } => {
                    assert!(detail.contains("access blocked"), "{detail}");
                }
                other => panic!("expected a blocked folder, got {other:?}"),
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a stuck folder is not listed again");
        drop(release);
        tokio::time::timeout(Duration::from_secs(2), async {
            while stuck().contains(&folders[0]) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a listing that returns clears the stuck mark");
    }

    #[test]
    fn probe_folders_are_directories_that_exist() {
        for p in probe_folders() {
            assert!(p.is_dir(), "{}", p.display());
        }
    }
}
