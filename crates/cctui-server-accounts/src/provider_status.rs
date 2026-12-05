//! Upstream incident awareness for the provider families we route to.
//!
//! Anthropic and `OpenAI` both publish a Statuspage v2 `summary.json`
//! unauthenticated. A background poller reads both at a slow cadence and keeps
//! the normalized answer in [`ProviderStatusCache`], so the request path never
//! talks to a status host: `GET /api/v1/provider-status` and the usage payloads
//! read the cache and nothing else.
//!
//! The cache has three states per family, not two. A family that has never
//! answered — or whose last fetch failed and left no earlier reading — is
//! [`Indicator::Unknown`], exactly as `account_pick` treats `usage_known`:
//! "we do not know" is never rendered as "all good", and it never blocks or
//! degrades anything. A fetch failure keeps the last good reading and only
//! stops refreshing `checked_at`, so a 500 or a timeout from the status host
//! leaves every existing behaviour unchanged.
//!
//! Scope: a reading covers only the API and CLI components listed in
//! [`RELEVANT_COMPONENTS`]. The indicator is the worst of those components,
//! not the page-wide one; an incident counts only when it names one of them,
//! or names none and is major or critical. A claude.ai or `ChatGPT` incident
//! never reaches the header, the account rows or failover.
//!
//! Politeness: each family's `ETag` is remembered and sent back as
//! `If-None-Match`, so an unchanged page costs a 304 with no body.
//!
//! ## Failover deprioritization
//!
//! Under `CCTUI_GATEWAY_OUTAGE_FAILOVER=1`, `gateway::failover` ranks a pool
//! member whose native family reads [`Indicator::Major`] or
//! [`Indicator::Critical`] behind every healthy sibling ([`routing_outage`]).
//! `Minor` and `Unknown` never move anything. A rebind the incident steered
//! lands in `session_account_rebinds` with a reason naming the family, so a
//! pool never moves a session for a cause nobody can read back.
//!
//! [`routing_outage`]: ProviderStatusCache::routing_outage

use std::sync::Arc;

use chrono::Utc;
use dashmap::DashMap;

pub use cctui_proto::api::provider_status::{
    DegradedComponent, IncidentSummary, Indicator, ProviderStatus, RELEVANT_COMPONENTS, SOURCES,
    family_of_provider, is_relevant_component, page_url,
};

const INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(10);
const INTERVAL: std::time::Duration = std::time::Duration::from_mins(1);

struct Slot {
    status: ProviderStatus,
    etag: Option<String>,
}

/// Per-family cache, written only by the poller.
#[derive(Default)]
pub struct ProviderStatusCache {
    slots: DashMap<&'static str, Slot>,
}

impl ProviderStatusCache {
    #[must_use]
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The reading for one family; `Unknown` when the poller has none.
    #[must_use]
    pub fn get(&self, family: &str) -> ProviderStatus {
        self.slots.get(family).map_or_else(|| ProviderStatus::unknown(family), |s| s.status.clone())
    }

    /// Every polled family, in a stable order.
    #[must_use]
    pub fn all(&self) -> Vec<ProviderStatus> {
        SOURCES.iter().map(|(family, ..)| self.get(family)).collect()
    }

    /// The reading for an account's provider, and only when it is worth showing:
    /// a healthy or unknown family adds nothing to an account row.
    #[must_use]
    pub fn degraded_for_provider(&self, provider: &str) -> Option<ProviderStatus> {
        let family = family_of_provider(provider)?;
        let status = self.get(family);
        status.indicator.is_degraded().then_some(status)
    }

    /// The incident severity routing should steer around for `family`, if any.
    ///
    /// Only a major or critical reading counts: minor is noise to a router, and
    /// unknown is not a reading.
    #[must_use]
    pub fn routing_outage(&self, family: &str) -> Option<Indicator> {
        let indicator = self.get(family).indicator;
        matches!(indicator, Indicator::Major | Indicator::Critical).then_some(indicator)
    }

    /// Seed a reading the way the poller would, for tests over fixtures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn seed(&self, status: ProviderStatus) {
        let Some((family, ..)) = SOURCES.iter().find(|(f, ..)| *f == status.family) else {
            return;
        };
        self.record(family, status, None);
    }

    fn record(&self, family: &'static str, status: ProviderStatus, etag: Option<String>) {
        self.slots.insert(family, Slot { status, etag });
    }

    /// A 304: the last reading still stands, only its freshness moved.
    fn touch(&self, family: &'static str) {
        if let Some(mut slot) = self.slots.get_mut(family) {
            slot.status.checked_at = Some(Utc::now());
        }
    }

    fn etag_of(&self, family: &str) -> Option<String> {
        self.slots.get(family).and_then(|s| s.etag.clone())
    }
}

/// Statuspage `summary.json` → one reading scoped to the family's
/// [`RELEVANT_COMPONENTS`].
///
/// Every field is optional in practice: a page that renames or drops one yields
/// a reading with that part missing, never a failure. A page with none of the
/// relevant components reads `Unknown` unless the whole page says `none`.
#[must_use]
pub fn normalize(family: &str, summary: &serde_json::Value) -> ProviderStatus {
    let status = summary.get("status");
    let page_indicator = status
        .and_then(|s| s.get("indicator"))
        .and_then(serde_json::Value::as_str)
        .map_or(Indicator::Unknown, Indicator::parse);
    let url = summary
        .get("page")
        .and_then(|p| p.get("url"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| page_url(family).to_owned());

    let mut worst: Option<Indicator> = None;
    let mut components = Vec::new();
    for c in summary.get("components").and_then(serde_json::Value::as_array).into_iter().flatten() {
        // A component group repeats its children's worst status.
        if c.get("group").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            continue;
        }
        let status = c.get("status").and_then(serde_json::Value::as_str).unwrap_or_default();
        let Some(name) = c.get("name").and_then(serde_json::Value::as_str).map(str::trim) else {
            continue;
        };
        if status.is_empty() || name.is_empty() || !is_relevant_component(family, name) {
            continue;
        }
        let level = component_indicator(status);
        worst = Some(worst.map_or(level, |w| w.max(level)));
        if level != Indicator::None {
            components.push(DegradedComponent { name: name.to_owned(), status: status.to_owned() });
        }
    }
    let mut indicator = worst.unwrap_or(if page_indicator == Indicator::None {
        Indicator::None
    } else {
        Indicator::Unknown
    });

    let mut incidents = Vec::new();
    for i in summary.get("incidents").and_then(serde_json::Value::as_array).into_iter().flatten() {
        let Some(name) = i.get("name").and_then(serde_json::Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let impact = i.get("impact").and_then(serde_json::Value::as_str).unwrap_or("none");
        let named: Vec<&str> = i
            .get("components")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.get("name").and_then(serde_json::Value::as_str))
            .collect();
        if named.is_empty() {
            let level = Indicator::parse(impact);
            if !matches!(level, Indicator::Major | Indicator::Critical) {
                continue;
            }
            indicator = indicator.max(level);
        } else if !named.iter().any(|n| is_relevant_component(family, n)) {
            continue;
        }
        incidents.push(IncidentSummary {
            name: name.to_owned(),
            impact: impact.to_owned(),
            url: i
                .get("shortlink")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .filter(|s| !s.is_empty()),
        });
    }

    let description = if indicator == Indicator::None {
        String::new()
    } else {
        status
            .and_then(|s| s.get("description"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };

    ProviderStatus {
        family: family.to_owned(),
        indicator,
        description,
        url,
        components,
        incidents,
        checked_at: Some(Utc::now()),
    }
}

fn component_indicator(status: &str) -> Indicator {
    match status {
        "operational" => Indicator::None,
        "degraded_performance" | "under_maintenance" => Indicator::Minor,
        "partial_outage" => Indicator::Major,
        "major_outage" => Indicator::Critical,
        _ => Indicator::Unknown,
    }
}

/// `CCTUI_PROVIDER_STATUS` — enabled unless explicitly turned off, so an
/// air-gapped deployment simply reports `unknown` forever.
#[must_use]
pub fn enabled_from_env() -> bool {
    !matches!(
        std::env::var("CCTUI_PROVIDER_STATUS")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// Long-running poller; spawn once per process.
pub async fn task(cache: Arc<ProviderStatusCache>, http: reqwest::Client) {
    tokio::time::sleep(INITIAL_DELAY).await;
    loop {
        for (family, url, _) in SOURCES {
            poll_once(&cache, &http, family, url).await;
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

/// One family, one request. Swallows every failure: a status page is never
/// allowed to matter that much.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "poll_once", family = %family))]
async fn poll_once(
    cache: &ProviderStatusCache,
    http: &reqwest::Client,
    family: &'static str,
    url: &str,
) {
    let mut req = http.get(url);
    if let Some(etag) = cache.etag_of(family) {
        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!(family, "provider status fetch failed: {e}");
            return;
        }
    };
    if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
        cache.touch(family);
        return;
    }
    if !resp.status().is_success() {
        tracing::debug!(family, status = %resp.status(), "provider status fetch rejected");
        return;
    }
    let etag =
        resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let summary: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::debug!(family, "provider status decode failed: {e}");
            return;
        }
    };
    let status = normalize(family, &summary);
    if status.indicator.is_degraded() {
        tracing::info!(family, indicator = ?status.indicator, description = %status.description, "upstream provider degraded");
    }
    cache.record(family, status, etag);
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;

    use super::*;

    const NONE: &str = include_str!("fixtures/provider_status/anthropic_none.json");
    const MINOR: &str = include_str!("fixtures/provider_status/anthropic_minor.json");
    const MAJOR: &str = include_str!("fixtures/provider_status/openai_major.json");
    const CRITICAL: &str = include_str!("fixtures/provider_status/openai_critical.json");
    const CLAUDE_AI_ONLY: &str =
        include_str!("fixtures/provider_status/anthropic_claude_ai_only.json");
    const CLAUDE_CODE_OUTAGE: &str =
        include_str!("fixtures/provider_status/anthropic_claude_code_outage.json");
    const CODEX_REVIEWS_MINOR: &str =
        include_str!("fixtures/provider_status/openai_codex_reviews_minor.json");
    const COMPONENTLESS_MAJOR: &str =
        include_str!("fixtures/provider_status/openai_componentless_major.json");
    const RESPONSES_DEGRADED: &str =
        include_str!("fixtures/provider_status/openai_responses_degraded.json");

    fn parse(raw: &str) -> serde_json::Value {
        serde_json::from_str(raw).expect("fixture is valid json")
    }

    #[test]
    fn only_a_major_or_critical_reading_is_a_routing_outage() {
        let cache = ProviderStatusCache::default();
        assert_eq!(cache.routing_outage("anthropic"), None, "unknown is not a reading");
        cache.seed(normalize("anthropic", &parse(NONE)));
        assert_eq!(cache.routing_outage("anthropic"), None);
        cache.seed(normalize("anthropic", &parse(MINOR)));
        assert_eq!(cache.routing_outage("anthropic"), None, "minor is noise to a router");
        cache.seed(normalize("openai", &parse(MAJOR)));
        assert_eq!(cache.routing_outage("openai"), Some(Indicator::Major));
        cache.seed(normalize("openai", &parse(CRITICAL)));
        assert_eq!(cache.routing_outage("openai"), Some(Indicator::Critical));
        assert_eq!(cache.routing_outage("fireworks"), None, "an unpolled family is unknown");
    }

    #[test]
    fn operational_summary_maps_to_none_with_no_noise() {
        let s = normalize("anthropic", &parse(NONE));
        assert_eq!(s.indicator, Indicator::None);
        assert!(!s.indicator.is_degraded());
        assert_eq!(s.description, "", "a healthy reading says nothing");
        assert_eq!(s.url, "https://status.claude.com");
        assert!(s.components.is_empty(), "operational components are not listed");
        assert!(s.incidents.is_empty());
    }

    #[test]
    fn minor_summary_names_the_degraded_component_and_incident() {
        let s = normalize("anthropic", &parse(MINOR));
        assert_eq!(s.indicator, Indicator::Minor);
        assert_eq!(
            s.components,
            vec![DegradedComponent {
                name: "Claude API (api.anthropic.com)".to_owned(),
                status: "degraded_performance".to_owned(),
            }]
        );
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.incidents[0].impact, "minor");
        assert_eq!(s.incidents[0].url.as_deref(), Some("https://stspg.io/abc123"));
    }

    #[test]
    fn major_summary_lists_only_relevant_non_operational_components() {
        let s = normalize("openai", &parse(MAJOR));
        assert_eq!(s.indicator, Indicator::Major);
        let names: Vec<&str> = s.components.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Responses"], "Login is not the API");
        assert!(s.indicator.is_degraded());
    }

    #[test]
    fn critical_summary_maps_to_critical() {
        let s = normalize("openai", &parse(CRITICAL));
        assert_eq!(s.indicator, Indicator::Critical);
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.incidents[0].impact, "critical");
    }

    #[test]
    fn a_claude_ai_only_incident_is_not_an_api_reading() {
        let s = normalize("anthropic", &parse(CLAUDE_AI_ONLY));
        assert_eq!(s.indicator, Indicator::None);
        assert!(s.components.is_empty());
        assert!(s.incidents.is_empty(), "a major incident naming only claude.ai is dropped");
        assert_eq!(s.description, "");
        let cache = ProviderStatusCache::default();
        cache.seed(s);
        assert_eq!(cache.routing_outage("anthropic"), None);
        assert!(cache.degraded_for_provider("anthropic").is_none());
    }

    #[test]
    fn a_claude_code_partial_outage_is_a_major_routing_outage() {
        let s = normalize("anthropic", &parse(CLAUDE_CODE_OUTAGE));
        assert_eq!(s.indicator, Indicator::Major);
        assert_eq!(
            s.components,
            vec![DegradedComponent {
                name: "Claude Code".to_owned(),
                status: "partial_outage".to_owned(),
            }]
        );
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.description, "Partial System Outage");
        let cache = ProviderStatusCache::default();
        cache.seed(s);
        assert_eq!(cache.routing_outage("anthropic"), Some(Indicator::Major));
        assert!(cache.degraded_for_provider("anthropic").is_some());
    }

    #[test]
    fn a_componentless_minor_incident_is_dropped() {
        let s = normalize("openai", &parse(CODEX_REVIEWS_MINOR));
        assert_eq!(s.indicator, Indicator::None);
        assert!(s.components.is_empty());
        assert!(s.incidents.is_empty());
        assert_eq!(s.description, "");
        let cache = ProviderStatusCache::default();
        cache.seed(s);
        assert!(cache.degraded_for_provider("openai").is_none());
    }

    #[test]
    fn a_componentless_major_incident_lifts_the_family() {
        let s = normalize("openai", &parse(COMPONENTLESS_MAJOR));
        assert_eq!(s.indicator, Indicator::Major);
        assert!(s.components.is_empty());
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.incidents[0].impact, "major");
        let cache = ProviderStatusCache::default();
        cache.seed(s);
        assert_eq!(cache.routing_outage("openai"), Some(Indicator::Major));
    }

    #[test]
    fn a_degraded_responses_component_reads_minor() {
        let s = normalize("openai", &parse(RESPONSES_DEGRADED));
        assert_eq!(s.indicator, Indicator::Minor);
        let names: Vec<&str> = s.components.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Responses"]);
        assert_eq!(s.incidents.len(), 1);
        assert_eq!(s.description, "Partial System Degradation");
        let cache = ProviderStatusCache::default();
        cache.seed(s);
        assert_eq!(cache.routing_outage("openai"), None);
        assert!(cache.degraded_for_provider("openai").is_some());
    }

    #[test]
    fn worst_relevant_component_sets_the_indicator() {
        let page = |status: &str| {
            serde_json::json!({
                "status": {"indicator": "minor", "description": "x"},
                "components": [
                    {"name": "claude.ai", "status": "major_outage"},
                    {"name": "CLAUDE API (api.anthropic.com)", "status": "operational"},
                    {"name": "Claude Code", "status": status}
                ]
            })
        };
        let cases = [
            ("operational", Indicator::None),
            ("degraded_performance", Indicator::Minor),
            ("under_maintenance", Indicator::Minor),
            ("partial_outage", Indicator::Major),
            ("major_outage", Indicator::Critical),
        ];
        for (status, want) in cases {
            assert_eq!(normalize("anthropic", &page(status)).indicator, want, "{status}");
        }
    }

    #[test]
    fn a_page_without_relevant_components_is_unknown_unless_all_clear() {
        let page = |indicator: &str| {
            serde_json::json!({
                "status": {"indicator": indicator, "description": "x"},
                "components": [{"name": "ChatGPT", "status": "operational"}]
            })
        };
        assert_eq!(normalize("openai", &page("minor")).indicator, Indicator::Unknown);
        assert_eq!(normalize("openai", &page("none")).indicator, Indicator::None);
    }

    #[test]
    fn relevant_components_match_case_insensitively() {
        assert!(is_relevant_component("anthropic", "Claude API (api.anthropic.com)"));
        assert!(is_relevant_component("anthropic", "claude api"));
        assert!(is_relevant_component("anthropic", "claude code"));
        assert!(!is_relevant_component("anthropic", "Claude Code Web"));
        assert!(!is_relevant_component("anthropic", "claude.ai"));
        assert!(is_relevant_component("openai", "Chat Completions"));
        assert!(is_relevant_component("openai", "responses"));
        assert!(is_relevant_component("openai", "Codex in ChatGPT Desktop"));
        assert!(is_relevant_component("openai", "CODEX CLI"));
        assert!(!is_relevant_component("openai", "Login"));
        assert!(!is_relevant_component("openai", "Claude Code"));
        assert!(!is_relevant_component("fireworks", "Responses"));
    }

    #[test]
    fn component_groups_are_not_repeated_as_components() {
        let summary = serde_json::json!({
            "status": {"indicator": "major", "description": "Partial outage"},
            "components": [
                {"name": "API", "status": "major_outage", "group": true},
                {"name": "Responses", "status": "major_outage", "group": false}
            ]
        });
        let s = normalize("openai", &summary);
        assert_eq!(s.components.len(), 1);
        assert_eq!(s.components[0].name, "Responses");
    }

    #[test]
    fn an_unrecognized_indicator_is_unknown_not_healthy() {
        let summary = serde_json::json!({"status": {"indicator": "sideways"}});
        assert_eq!(normalize("anthropic", &summary).indicator, Indicator::Unknown);
        let empty = serde_json::json!({});
        let s = normalize("anthropic", &empty);
        assert_eq!(s.indicator, Indicator::Unknown);
        // The page url still comes from the family, so a badge can link out.
        assert_eq!(s.url, "https://status.claude.com");
    }

    #[test]
    fn an_empty_cache_answers_unknown_for_every_family() {
        let cache = ProviderStatusCache::default();
        let all = cache.all();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|s| s.indicator == Indicator::Unknown));
        assert!(all.iter().all(|s| s.checked_at.is_none()));
        assert_eq!(cache.get("anthropic").url, "https://status.claude.com");
        assert!(cache.degraded_for_provider("anthropic").is_none());
    }

    #[test]
    fn only_first_party_providers_inherit_a_family_incident() {
        let cache = ProviderStatusCache::default();
        cache.record("anthropic", normalize("anthropic", &parse(MINOR)), None);
        assert!(cache.degraded_for_provider("anthropic").is_some());
        assert!(cache.degraded_for_provider("anthropic-compatible").is_none());
        assert!(cache.degraded_for_provider("openai-compatible").is_none());
        assert!(cache.degraded_for_provider("fireworks").is_none());
        // A healthy family is not a badge either.
        cache.record("anthropic", normalize("anthropic", &parse(NONE)), None);
        assert!(cache.degraded_for_provider("anthropic").is_none());
    }

    #[test]
    fn a_304_keeps_the_reading_and_only_moves_its_freshness() {
        let cache = ProviderStatusCache::default();
        let mut first = normalize("openai", &parse(MAJOR));
        first.checked_at =
            Some(DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z").unwrap().into());
        cache.record("openai", first.clone(), Some("\"abc\"".to_owned()));
        cache.touch("openai");
        let after = cache.get("openai");
        assert_eq!(after.indicator, first.indicator);
        assert_eq!(after.components, first.components);
        assert!(after.checked_at > first.checked_at);
        assert_eq!(cache.etag_of("openai").as_deref(), Some("\"abc\""));
    }

    #[test]
    fn touching_a_family_with_no_reading_is_a_no_op() {
        let cache = ProviderStatusCache::default();
        cache.touch("anthropic");
        assert_eq!(cache.get("anthropic").indicator, Indicator::Unknown);
    }

    #[test]
    fn every_source_has_a_page_url() {
        for (family, summary, page) in SOURCES {
            assert!(summary.ends_with("/api/v2/summary.json"), "{family}");
            assert_eq!(page_url(family), *page);
        }
        assert_eq!(page_url("nope"), "");
    }
}
