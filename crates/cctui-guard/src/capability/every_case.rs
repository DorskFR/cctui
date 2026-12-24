//! Every way three capabilities can require each other, and every two layers defining one.

use super::*;

const NAMES: [&str; 3] = ["a:x", "b:x", "c:x"];

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The names whose bit is set.
fn some_of(bits: usize) -> Vec<String> {
    let chosen = NAMES.iter().enumerate().filter(|(i, _)| bits >> i & 1 == 1);
    chosen.map(|(_, name)| (*name).to_owned()).collect()
}

/// A step gets the binaries and hosts of what it grants and of all that requires, each capability
/// once, and nothing else; a circle or an unknown name on the way grants nothing. Every graph of
/// three capabilities, one of them perhaps not defined, under every set of grants.
#[test]
fn a_step_gets_what_its_grants_reach_and_no_more() {
    let mut cases = 0;
    for code in 0..1024 {
        let edges = [code % 8, code / 8 % 8, code / 64 % 8];
        let defined = if code < 512 { 3 } else { 2 };
        let text = (0..defined)
            .map(|i| {
                let (name, requires) = (NAMES[i], some_of(edges[i]));
                format!(
                    "[capability.\"{name}\"]\nrequires = {requires:?}\nnet = [\"h{i}:1\", \"all:1\"]\n\
                     exec = [{{ bin = \"bin{i}\", subcommands = [\"s{i}\"] }}]\n"
                )
            })
            .collect::<Vec<_>>()
            .concat();
        let mut registry = Registry::default();
        registry.apply(&text, "l").unwrap();
        // What each name reaches in one or more steps.
        let step = |from: usize| {
            (0..defined).filter(|i| from >> i & 1 == 1).fold(0, |to, i| to | edges[i])
        };
        let beyond = |from: usize| (0..3).fold(step(from), |to, _| to | step(to));
        for granted in 0..8 {
            cases += 1;
            let reached = granted | beyond(granted);
            let circle = (0..3).any(|i| reached >> i & 1 == 1 && beyond(1 << i) >> i & 1 == 1);
            let unknown = defined == 2 && reached & 4 != 0;
            let got = registry.compile(&some_of(granted));
            assert_eq!(got.is_err(), circle || unknown, "{granted:b} of\n{text}");
            let Ok(got) = got else { continue };
            let mut names = got.capabilities.clone();
            names.sort();
            assert_eq!(names, some_of(reached), "{granted:b} of\n{text}");
            let mut hosts = got.hosts();
            hosts.sort();
            let mut want: Vec<_> =
                (0..3).filter(|i| reached >> i & 1 == 1).map(|i| format!("h{i}:1")).collect();
            want.extend((reached != 0).then(|| "all:1".to_owned()));
            want.sort();
            assert_eq!(hosts, want, "{granted:b} of\n{text}");
            for i in 0..3 {
                let run = |sub: String| {
                    got.exec.check(&format!("/bin/bin{i}"), &["x".to_owned(), sub]).is_ok()
                };
                assert_eq!(run(format!("s{i}")), reached >> i & 1 == 1);
                assert!(!run("other".to_owned()));
            }
        }
    }
    searched(cases);
}

/// A later layer replaces a capability, or adds to it with `extend`; a layer that does not hold
/// changes nothing. Every pair of layers.
#[test]
fn a_later_layer_replaces_or_adds() {
    let layers = [
        ("", Some((false, None))),
        ("[capability.\"a:x\"]\nnet = [\"one:1\"]", Some((false, Some("one:1")))),
        ("[capability.\"a:x\"]\nextend = true\nnet = [\"two:2\"]", Some((true, Some("two:2")))),
        ("[capability.\"a:x\"]\nnet = []", Some((false, Some("")))),
        ("[capability.\"a:x\"]\nnet = [\"three:3\"]\n[capability.bad]", None),
        ("[capability.\"a:x\"]\nnets = [\"three:3\"]", None),
    ];
    for (first, one) in layers {
        for (second, two) in layers {
            let mut registry = Registry::default();
            let mut want: Option<Vec<&str>> = None;
            for (text, kept) in [(first, one), (second, two)] {
                assert_eq!(registry.apply(text, "l").is_ok(), kept.is_some(), "{text}");
                if let Some((extend, Some(host))) = kept {
                    let mut hosts = want.take().filter(|_| extend).unwrap_or_default();
                    // A host named twice is reached once.
                    if !host.is_empty() && !hosts.contains(&host) {
                        hosts.push(host);
                    }
                    want = Some(hosts);
                }
            }
            let got = registry.compile(&["a:x".to_owned()]);
            assert_eq!(
                got.ok().map(|g| g.hosts()),
                want.map(|w| w.iter().map(|h| (*h).to_owned()).collect()),
                "{first}\n{second}"
            );
        }
    }
    searched(36);
}

/// A name is two or more words around `:`, each a letter and then letters, digits, `-` or `_`; an
/// entry names a bare binary, whole subcommands, flags and a `host:port`. Every name of up to 5
/// of these characters, every entry below.
#[test]
fn a_definition_names_things_whole() {
    let chars = ['a', 'Z', '0', '-', '_', ':', '*', ' ', 'é'];
    let mut names = vec![String::new()];
    let mut longest = names.clone();
    for _ in 0..5 {
        longest =
            longest.iter().flat_map(|n| chars.iter().map(move |c| format!("{n}{c}"))).collect();
        names.extend_from_slice(&longest);
    }
    for name in &names {
        let words: Vec<&str> = name.split(':').collect();
        let whole = |w: &&str| {
            w.starts_with(['a', 'Z']) && w.trim_matches(['a', 'Z', '0', '-', '_']).is_empty()
        };
        assert_eq!(
            is_capability_name(name),
            words.len() > 1 && words.iter().all(whole),
            "{name:?}"
        );
    }
    let entries = [
        ("requires = [\"b:x\"]", true),
        ("requires = [\"b\"]", false),
        ("net = [\"h:1\"]", true),
        ("net = [\"h\"]", false),
        ("exec = [{ bin = \"git\" }]", true),
        ("exec = [{ bin = \"\" }]", false),
        ("exec = [{ bin = \"/bin/git\" }]", false),
        ("exec = [{ bin = \"git push\" }]", false),
        ("exec = [{ bin = \"git\", subcommands = [\"remote add\"] }]", true),
        ("exec = [{ bin = \"git\", subcommands = [] }]", false),
        ("exec = [{ bin = \"git\", subcommands = [\"push\", \" \"] }]", false),
        ("exec = [{ bin = \"git\", allow_flags = [\"-f\", \"--all\"] }]", true),
        ("exec = [{ bin = \"git\", allow_flags = [\"-\"] }]", false),
        ("exec = [{ bin = \"git\", allow_flags = [\"f\"] }]", false),
        ("exec = [{ bin = \"git\", flags = [] }]", false),
    ];
    for (entry, holds) in entries {
        let got = Registry::default().apply(&format!("[capability.\"a:x\"]\n{entry}"), "l");
        assert_eq!(got.is_ok(), holds, "{entry}");
    }
    searched(names.len() + entries.len());
}
