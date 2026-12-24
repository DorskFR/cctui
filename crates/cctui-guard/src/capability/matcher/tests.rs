//! Every short command line against every small grant.

use super::*;

const WORDS: [&str; 10] =
    ["push", "origin", "--", "-", "-f", "-fm", "-mf", "--force", "--msg", "--msg=x"];

fn rule(subcommands: Option<&[&str]>, flags: &[&str]) -> ExecRule {
    let own = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    ExecRule {
        capability: "cap".into(),
        subcommands: subcommands.map(own),
        allow_flags: own(flags),
        layer: String::new(),
    }
}

/// Every command line of up to `max` words.
fn lines(max: u32) -> impl Iterator<Item = Vec<String>> {
    (0..=max).flat_map(|len| {
        (0..WORDS.len().pow(len)).map(move |n| {
            (0..len).map(|i| WORDS[n / WORDS.len().pow(i) % WORDS.len()].to_owned()).collect()
        })
    })
}

/// The flags a line uses after its subcommand, read with the grant's knowledge of which take a
/// value: written as the shell would, by consuming the line word by word.
fn flags_used(line: &[String], takes_value: impl Fn(&str) -> bool) -> Vec<String> {
    let mut used = Vec::new();
    let mut rest = line.iter();
    while let Some(word) = rest.next() {
        if word == "--" {
            break;
        }
        if word.starts_with("--") {
            let name = word.split('=').next().unwrap_or(word);
            used.push(name.to_owned());
            if takes_value(name) && !word.contains('=') {
                rest.next();
            }
        } else if word.len() > 1 && word.starts_with('-') {
            let letters: Vec<char> = word.chars().skip(1).collect();
            for (i, c) in letters.iter().enumerate() {
                let name = format!("-{c}");
                let value = takes_value(&name);
                used.push(name);
                if value {
                    if i + 1 == letters.len() {
                        rest.next();
                    }
                    break;
                }
            }
        }
    }
    used
}

/// A command runs only when a granted subcommand starts it and every flag after that is granted.
/// Nothing in the line can hide a flag: not a cluster, not `=`, not a value that looks like one.
#[test]
fn a_line_passes_only_with_a_granted_subcommand_and_granted_flags() {
    let mut cases = 0;
    let mut passed = 0;
    let grants: [&[&str]; 6] = [
        &[],
        &["-f"],
        &["-m="],
        &["-f", "-m=", "--force"],
        &["--msg=", "-m"],
        &["--force", "--msg"],
    ];
    for subcommands in [&["push"][..], &["push origin", "origin"]] {
        for flags in grants {
            let mut table = ExecTable::default();
            table.insert("tool", rule(Some(subcommands), flags));
            for line in lines(if flags.len() > 1 { 4 } else { 3 }) {
                cases += 1;
                let words = subcommands
                    .iter()
                    .map(|s| s.split(' ').collect::<Vec<_>>())
                    .find(|w| line.len() >= w.len() && w.iter().zip(&line).all(|(a, b)| a == b))
                    .map(|w| w.len());
                let granted = |name: &str| {
                    flags.contains(&name) || flags.contains(&format!("{name}=").as_str())
                };
                let value = |name: &str| flags.contains(&format!("{name}=").as_str());
                let want =
                    words.is_some_and(|n| flags_used(&line[n..], value).iter().all(|f| granted(f)));
                passed += usize::from(want);
                let argv: Vec<String> =
                    std::iter::once("anything".to_owned()).chain(line).collect();
                let got = table.check("/usr/bin/tool", &argv);
                assert_eq!(got.is_ok(), want, "{subcommands:?} {flags:?} {argv:?}: {got:?}");
            }
        }
    }
    assert!(passed > 1_000, "{passed} lines passed");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Before the subcommand only the options in the binary's list may stand, each with its value;
/// those that change what the binary runs need a grant of their own.
#[test]
fn a_global_option_is_known_complete_and_granted_when_it_changes_what_runs() {
    // From git(1) and gh(1): what each binary accepts before its subcommand.
    let git = [
        ("-C", true),
        ("--git-dir", true),
        ("--work-tree", true),
        ("--namespace", true),
        ("--no-pager", false),
        ("-P", false),
        ("-p", false),
        ("--paginate", false),
        ("--bare", false),
        ("--no-optional-locks", false),
        ("--literal-pathspecs", false),
        ("--no-replace-objects", false),
        ("--no-advice", false),
        ("-c", true),
        ("--config-env", true),
        ("--exec-path", false),
        ("--super-prefix", true),
    ];
    assert_eq!((GIT_GLOBALS.len(), GH_GLOBALS.len()), (git.len(), 2));
    let mut cases = 0;
    for (bin, model) in [("git", &git[..]), ("gh", &[("-R", true), ("--repo", true)])] {
        for first in model {
            for second in model {
                for (attached, granted) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    cases += 1;
                    let mut argv = vec![bin.to_owned()];
                    for (flag, takes_value) in [first, second] {
                        match (takes_value, attached) {
                            (true, false) => argv.extend([(*flag).to_owned(), "push".to_owned()]),
                            (true, true) => argv.push(format!("{flag}=x")),
                            (false, _) => argv.push((*flag).to_owned()),
                        }
                    }
                    let mut table = ExecTable::default();
                    let names = if granted {
                        vec!["-c", "--config-env=", "--exec-path", "--super-prefix"]
                    } else {
                        vec![]
                    };
                    table.insert(bin, rule(Some(&["push"]), &names));
                    let runs_code = |f: &(&str, bool)| {
                        matches!(f.0, "-c" | "--config-env" | "--exec-path" | "--super-prefix")
                    };
                    let whole: Vec<_> = argv.iter().cloned().chain(["push".to_owned()]).collect();
                    let want = granted || !(runs_code(first) || runs_code(second));
                    assert_eq!(table.check(bin, &whole).is_ok(), want, "{whole:?}");
                    // Without the subcommand a value named like it must not count as one.
                    assert!(table.check(bin, &argv).is_err(), "{argv:?}");
                }
            }
        }
    }
    let mut table = ExecTable::default();
    table.insert("git", rule(Some(&["push"]), &["--unknown"]));
    for line in
        [&["git", "--unknown", "push"][..], &["git", "-C"], &["git", "--", "push"], &["git"], &[]]
    {
        let argv: Vec<_> = line.iter().map(|s| (*s).to_owned()).collect();
        assert!(table.check("git", &argv).is_err(), "{argv:?}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The binary is the one executed, never the name the caller chose; one that is not in the table
/// does not run; any one grant is enough, and a refusal explains the grant that came closest.
#[test]
fn a_binary_is_judged_by_its_path_and_by_any_of_its_grants() {
    let mut table = ExecTable::default();
    assert!(table.is_empty());
    table.insert("git", rule(Some(&["fetch"]), &[]));
    table.insert("git", ExecRule { capability: "push".into(), ..rule(Some(&["push"]), &["-f"]) });
    table.insert("ls", rule(None, &[]));
    let check = |path: &str, line: &str| {
        let argv: Vec<_> = line.split(' ').map(str::to_owned).collect();
        table.check(path, &argv).map(str::to_owned)
    };
    assert_eq!(check("/usr/bin/git", "ls push -f").as_deref(), Ok("push"));
    assert_eq!(check("git", "git fetch").as_deref(), Ok("cap"));
    assert_eq!(check("/bin/ls", "ls -la --anything").as_deref(), Ok("cap"));
    for (path, line, why) in [
        ("/tmp/rm", "git push", "`rm` is not granted by any capability of this step"),
        ("/opt/git/evil", "git push", "`evil` is not granted by any capability of this step"),
        ("git", "git push -x", "`git`: flag -x is not granted by push (allows -f)"),
        ("git", "git fetch --all", "`git`: flag --all is not granted by cap (allows no flags)"),
        ("git", "git -c a=b push", "`git`: flag -c is not granted by push (allows -f)"),
        ("git", "git --what push", "`git`: global flag --what is not in the git argv model"),
        ("git", "git -C", "`git`: global flag -C is missing its value"),
        (
            "git",
            "git gc",
            "`git`: subcommand is not granted by this step's capabilities (granted: fetch, push)",
        ),
    ] {
        assert_eq!(check(path, line).unwrap_err(), why);
    }
    assert_eq!((table.rules("git").len(), table.rules("rm").len()), (2, 0));
    assert!(table.to_json().contains("\"push\""));
}
