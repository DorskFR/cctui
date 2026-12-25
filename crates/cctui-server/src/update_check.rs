//! Background "is there a newer cctui?" probe.
//!
//! Polls the GitHub releases API for the upstream repository at a slow cadence
//! and remembers the newest published tag. `/api/v1/version` surfaces it as
//! `latest_version` / `latest_url` **only when it is strictly newer** than the
//! running build, so the webui can show an update hint next to the server
//! version without any client-side network access.
//!
//! The same probe keeps the release notes of every release published since
//! the running build (newest first, capped at [`MAX_NOTES`]), so
//! `GET /version/changelog` can show what an update brings without the
//! browser ever talking to GitHub itself.
//!
//! A release that changes only the web page ships the server of an earlier one,
//! which keeps reporting its own version. The release says so in its
//! [`SCOPE_ASSET`], and the probe passes it on as `server_version`: comparing
//! tags alone would offer such an update forever.
//!
//! `POST /version/refresh` runs the same probe on demand (the webui's "check
//! now" button in Settings), so a fresh answer doesn't require waiting out the
//! interval or restarting the server; back-to-back clicks inside
//! [`MANUAL_COOLDOWN`] reuse the last answer instead of hammering GitHub.
//!
//! Opt-out: `CCTUI_UPDATE_CHECK=0` (or `false`/`off`) disables the probe; an
//! air-gapped deployment then simply never reports a newer version.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::sync::RwLock;

pub use cctui_proto::api::version::ReleaseNote;

const RELEASES_URL: &str = "https://api.github.com/repos/DorskFR/cctui/releases";
/// How many releases newer than the running build are kept for the changelog.
pub const MAX_NOTES: usize = 10;
const INITIAL_DELAY: Duration = Duration::from_secs(15);
const INTERVAL: Duration = Duration::from_hours(6);
/// Shortest gap between two probes; an on-demand refresh inside this window
/// serves the answer already recorded.
pub const MANUAL_COOLDOWN: Duration = Duration::from_mins(1);

/// Release asset naming the server version a release contains.
const SCOPE_ASSET: &str = "release-scope.json";

/// The newest release seen upstream, only kept when newer than [`CURRENT`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatestRelease {
    pub version: String,
    pub url: String,
    /// The version its server reports. `None` when the release does not say.
    pub server_version: Option<String>,
}

impl LatestRelease {
    /// What the server reports once this release is deployed.
    #[must_use]
    pub fn serves(&self) -> &str {
        self.server_version.as_deref().unwrap_or(&self.version)
    }
}

#[derive(Default)]
pub struct UpdateCheck {
    latest: RwLock<Option<LatestRelease>>,
    /// Releases strictly newer than the running build, newest first.
    notes: RwLock<Vec<ReleaseNote>>,
    /// When the last probe answered — gates on-demand refreshes.
    probed_at: RwLock<Option<Instant>>,
}

const CURRENT: &str = env!("CARGO_PKG_VERSION");

impl UpdateCheck {
    #[must_use]
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The newest upstream release if it is strictly newer than this build.
    pub async fn newer(&self) -> Option<LatestRelease> {
        self.latest.read().await.clone()
    }

    /// Release notes of every release newer than this build, newest first.
    pub async fn notes(&self) -> Vec<ReleaseNote> {
        self.notes.read().await.clone()
    }

    /// Record a single candidate; kept only when strictly newer than the
    /// running build. Convenience over [`Self::record_all`] for one release
    /// without notes.
    #[cfg(test)]
    pub async fn record(&self, tag: &str, url: String) {
        self.record_all(vec![GithubRelease {
            tag_name: tag.to_owned(),
            html_url: url,
            body: None,
            published_at: None,
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        }])
        .await;
    }

    /// Record a probe answer: the newest published release becomes
    /// `latest` when strictly newer than the running build, and every newer
    /// release is kept as a note (newest first, at most [`MAX_NOTES`]).
    pub async fn record_all(&self, releases: Vec<GithubRelease>) {
        let notes = newer_notes(CURRENT, releases);
        let latest = notes.first().map(|n| LatestRelease {
            version: n.version.clone(),
            url: n.url.clone(),
            server_version: None,
        });
        *self.latest.write().await = latest;
        *self.notes.write().await = notes;
        *self.probed_at.write().await = Some(Instant::now());
    }

    /// Ask GitHub, and the newest release which server it contains.
    async fn probe(&self, http: &reqwest::Client) -> Result<(), String> {
        let releases = fetch_releases(http, RELEASES_URL).await?;
        let scopes = scope_urls(&releases);
        self.record_all(releases).await;
        let Some(latest) = self.newer().await else { return Ok(()) };
        if let Some(url) = scopes.get(&latest.version)
            && let Some(server_version) = fetch_scope(http, url).await
        {
            self.record_server_version(&latest.version, server_version).await;
        }
        Ok(())
    }

    async fn record_server_version(&self, release: &str, server_version: String) {
        if let Some(latest) = self.latest.write().await.as_mut().filter(|l| l.version == release) {
            latest.server_version = Some(server_version);
        }
    }

    /// Probe now unless the last answer is younger than [`MANUAL_COOLDOWN`].
    ///
    /// `Ok(true)` means GitHub was queried, `Ok(false)` that the recorded
    /// answer was reused; either way [`Self::newer`] is current afterwards.
    pub async fn refresh(&self, http: &reqwest::Client) -> Result<bool, String> {
        if self.probed_at.read().await.is_some_and(|at| at.elapsed() < MANUAL_COOLDOWN) {
            return Ok(false);
        }
        self.probe(http).await?;
        Ok(true)
    }
}

/// `CCTUI_UPDATE_CHECK` — enabled unless explicitly turned off.
#[must_use]
pub fn enabled_from_env() -> bool {
    !matches!(
        std::env::var("CCTUI_UPDATE_CHECK")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// The subset of a GitHub release the probe reads.
#[derive(Deserialize, Debug, Clone)]
pub struct GithubRelease {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GithubAsset>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct GithubAsset {
    pub name: String,
    pub browser_download_url: String,
}

/// The [`SCOPE_ASSET`] of each release, by version.
fn scope_urls(releases: &[GithubRelease]) -> std::collections::HashMap<String, String> {
    releases
        .iter()
        .filter_map(|r| {
            let asset = r.assets.iter().find(|a| a.name == SCOPE_ASSET)?;
            Some((bare(&r.tag_name).to_owned(), asset.browser_download_url.clone()))
        })
        .collect()
}

fn bare(tag: &str) -> &str {
    tag.trim().trim_start_matches('v')
}

async fn fetch_scope(http: &reqwest::Client, url: &str) -> Option<String> {
    let resp = http
        .get(url)
        .header("User-Agent", format!("cctui/{CURRENT}"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    server_version_of(&resp.error_for_status().ok()?.text().await.ok()?)
}

/// The server version a [`SCOPE_ASSET`] names; `None` for one that predates the field.
fn server_version_of(scope: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Scope {
        server_version: Option<String>,
    }
    serde_json::from_str::<Scope>(scope).ok()?.server_version.filter(|v| !v.is_empty())
}

/// Published (non-draft, non-prerelease) releases strictly newer than
/// `current`, sorted newest first and capped at [`MAX_NOTES`]. Pure so the
/// filtering is unit-testable without a network.
#[must_use]
pub fn newer_notes(current: &str, releases: Vec<GithubRelease>) -> Vec<ReleaseNote> {
    let mut notes: Vec<ReleaseNote> = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let version = bare(&r.tag_name).to_owned();
            is_newer(current, &version).then(|| ReleaseNote {
                version,
                url: r.html_url,
                body: r.body.unwrap_or_default().trim().to_owned(),
                published_at: r.published_at,
            })
        })
        .collect();
    notes.sort_by(|a, b| {
        if is_newer(&a.version, &b.version) {
            std::cmp::Ordering::Greater
        } else if is_newer(&b.version, &a.version) {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    });
    notes.dedup_by(|a, b| a.version == b.version);
    notes.truncate(MAX_NOTES);
    notes
}

/// Long-running probe; spawn once per process.
pub async fn task(check: Arc<UpdateCheck>, http: reqwest::Client) {
    tokio::time::sleep(INITIAL_DELAY).await;
    loop {
        match check.probe(&http).await {
            Ok(()) => {
                if let Some(l) = check.newer().await {
                    tracing::info!(current = CURRENT, latest = %l.version, "newer cctui release available");
                } else {
                    tracing::debug!(current = CURRENT, "cctui is up to date");
                }
            }
            Err(e) => tracing::debug!("update check failed: {e}"),
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

/// The newest page of releases plus the one marked latest: enough betas in a
/// row push the newest stable release off the page.
async fn fetch_releases(http: &reqwest::Client, url: &str) -> Result<Vec<GithubRelease>, String> {
    let page = fetch_json::<Vec<GithubRelease>>(http, &format!("{url}?per_page=30")).await?;
    let mut releases = page.ok_or("github does not know the repository")?;
    let latest = fetch_json::<GithubRelease>(http, &format!("{url}/latest")).await?;
    releases.extend(latest.filter(|l| releases.iter().all(|r| r.tag_name != l.tag_name)));
    Ok(releases)
}

/// `None` for a 404, which `/latest` answers while no stable release exists.
async fn fetch_json<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
) -> Result<Option<T>, String> {
    let resp = http
        .get(url)
        .header("User-Agent", format!("cctui/{CURRENT}"))
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("github returned {}", resp.status()));
    }
    resp.json::<T>().await.map(Some).map_err(|e| e.to_string())
}

/// Parse `a.b.c[-pre]` into numeric components; anything unparsable is 0.
fn parts(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("")
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// Strictly newer, comparing dotted numeric components (missing = 0). A release
/// is newer than its own betas.
#[must_use]
pub fn is_newer(current: &str, candidate: &str) -> bool {
    let (cur, cand) = (parts(current), parts(candidate));
    let len = cur.len().max(cand.len());
    for idx in 0..len {
        let have = cur.get(idx).copied().unwrap_or(0);
        let want = cand.get(idx).copied().unwrap_or(0);
        if want != have {
            return want > have;
        }
    }
    is_prerelease(current) && !is_prerelease(candidate)
}

fn is_prerelease(v: &str) -> bool {
    v.split('+').next().unwrap_or("").contains('-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_dotted_versions() {
        assert!(is_newer("0.7.296", "0.7.297"));
        assert!(is_newer("0.7.296", "v0.8.0"));
        assert!(is_newer("0.7.296", "1.0"));
        assert!(!is_newer("0.7.296", "0.7.296"));
        assert!(!is_newer("0.7.296", "0.7.295"));
        assert!(!is_newer("0.7.296", "v0.7.296"));
        assert!(!is_newer("0.7.296", "garbage"));
        assert!(is_newer("0.7.296", "0.7.297-rc1"));
        assert!(!is_newer("0.7.10", "0.7.9"));
        assert!(is_newer("0.36.0-beta.57", "v0.36.0"), "a stable follows its betas");
        assert!(!is_newer("0.36.0", "0.36.0-beta.57"));
        assert!(!is_newer("0.36.0-beta.57", "0.36.0-beta.58"));
        assert!(!is_newer("0.36.0-beta.57", "0.35.9"));
    }

    #[tokio::test]
    async fn a_release_of_the_page_alone_names_the_server_it_carries() {
        let scope = r#"{"version":"999.0.1","prev_tag":"v999.0.0","rust":false,"modes":{},"server_version":"999.0.0"}"#;
        assert_eq!(server_version_of(scope).as_deref(), Some("999.0.0"));
        assert_eq!(server_version_of(r#"{"version":"999.0.1","rust":false}"#), None);
        assert_eq!(server_version_of("not json"), None);

        let c = UpdateCheck::default();
        c.record("v999.0.1", "u".into()).await;
        assert_eq!(c.newer().await.unwrap().serves(), "999.0.1", "a silent release serves its tag");
        c.record_server_version("999.0.2", "1.0.0".into()).await;
        assert_eq!(c.newer().await.unwrap().serves(), "999.0.1", "an answer about another release");
        c.record_server_version("999.0.1", "999.0.0".into()).await;
        assert_eq!(c.newer().await.unwrap().serves(), "999.0.0");
    }

    #[test]
    fn finds_the_scope_of_each_release() {
        let asset = |name: &str| GithubAsset {
            name: name.into(),
            browser_download_url: format!("https://example/{name}"),
        };
        let with = GithubRelease {
            assets: vec![asset("SHA256SUMS"), asset(SCOPE_ASSET)],
            ..rel("v1.0.1", "")
        };
        let urls = scope_urls(&[with, rel("v1.0.0", "")]);
        assert_eq!(
            urls.get("1.0.1").map(String::as_str),
            Some("https://example/release-scope.json")
        );
        assert_eq!(urls.len(), 1);
    }

    #[tokio::test]
    async fn record_keeps_only_newer() {
        let c = UpdateCheck::default();
        c.record("v0.0.1", "u".into()).await;
        assert_eq!(c.newer().await, None);
        c.record("v999.0.0", "u".into()).await;
        assert_eq!(c.newer().await.map(|l| l.version), Some("999.0.0".into()));
        // A later, older answer clears it (release rolled back / API glitch).
        c.record("v0.0.1", "u".into()).await;
        assert_eq!(c.newer().await, None);
    }

    fn rel(tag: &str, body: &str) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            html_url: format!("https://example/{tag}"),
            body: Some(body.into()),
            published_at: Some("2026-09-04T00:00:00Z".into()),
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        }
    }

    #[test]
    fn newer_notes_filters_sorts_and_caps() {
        let mut releases = vec![
            rel("v0.7.300", "old"),
            rel("v0.7.302", "b"),
            rel("v0.7.305", " c \n"),
            rel("v0.7.303", "a"),
            GithubRelease { draft: true, ..rel("v0.7.306", "draft") },
            GithubRelease { prerelease: true, ..rel("v0.7.307", "rc") },
            rel("v0.7.303", "dup"),
        ];
        releases.push(GithubRelease { body: None, ..rel("v0.7.304", "") });
        let notes = newer_notes("0.7.301", releases);
        let versions: Vec<&str> = notes.iter().map(|n| n.version.as_str()).collect();
        assert_eq!(versions, ["0.7.305", "0.7.304", "0.7.303", "0.7.302"]);
        assert_eq!(notes[0].body, "c");
        assert_eq!(notes[1].body, "");

        let many: Vec<GithubRelease> =
            (1..=MAX_NOTES + 5).map(|i| rel(&format!("v1.0.{i}"), "x")).collect();
        assert_eq!(newer_notes("0.0.1", many).len(), MAX_NOTES);
        assert!(newer_notes("999.0.0", vec![rel("v1.0.0", "x")]).is_empty());
    }

    #[tokio::test]
    async fn record_all_sets_latest_from_the_newest_note() {
        let c = UpdateCheck::default();
        c.record_all(vec![rel("v999.0.1", "n1"), rel("v999.0.2", "n2"), rel("v0.0.1", "old")])
            .await;
        assert_eq!(c.newer().await.map(|l| l.version), Some("999.0.2".into()));
        assert_eq!(c.notes().await.len(), 2);
        c.record_all(vec![rel("v0.0.1", "old")]).await;
        assert_eq!(c.newer().await, None);
        assert!(c.notes().await.is_empty());
    }

    #[tokio::test]
    async fn a_stable_release_behind_a_page_of_betas_is_still_offered() {
        use axum::routing::get;
        let release = |tag: String, prerelease: bool| {
            let url = format!("https://example/{tag}");
            serde_json::json!({"tag_name": tag, "html_url": url, "prerelease": prerelease})
        };
        let betas: Vec<_> =
            (1..=30).rev().map(|n| release(format!("v999.1.0-beta.{n}"), true)).collect();
        let stable = release("v999.0.0".into(), false);
        let (listed, marked) = (stable.clone(), stable.clone());
        let app = axum::Router::new()
            .route("/releases", get(move || async move { axum::Json(betas) }))
            .route("/releases/latest", get(move || async move { axum::Json(stable) }))
            .route("/both", get(move || async move { axum::Json([listed]) }))
            .route("/both/latest", get(move || async move { axum::Json(marked) }))
            .route("/none", get(|| async { axum::Json(serde_json::json!([])) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::build_http_client();

        let c = UpdateCheck::default();
        c.record_all(fetch_releases(&http, &format!("{base}/releases")).await.unwrap()).await;
        assert_eq!(c.newer().await.map(|l| l.version), Some("999.0.0".into()));
        let both = fetch_releases(&http, &format!("{base}/both")).await.unwrap();
        assert_eq!(both.len(), 1, "a release on the page is not listed twice");
        let none = fetch_releases(&http, &format!("{base}/none")).await.unwrap();
        assert!(none.is_empty(), "no stable release yet is no failure");
        server.abort();
    }

    #[tokio::test]
    async fn manual_refresh_reuses_a_fresh_answer() {
        let c = UpdateCheck::default();
        // A recorded answer stamps the probe clock, so an immediate on-demand
        // refresh serves it instead of reaching for the network.
        c.record("v999.0.0", "u".into()).await;
        assert_eq!(c.refresh(&crate::build_http_client()).await, Ok(false));
        assert_eq!(c.newer().await.map(|l| l.version), Some("999.0.0".into()));
    }
}
