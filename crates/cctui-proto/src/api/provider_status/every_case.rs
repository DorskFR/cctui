use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Claude Code by its whole name, the Claude API by how its name starts, Responses and Chat
/// Completions by their whole names, Codex anywhere in the name; letter case and outer spaces do
/// not count, and one family's components never speak for another. Bound: each name bare and with
/// text before, after and around it, in three spellings, for four families.
#[test]
fn a_component_speaks_for_its_own_family_only() {
    let mut cases = 0;
    for (family, name, before, after) in [
        ("anthropic", "Claude API", false, true),
        ("anthropic", "Claude Code", false, false),
        ("openai", "Responses", false, false),
        ("openai", "Chat Completions", false, false),
        ("openai", "Codex", true, true),
        ("", "claude.ai", false, false),
        ("", "ChatGPT", false, false),
        ("", "", false, false),
    ] {
        for (pre, post) in [("", ""), ("", " Web"), ("My ", ""), ("My ", " Web")] {
            let whole = format!("{pre}{name}{post}");
            for spelled in [whole.to_uppercase(), whole.to_lowercase(), format!(" {whole}\t")] {
                for asked in ["anthropic", "openai", "fireworks", ""] {
                    cases += 1;
                    let named = (pre.is_empty() || before) && (post.is_empty() || after);
                    let want = !asked.is_empty() && asked == family && named;
                    assert_eq!(is_relevant_component(asked, &spelled), want, "{asked} {spelled}");
                }
            }
        }
    }
    searched(cases);
}

/// Four words are read, exactly as written, and rank in this order above anything else, which is
/// not known. Only the last three are worth showing. Bound: the words and their neighbours.
#[test]
fn an_indicator_is_read_literally_and_unknown_is_no_news() {
    use Indicator::{Critical, Major, Minor, Unknown};
    let ranked = [Unknown, Indicator::None, Minor, Major, Critical];
    assert!(ranked.is_sorted_by(|a, b| a < b));
    let mut cases = 0;
    for (level, word) in ranked.into_iter().zip(["unknown", "none", "minor", "major", "critical"]) {
        assert_eq!(Indicator::parse(word), level);
        assert_eq!(serde_json::to_value(level).unwrap(), word);
        assert_eq!(level.is_degraded(), ["minor", "major", "critical"].contains(&word));
        for near in [word.to_uppercase(), format!(" {word}"), word[1..].to_owned(), String::new()] {
            cases += 1;
            assert_eq!(Indicator::parse(&near), Unknown, "{near:?}");
        }
    }
    searched(cases + ranked.len());
}

/// Only the two first-party providers have a page that is polled; a compatible endpoint is
/// somebody else's. A family not polled yet has a reading that says nothing. Bound: the providers
/// there are, an unknown one and none.
#[test]
fn only_first_party_providers_have_a_page() {
    let page = |family| format!("https://status.{family}.com");
    let ids = ["anthropic", "openai", "anthropic-compatible", "openai-compatible", "google", ""];
    for id in ids {
        let first_party = matches!(id, "anthropic" | "openai");
        assert_eq!(family_of_provider(id), first_party.then_some(id));
        let url = match id {
            "anthropic" => page("claude"),
            "openai" => page("openai"),
            _ => String::new(),
        };
        assert_eq!(page_url(id), url);
        let summary = SOURCES.iter().find(|s| s.0 == id).map(|s| s.1.to_owned());
        assert_eq!(summary, first_party.then(|| url.clone() + "/api/v2/summary.json"));
        let reading = ProviderStatus::unknown(id);
        assert_eq!(
            reading,
            ProviderStatus {
                family: id.into(),
                indicator: Indicator::Unknown,
                description: String::new(),
                url,
                components: vec![],
                incidents: vec![],
                checked_at: None,
            }
        );
    }
    searched(ids.len());
}
