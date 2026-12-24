use std::cmp::Ordering;

use super::*;
use crate::codex_catalog::CodexModel;

const CLAUDE: [&str; 6] = ["", "low", "medium", "high", "xhigh", "max"];
const CODEX: [&str; 7] = ["", "low", "medium", "high", "xhigh", "max", "ultra"];

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Versions compare number by number, a missing number is 0, what follows `-` or `+` does not
/// count, and a version that cannot be read equals every other. Bound: every pair of versions of
/// up to three numbers out of 0, 2 and 10, with and without a suffix, and unreadable ones.
#[test]
fn versions_compare_by_their_numbers() {
    let numbers = [0_u64, 2, 10];
    let mut versions: Vec<(String, Option<[u64; 3]>)> =
        ["", "x", "1.x", "v1", "1..0", "-1"].map(|v| (v.to_owned(), None)).to_vec();
    for a in numbers {
        versions.push((format!("{a}+b-1"), Some([a, 0, 0])));
        for b in numbers {
            versions.push((format!("{a}.{b}"), Some([a, b, 0])));
            for c in numbers {
                versions.push((format!("{a}.{b}.{c}"), Some([a, b, c])));
                versions.push((format!("{a}.{b}.{c}-rc.9"), Some([a, b, c])));
            }
        }
    }
    for (a, x) in &versions {
        for (b, y) in &versions {
            let want = x.zip(*y).map_or(Ordering::Equal, |(x, y)| x.cmp(&y));
            assert_eq!(compare_versions(a, b), want, "{a} {b}");
        }
    }
    searched(versions.len().pow(2));
}

fn model(id: &str) -> CodexModel {
    CodexModel {
        id: id.into(),
        model: "unused".into(),
        display_name: id.to_uppercase(),
        description: String::new(),
        hidden: false,
        is_default: false,
        supported_efforts: vec![],
        default_effort: String::new(),
        input_modalities: vec![],
        upgrade: None,
        minimal_client_version: None,
    }
}

/// Every catalog of up to two models with ids `a` and `b`, each in one of the given shapes.
fn catalogs(shapes: &[CodexModel]) -> Vec<Vec<CodexModel>> {
    let named = |m: &CodexModel, id: &str| CodexModel {
        id: id.into(),
        display_name: id.to_uppercase(),
        ..m.clone()
    };
    let one = shapes.iter().map(|m| vec![named(m, "a")]);
    let two = shapes.iter().flat_map(|m| shapes.iter().map(|n| vec![named(m, "a"), named(n, "b")]));
    std::iter::once(vec![]).chain(one).chain(two).collect()
}

/// A picker lists the default, then every model that is not hidden, in catalog order, a replaced
/// one marked. A model is disabled exactly when the version in use is known and older than the
/// one it needs. Bound: catalogs of up to two models in every shape, four versions in use.
#[test]
fn a_picker_lists_what_the_catalog_offers() {
    let mut shapes = vec![];
    for (hidden, upgrade) in [(false, false), (false, true), (true, false), (true, true)] {
        for min in [None, Some(""), Some("1.9"), Some("1.10"), Some("1.11"), Some("odd")] {
            shapes.push(CodexModel {
                hidden,
                upgrade: upgrade.then(|| "next".into()),
                minimal_client_version: min.map(Into::into),
                ..model("")
            });
        }
    }
    let mut cases = 0;
    for models in catalogs(&shapes) {
        for client in [None, Some(""), Some("1.10"), Some("odd")] {
            cases += 1;
            let catalog = CodexModelCatalog {
                models: models.clone(),
                client_version: client.map(Into::into),
            };
            let mut want = vec![ModelOption::plain("", "Default")];
            want.extend(models.iter().filter(|m| !m.hidden).map(|m| {
                let needs = m.minimal_client_version.clone().filter(|v| !v.is_empty());
                let disabled = client == Some("1.10") && needs.as_deref() == Some("1.11");
                let suffix = if m.upgrade.is_some() { " (superseded)" } else { "" };
                ModelOption {
                    v: m.id.clone(),
                    label: format!("{}{suffix}", m.id.to_uppercase()),
                    hint: needs.map(|version| match client {
                        Some(current) if disabled => {
                            ModelHint::Gated { version, current: current.into() }
                        }
                        _ => ModelHint::NeedsVersion { version },
                    }),
                    disabled,
                }
            }));
            assert_eq!(codex_models_for(Some(&catalog)), want, "{catalog:?}");
            assert_eq!(harness_models("gemini", Some(&catalog), "").models, want);
        }
    }
    searched(cases);
}

/// Efforts are those of the chosen model, or of the default one when none is chosen, with the
/// harness default first. When they are not known, codex shows its whole list and a harness
/// without a list of its own shows none; that harness also takes its first model for the default
/// when none is marked. Claude and opencode never look at a catalog. Bound: no catalog, and
/// catalogs of up to two models, marked or not, with zero to two efforts.
#[test]
fn efforts_come_from_the_chosen_model() {
    let mut shapes = vec![];
    for is_default in [false, true] {
        for efforts in [vec![], vec!["low"], vec!["high", "odd"]] {
            let supported_efforts = efforts.into_iter().map(Into::into).collect();
            shapes.push(CodexModel { is_default, supported_efforts, ..model("") });
        }
    }
    let known = catalogs(&shapes).into_iter().map(Some);
    let mut cases = 0;
    for models in known.chain([None]) {
        let catalog = models.map(|models| CodexModelCatalog { models, client_version: None });
        let listed: &[CodexModel] = catalog.as_ref().map_or(&[], |c| &c.models);
        for chosen in ["", "a", "b", "gone"] {
            cases += 1;
            let marked = listed.iter().find(|m| m.is_default);
            let named = listed.iter().find(|m| m.id == chosen);
            let of = |m: Option<&CodexModel>| -> Option<Vec<String>> {
                let known = m.filter(|m| !m.supported_efforts.is_empty())?;
                Some([&[String::new()], &known.supported_efforts[..]].concat())
            };
            let (for_codex, for_others) = if chosen.is_empty() {
                (of(marked), of(marked.or_else(|| listed.first())))
            } else {
                (of(named), of(named))
            };
            let efforts = |harness| harness_models(harness, catalog.as_ref(), chosen).efforts;
            let ctx = format!("{catalog:?} {chosen}");
            assert_eq!(
                efforts("codex"),
                for_codex.unwrap_or_else(|| CODEX.map(Into::into).into()),
                "{ctx}"
            );
            let without = if catalog.is_some() { vec![] } else { CLAUDE.map(Into::into).into() };
            assert_eq!(efforts("gemini"), for_others.unwrap_or(without), "{ctx}");
            assert_eq!(efforts("claude-code"), CLAUDE, "{ctx}");
            assert_eq!(efforts("opencode"), [""; 0], "{ctx}");
        }
    }
    searched(cases);
}

/// The fixed lists: codex and opencode name no model, claude and an unknown harness without a
/// catalog name the claude ones. A chosen model that no list knows is added last, pickable, once.
/// Bound: five harnesses, with no catalog and an empty one, and every model of each list.
#[test]
fn fixed_lists_and_a_model_nobody_lists() {
    let claude = ["", "haiku", "sonnet", "opus", "fable"];
    let empty = CodexModelCatalog::default();
    let mut cases = 0;
    for (harness, bare, reported) in [
        ("codex", &claude[..1], &claude[..1]),
        ("opencode", &claude[..1], &claude[..1]),
        ("claude-code", &claude[..], &claude[..]),
        ("gemini", &claude[..], &claude[..1]),
        ("", &claude[..], &claude[..1]),
    ] {
        for (catalog, want) in [(None, bare), (Some(&empty), reported)] {
            let got = harness_models(harness, catalog, "");
            assert_eq!(got.harness, harness);
            assert_eq!(got.models[0], ModelOption::plain("", "Default"));
            assert!(got.models.iter().all(|m| !m.disabled && m.hint.is_none()));
            for chosen in [&claude[..], &["retired"]].concat() {
                cases += 1;
                let ids: Vec<_> = with_current_model(got.models.clone(), chosen)
                    .iter()
                    .map(|m| (m.v.clone(), m.disabled))
                    .collect();
                let added = (!want.contains(&chosen)).then_some(chosen);
                let all = want.iter().copied().chain(added).map(|v| (v.to_owned(), false));
                assert_eq!(ids, all.collect::<Vec<_>>(), "{harness} {chosen}");
            }
        }
    }
    let labels: Vec<_> = claude_models().into_iter().map(|m| m.label).collect();
    assert_eq!(labels, ["Default", "Haiku", "Sonnet", "Opus", "Fable"]);
    let added = with_current_model(vec![], "retired");
    assert_eq!(added, [ModelOption::plain("retired", "retired")]);
    searched(cases);
}
