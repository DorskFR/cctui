//! Every small catalog, and every way an upstream reports or omits a token count.

use super::*;
use serde_json::{Value, json};

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The entry with the very id asked for prices a model, else the first with the same last segment
/// in any case. One without any rate has no price; a rate it lacks counts nothing. Every catalog
/// of up to 2 entries.
#[test]
fn a_model_is_priced_by_its_own_entry_or_its_bare_name() {
    let rates = [
        (json!({}), None),
        (json!({"price_input_per_mtok": "3"}), None),
        (json!({"price_input_per_mtok": 3}), Some((3.0, 0.0, 0.0))),
        (json!({"price_cached_input_per_mtok": 0.5}), Some((0.0, 0.5, 0.0))),
        (json!({"price_output_per_mtok": 0}), Some((0.0, 0.0, 0.0))),
        (
            json!({"price_input_per_mtok": 1, "price_cached_input_per_mtok": 2, "price_output_per_mtok": 4}),
            Some((1.0, 2.0, 4.0)),
        ),
    ];
    let mut entries = vec![(json!({"price_input_per_mtok": 9}), "", Some((9.0, 0.0, 0.0)))];
    for id in ["a/k", "k", "b/K", "x/other"] {
        for (rate, price) in &rates {
            let mut entry = rate.clone();
            entry["model"] = json!(id);
            entries.push((entry, id, *price));
        }
    }
    let mut catalogs = vec![Vec::new()];
    catalogs.extend(entries.iter().map(|e| vec![e]));
    catalogs.extend(entries.iter().flat_map(|a| entries.iter().map(move |b| vec![a, b])));
    let last = |id: &str| id.split('/').next_back().map(str::to_lowercase);
    let mut cases = 0;
    for catalog in &catalogs {
        let stored = Value::Array(catalog.iter().map(|(entry, ..)| entry.clone()).collect());
        for asked in ["a/k", "k", " k ", "K", "c/d/k", "kk", "other", "", " "] {
            cases += 1;
            let id = asked.trim();
            let named = catalog.iter().filter(|(_, m, _)| !m.is_empty() && !id.is_empty());
            let best = named
                .filter(|(_, m, _)| last(m) == last(id))
                .min_by_key(|(_, m, _)| usize::from(*m != id));
            let got = price_for_model(Some(&stored), asked);
            let got = got.map(|p| (p.input, p.cached_input, p.output));
            assert_eq!(got, best.and_then(|(.., price)| *price), "{asked:?} in {stored}");
        }
    }
    for no_catalog in [None, Some(Value::Null), Some(json!({"model": "k"}))] {
        assert_eq!(price_for_model(no_catalog.as_ref(), "k"), None);
    }
    searched(cases + 3);
}

/// Each kind of token costs its own rate per million; a tally of an unnamed, unknown or unpriced
/// model costs nothing and leaves the others alone.
#[test]
fn a_tally_costs_the_sum_of_its_tokens() {
    const MILLION: i64 = 1_000_000;
    let catalog = json!([
        {"model": "a/k", "price_input_per_mtok": 1, "price_cached_input_per_mtok": 8, "price_output_per_mtok": 64},
        {"model": "free"},
    ]);
    let mut cases = 0;
    for code in 0..64 {
        let [input, cached_input, output] =
            [code % 4, code / 4 % 4, code / 16].map(|millions| millions * MILLION);
        let usage = TokenUsage { input, cached_input, output };
        let want = f64::from(i32::try_from(input + 8 * cached_input + 64 * output).unwrap()) / 1e6;
        assert_eq!(usage.is_empty(), code == 0);
        for (names, counted) in [
            (vec![], 0.0_f64),
            (vec![Some("k")], 1.0),
            (vec![None, Some("k"), Some("free"), Some("a/k"), Some("ghost")], 2.0),
        ] {
            cases += 1;
            let rows: Vec<_> = names.iter().map(|n| (n.map(str::to_owned), usage)).collect();
            let got = tallies_cost_usd(Some(&catalog), &rows);
            assert!(counted.mul_add(-want, got).abs() < 1e-9, "{usage:?} {names:?}: {got}");
        }
    }
    searched(cases);
}

/// Bodies that all carry `last` as the final tally: whole, or streamed after other chunks.
fn bodies(last: &Value, earlier: &Value, silent: &Value) -> [String; 4] {
    [
        last.to_string(),
        format!("data: {last}\n\ndata: [DONE]\n\n"),
        format!("data: {earlier}\r\n\r\ndata: {last}\r\n\r\ndata: {silent}\r\n\r\n"),
        format!("event: x\ndata:{silent}\n\ndata: {{cut\n\ndata:{earlier}\n\ndata:{last}"),
    ]
}

fn with(fields: &[(&str, Option<i64>)]) -> Value {
    let mut out = json!({"other": 1});
    for (name, value) in fields {
        if let Some(value) = value {
            out[name] = json!(value);
        }
    }
    out
}

/// A whole number from 0 up; a negative or absent one is nothing.
fn count(n: Option<i64>) -> i64 {
    n.unwrap_or(0).max(0)
}

/// Fireworks: the last tally counts, a readable header over it; the cached share is part of the
/// prompt and never more than it. Nothing reported is `None`. Every mix of absent, zero,
/// negative and too large counts.
#[test]
fn a_fireworks_response_reports_its_last_tally() {
    let mut cases = 0;
    let earlier = json!({"id": "old", "usage": {"prompt_tokens": 9, "completion_tokens": 9}});
    let silent = json!({"id": "x", "usage": null});
    for prompt in [None, Some(0), Some(100), Some(-5)] {
        for cached in [None, Some(30), Some(130), Some(-1)] {
            for output in [None, Some(0), Some(7), Some(-1)] {
                let mut usage = with(&[("prompt_tokens", prompt), ("completion_tokens", output)]);
                usage["prompt_tokens_details"] = with(&[("cached_tokens", cached)]);
                let last = json!({"id": "new", "usage": usage});
                let read = prompt.is_some() || output.is_some();
                let texts = bodies(&last, &earlier, &silent);
                // Without a count of its own, the last chunk does not hide the earlier one.
                for text in if read { &texts[..] } else { &texts[..2] } {
                    for (prompt_header, sent_prompt) in
                        [(None, None), (Some(" 120 "), Some(120)), (Some("-1"), None)]
                    {
                        for (cached_header, sent_cached) in
                            [(None, None), (Some("90"), Some(90)), (Some("x"), None)]
                        {
                            cases += 1;
                            let total = count(sent_prompt.or(prompt));
                            let own = if read { cached } else { None };
                            let cached_input = count(sent_cached.or(own)).min(total);
                            let input = total - cached_input;
                            let want = TokenUsage { input, cached_input, output: count(output) };
                            let id = read.then(|| "new".to_owned());
                            let want = (input + cached_input + want.output > 0)
                                .then_some(CapturedUsage { message_id: id, usage: want });
                            let got = parse_fireworks_usage(
                                text.as_bytes(),
                                prompt_header,
                                cached_header,
                            );
                            assert_eq!(got, want, "{prompt_header:?} {cached_header:?} {text}");
                        }
                    }
                }
            }
        }
    }
    for nothing in ["", "not json", "{}", "[]", r#"{"usage":null}"#, "data:\n\ndata: [DONE]\n\n"] {
        cases += 1;
        assert_eq!(parse_fireworks_usage(nothing.as_bytes(), None, None), None, "{nothing}");
    }
    searched(cases);
}

/// Gemini: the last chunk with a tally counts, streamed as events or as one array; tool prompts are prompt, thoughts are output, the
/// cached share is part of the prompt and never more than it.
#[test]
fn a_gemini_response_reports_its_last_tally() {
    let mut cases = 0;
    let earlier = json!({"responseId": "old", "usageMetadata": {"promptTokenCount": 9}});
    let silent = json!({"responseId": "x", "candidates": []});
    for prompt in [None, Some(0), Some(100), Some(-5)] {
        for tools in [None, Some(10), Some(-1)] {
            for cached in [None, Some(30), Some(130), Some(-1)] {
                for said in [None, Some(7), Some(-1)] {
                    for thought in [None, Some(50), Some(-1)] {
                        let meta = with(&[
                            ("promptTokenCount", prompt),
                            ("toolUsePromptTokenCount", tools),
                            ("cachedContentTokenCount", cached),
                            ("candidatesTokenCount", said),
                            ("thoughtsTokenCount", thought),
                            ("totalTokenCount", Some(999)),
                        ]);
                        let last = json!({"responseId": "new", "usageMetadata": meta});
                        let total = count(prompt) + count(tools);
                        let cached_input = count(cached).min(total);
                        let usage = TokenUsage {
                            input: total - cached_input,
                            cached_input,
                            output: count(said) + count(thought),
                        };
                        let want = (total + usage.output > 0)
                            .then(|| CapturedUsage { message_id: Some("new".to_owned()), usage });
                        let mut texts = bodies(&last, &earlier, &silent).to_vec();
                        texts.push(json!([earlier, last, silent]).to_string());
                        for text in texts {
                            cases += 1;
                            assert_eq!(parse_gemini_usage(text.as_bytes()), want, "{text}");
                        }
                    }
                }
            }
        }
    }
    for nothing in ["", "not json", "{}", "[]", "[{}]", "data: {\"candidates\":[]}\n\n"] {
        cases += 1;
        assert_eq!(parse_gemini_usage(nothing.as_bytes()), None, "{nothing}");
    }
    searched(cases);
}
