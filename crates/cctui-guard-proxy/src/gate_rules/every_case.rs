//! Every small rules file and every short path: a file either holds as written or is refused whole.

use super::*;
use serde_json::{Value, json};

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every list of up to `max` of the `parts`.
fn lists<'a>(parts: &[&'a str], max: usize) -> Vec<Vec<&'a str>> {
    let mut all = vec![Vec::new()];
    let mut longest = all.clone();
    for _ in 0..max {
        longest = longest
            .iter()
            .flat_map(|list| parts.iter().map(move |p| [list.as_slice(), &[*p]].concat()))
            .collect();
        all.extend_from_slice(&longest);
    }
    all
}

fn owned(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|&p| p.to_owned()).collect()
}

/// A set `x` with one host `e.com` as described, on top of no built-in.
fn host(spec: &Value) -> anyhow::Result<HostRules> {
    let file = json!({"gates": {"x": {"hosts": {"e.com": spec}}}});
    let book = RuleBook::default().layered(&file.to_string())?;
    Ok(book.get("x").unwrap().host("e.com").unwrap().clone())
}

/// A leading `{repo}` is `repos/x/y` or `repositories/x`, `*` one segment, a trailing `**` any
/// number, all else itself in any case; elsewhere those marks are refused. Every pattern of up to
/// 3 parts against every path of up to 5; the answer is where the tail begins.
#[test]
fn a_path_matches_segment_by_segment() {
    let paths: Vec<_> =
        lists(&["repos", "repositories", "a"], 5).iter().map(|p| owned(p)).collect();
    let mut cases = 0;
    for parts in lists(&["{repo}", "a", "A", "Repos", "*", "**", "a{", "}a", "a**"], 3) {
        let raw = parts.join("/");
        let holds = parts.iter().enumerate().all(|(i, p)| match *p {
            "{repo}" => i == 0,
            "**" => i + 1 == parts.len(),
            p => !p.contains(['{', '}']) && !p.contains("**"),
        });
        let parsed = PathPattern::parse(&raw);
        assert_eq!(parsed.is_ok(), holds, "{raw}");
        let Ok(pattern) = parsed else { continue };
        let spelled_out: Vec<String> = ["repos/*/*", "repositories/*"]
            .map(|spelling| raw.replace("{repo}", spelling).to_lowercase())
            .into();
        for path in &paths {
            cases += 1;
            let want = spelled_out.iter().find_map(|text| {
                let fixed = text.strip_suffix("**").unwrap_or(text);
                let words: Vec<_> = fixed.split('/').filter(|w| !w.is_empty()).collect();
                let long_enough = path.len() == words.len()
                    || (fixed.len() < text.len() && path.len() > words.len());
                let alike = words.iter().zip(path).all(|(w, p)| ["*", p.as_str()].contains(w));
                (long_enough && alike).then_some(words.len())
            });
            assert_eq!(pattern.matches(path), want, "{raw} on {path:?}");
        }
    }
    let slashes = PathPattern::parse("//a///b/").unwrap();
    assert_eq!(slashes.matches(&owned(&["a", "b"])), Some(2));
    searched(cases);
}

/// A rule is for the methods it lists, in any case and padding, `*` for all; no method, or a
/// blank one, is refused. Every list of up to 2.
#[test]
fn a_rule_is_for_the_methods_it_lists() {
    let mut cases = 0;
    for methods in lists(&["POST", " post ", "Delete", "*", " ", ""], 2) {
        let mut written = vec![json!(methods)];
        written.extend((methods.len() == 1).then(|| json!(methods[0])));
        for method in written {
            let got = host(&json!({"kind": "rest", "rest": [{"method": method, "path": "a"}]}));
            let holds = !methods.is_empty() && methods.iter().all(|m| !m.trim().is_empty());
            assert_eq!(got.is_ok(), holds, "{method}");
            let Ok(got) = got else { continue };
            for asked in ["POST", "DELETE", "PUT"] {
                cases += 1;
                let want =
                    methods.iter().any(|m| *m == "*" || m.trim().eq_ignore_ascii_case(asked));
                assert_eq!(got.rest_rules(asked, &owned(&["a"])).count(), usize::from(want));
                assert_eq!(got.rest_rules(asked, &owned(&["b"])).count(), 0);
            }
        }
    }
    searched(cases);
}

/// What a host may hold by its kind: pushes on `git`, paths on `api` and `rest`, mutations on
/// `api`. A host a set inherits keeps its rules, adds the new ones and may change its kind; a new
/// one must name it. Unset, a push is refused. Every host on every host.
#[test]
fn a_host_holds_only_what_its_kind_can() {
    let mut specs = Vec::new();
    for kind in [None, Some("api"), Some("rest"), Some("git")] {
        for push in [None, Some("refuse"), Some("unprotectedBranches")] {
            for rest in [false, true] {
                for mutation in [false, true] {
                    specs.push((kind, push, rest, mutation));
                }
            }
        }
    }
    let written = |(kind, push, rest, mutation): (Option<&str>, Option<&str>, bool, bool)| {
        let mut spec = json!({});
        if let Some(kind) = kind {
            spec["kind"] = json!(kind);
        }
        if let Some(push) = push {
            spec["push"] = json!(push);
        }
        if rest {
            spec["rest"] = json!([{"method": "POST", "path": "a"}]);
        }
        if mutation {
            spec["mutations"] = json!(["m"]);
        }
        spec
    };
    let fits = |kind, push: Option<&str>, rest: bool, mutation: bool| match kind {
        Some("api") => push.is_none(),
        Some("rest") => push.is_none() && !mutation,
        Some("git") => !rest && !mutation,
        _ => false,
    };
    let mut cases = 0;
    for base in &specs {
        let alone = host(&written(*base));
        let base_holds = fits(base.0, base.1, base.2, base.3);
        assert_eq!(alone.is_ok(), base_holds, "{base:?}");
        for own in &specs {
            cases += 1;
            let file = json!({"gates": {
                "x": {"extends": "b", "hosts": {" E.com ": written(*own)}},
                "b": {"hosts": {"e.COM": written(*base)}},
            }});
            let kind = own.0.or(base.0);
            let holds = base_holds && fits(kind, own.1, own.2 || base.2, own.3 || base.3);
            let got = RuleBook::default().layered(&file.to_string());
            assert_eq!(got.is_ok(), holds, "{own:?} on {base:?}");
            let Ok(book) = got else { continue };
            let got = book.get("x").unwrap().host("E.Com").unwrap();
            let pushes = own.1.or(base.1) == Some("unprotectedBranches");
            assert_eq!(got.push == Push::UnprotectedBranches, pushes, "{own:?} on {base:?}");
            let kinds = [("api", HostKind::Api), ("rest", HostKind::Rest), ("git", HostKind::Git)];
            assert!(kinds.contains(&(kind.unwrap(), got.kind)), "{own:?} on {base:?}");
            let rules = got.rest_rules("POST", &owned(&["a"])).count();
            assert_eq!(rules, usize::from(own.2) + usize::from(base.2));
            let mutations = usize::from(own.3) + usize::from(base.3);
            assert_eq!(got.mutation_rules("m").count(), mutations);
            assert_eq!(got.mutation_rules("M").count(), 0);
        }
    }
    searched(cases);
}

/// A check reaches the rule as written; one on a blank field is refused, and so is
/// `branchInPath` where no trailing `**` can name the branch: on another path or a mutation.
#[test]
fn a_check_needs_something_to_check() {
    let field = |f: &str| f.to_owned();
    let checks = [
        (json!(null), None, true),
        (json!("branchInPath"), Some(Check::BranchInPath), true),
        (json!({"onlyKeys": []}), Some(Check::OnlyKeys(vec![])), true),
        (json!({"onlyKeys": ["a"]}), Some(Check::OnlyKeys(vec![field("a")])), true),
        (json!({"isTrue": "a"}), Some(Check::IsTrue(field("a"))), true),
        (json!({"branchField": "a"}), Some(Check::BranchField(field("a"))), true),
        (json!({"refField": "a"}), Some(Check::RefField(field("a"))), true),
        (json!({"isTrue": ""}), None, false),
        (json!({"branchField": ""}), None, false),
        (json!({"refField": ""}), None, false),
        (json!("isTrue"), None, false),
        (json!({"unknown": "a"}), None, false),
    ];
    for (written, check, holds) in &checks {
        let in_path = *check == Some(Check::BranchInPath);
        for (path, tail) in [("a", false), ("a/*", false), ("a/**", true), ("**", true)] {
            let rule = json!({"method": "PUT", "path": path, "check": written});
            let got = host(&json!({"kind": "rest", "rest": [rule]}));
            assert_eq!(got.is_ok(), *holds && (tail || !in_path), "{written} on {path}");
            if let Ok(got) = got {
                assert_eq!(got.rest[0].check, *check);
            }
        }
        for (name, named) in [("m", true), ("", false), (" m", false), ("m ", false)] {
            let got =
                host(&json!({"kind": "api", "mutations": [{"name": name, "check": written}]}));
            assert_eq!(got.is_ok(), *holds && named && !in_path, "{written} on {name:?}");
            if let Ok(got) = got {
                assert_eq!(got.mutation_rules("m").next().unwrap().check, *check);
            }
        }
    }
    searched(checks.len() * 8);
}

/// `extends` leads from set to set to one that extends nothing, or to a built-in one, which is
/// also what a set's own name means; a set protects the branches of all on that way, and one bad
/// set refuses the file. Every way three sets, one named as a built-in, can extend each other.
#[test]
fn a_set_adds_to_all_it_extends() {
    const NAMES: [&str; 3] = ["a", "b", "noPush"];
    let options =
        [None, Some(""), Some("a"), Some("b"), Some("noPush"), Some("draftPrOnly"), Some("nope")];
    let builtin = RuleBook::builtin().unwrap();
    let mut cases = 0;
    for code in 0..7_usize.pow(3) {
        cases += 1;
        let extends = [options[code % 7], options[code / 7 % 7], options[code / 49]];
        let mut gates = json!({});
        for (name, parent) in NAMES.iter().zip(extends) {
            match parent {
                None => {}
                Some("") => gates[name] = json!({"protectedBranches": [name]}),
                Some(p) => gates[name] = json!({"extends": p, "protectedBranches": [name]}),
            }
        }
        let parent_of = |name: &str| NAMES.iter().position(|n| *n == name).and_then(|i| extends[i]);
        // The sets on the way, and whether it ends at a built-in one; `None` when it has no end.
        let way = |name: &'static str| {
            let mut on_it = vec![name];
            while on_it.len() <= NAMES.len() {
                let last = on_it[on_it.len() - 1];
                match parent_of(last)? {
                    "" => return Some((on_it, false)),
                    p if p != last && parent_of(p).is_some() => on_it.push(p),
                    p => return ["noPush", "draftPrOnly"].contains(&p).then_some((on_it, true)),
                }
            }
            None
        };
        let written = || NAMES.into_iter().filter(|n| parent_of(n).is_some());
        let got = builtin.layered(&json!({"gates": gates}).to_string());
        assert_eq!(got.is_ok(), written().all(|n| way(n).is_some()), "{gates}");
        let Ok(book) = got else { continue };
        for name in written() {
            let (on_it, ends_built_in) = way(name).unwrap();
            let set = book.get(name).unwrap();
            for branch in NAMES {
                assert_eq!(set.is_protected(branch), on_it.contains(&branch), "{name}: {gates}");
            }
            assert_eq!(set.is_protected("main"), ends_built_in, "{name}: {gates}");
            assert_eq!(set.host("api.github.com").is_some(), ends_built_in, "{name}: {gates}");
        }
        assert_eq!(book.get("a").is_some(), extends[0].is_some());
        assert!(book.get("noPush").is_some() && book.get("draftPrOnly").is_some());
    }
    searched(cases);
}

/// Blank, padded and reserved names, blank hosts and unknown keys at any depth are refused; a
/// branch is protected in any case and written as a ref, a blank one is none; a host is the same
/// with the final dot of a DNS name.
#[test]
fn names_are_whole_and_keys_are_known() {
    let holds = |file: &Value| RuleBook::with_file(&file.to_string()).is_ok();
    for (name, good) in
        [("x", true), ("x y", true), ("", false), (" x", false), ("x ", false), (UNENFORCED, false)]
    {
        assert_eq!(holds(&json!({"gates": {name: {}}})), good, "gate {name:?}");
    }
    for (name, good) in [("e.com", true), (" e.com ", true), ("", false), (" ", false)] {
        let file = json!({"gates": {"x": {"hosts": {name: {"kind": "rest"}}}}});
        assert_eq!(holds(&file), good, "host {name:?}");
    }
    let good = json!({"gates": {"x": {"hosts": {"e.com": {
        "kind": "api",
        "rest": [{"method": "PUT", "path": "a"}],
        "mutations": [{"name": "m"}],
    }}}}});
    let depths = [
        "",
        "/gates/x",
        "/gates/x/hosts/e.com",
        "/gates/x/hosts/e.com/rest/0",
        "/gates/x/hosts/e.com/mutations/0",
    ];
    assert!(holds(&good));
    for depth in depths {
        let mut bad = good.clone();
        bad.pointer_mut(depth).unwrap()["allow"] = json!(true);
        assert!(!holds(&bad), "{bad}");
    }
    assert!(!holds(&json!({})) && RuleBook::with_file("").is_err());

    let file = json!({"gates": {"x": {"protectedBranches": [" Dev ", "", " ", "dev", "refs/heads/rel/1", "refs/heads/"]}}});
    let book = RuleBook::with_file(&file.to_string()).unwrap();
    let set = book.get("x").unwrap().clone().with_protected(&owned(&["DEV", " Ops", ""]));
    assert_eq!(set.protected, ["Dev", "rel/1", "Ops"]);
    for written in ["e.com", "E.com."] {
        let file = json!({"gates": {"x": {"hosts": {written: {"kind": "rest"}}}}});
        let book = RuleBook::with_file(&file.to_string()).unwrap();
        for (asked, want) in [("e.com", true), ("e.COM.", true), ("e.com..", false), (".", false)] {
            assert_eq!(book.get("x").unwrap().host(asked).is_some(), want, "{asked} on {written}");
        }
    }
    for (branch, want) in [("dev", true), ("DEV", true), ("oPs", true), ("", false), ("de", false)]
    {
        assert_eq!(set.is_protected(branch), want, "{branch:?}");
    }
    searched(28);
}

/// The final dot of a DNS name does not take a host out of the gate.
#[test]
fn a_final_dot_does_not_leave_the_gate() {
    let book = RuleBook::builtin().unwrap();
    assert!(book.get("noPush").unwrap().host("github.com.").is_some());
}
