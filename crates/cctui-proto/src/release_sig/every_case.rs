//! Every small change to a published signature, every order of its lines, every pair of versions.

use super::*;

/// The key and the signatures of the text `test` that minisign-verify publishes with its tests.
const KEY: &str = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
const SIGNED: &str = "RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=";
const COMMENT: &str = "trusted comment: timestamp:1556193335\tfile:test";
const GLOBAL: &str =
    "y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";
/// The same by the older algorithm, which signs the text itself instead of its hash.
const OLD_SIGNED: &str = "RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=";
const OLD_COMMENT: &str = "trusted comment: timestamp:1555779966\tfile:test";
const OLD_GLOBAL: &str =
    "QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";

fn done(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn key(line: &str) -> String {
    format!("untrusted comment: minisign public key\n{line}\n")
}

fn accepted(signed: &str, comment: &str, global: &str) -> bool {
    let doc = format!("untrusted comment: x\n{signed}\n{comment}\n{global}\n");
    verify_with(&key(KEY), b"test", &doc).is_ok()
}

const fn other(c: char) -> char {
    if c == 'A' { 'B' } else { 'A' }
}

/// The text with the letter at `at` changed.
fn changed(text: &str, at: usize) -> String {
    text.char_indices().map(|(i, c)| if i == at { other(c) } else { c }).collect()
}

/// The text with the letter at `at` left out, with one more there, and cut off there.
fn moved(text: &str, at: usize) -> [String; 3] {
    let (before, rest) = text.split_at(at);
    [format!("{before}{}", &rest[1..]), format!("{before}A{rest}"), before.to_owned()]
}

/// Each letter of the first signature and the trusted comment changed, every third of the second
/// signature, and both signatures shortened or lengthened at each letter: all refused.
#[test]
fn no_altered_signature_is_accepted() {
    assert!(accepted(SIGNED, COMMENT, GLOBAL));
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut refused = |signed: &str, comment: &str, global: &str| {
        cases += 1;
        if accepted(signed, comment, global) {
            wrong.push(format!("{signed}\n{comment}\n{global}"));
        }
    };
    for at in 0..SIGNED.len() {
        refused(&changed(SIGNED, at), COMMENT, GLOBAL);
        for text in moved(SIGNED, at) {
            refused(&text, COMMENT, GLOBAL);
        }
    }
    for at in 0..COMMENT.len() {
        refused(SIGNED, &changed(COMMENT, at), GLOBAL);
    }
    for at in 0..GLOBAL.len() {
        if at % 3 == 0 || at > 80 {
            refused(SIGNED, COMMENT, &changed(GLOBAL, at));
        }
        for text in moved(GLOBAL, at) {
            refused(SIGNED, COMMENT, &text);
        }
    }
    for comment in ["trusted comment: ", "trusted comment: timestamp:1556193335\tfile:tes"] {
        refused(SIGNED, comment, GLOBAL);
    }
    refused(SIGNED, &format!("{COMMENT} "), GLOBAL);
    refused(SIGNED, &format!(" {COMMENT}"), GLOBAL);
    done(cases, &wrong);
}

/// The signature is of `test` and no other file: other letters, cut, longer, re-ordered.
#[test]
fn no_other_file_is_accepted() {
    let doc = format!("untrusted comment: x\n{SIGNED}\n{COMMENT}\n{GLOBAL}\n");
    let key = key(KEY);
    let files: [&[u8]; 18] = [
        b"",
        b"t",
        b"te",
        b"tes",
        b"est",
        b"tst",
        b"tet",
        b"Test",
        b"tesT",
        b"TEST",
        b"tset",
        b"estt",
        b"test\n",
        b"test\0",
        b"\0test",
        b" test",
        b"testtest",
        b"tes\xf4",
    ];
    let wrong: Vec<String> = files
        .iter()
        .filter(|file| verify_with(&key, file, &doc).is_ok())
        .map(|file| format!("{file:?}"))
        .collect();
    assert_eq!(verify_with(&key, b"test", &doc), Ok(()));
    done(files.len() + 1, &wrong);
}

/// A signature file is four lines: anything, the signature, its trusted comment and the second
/// signature. Of all files of up to four lines from seven only those are accepted, and none
/// by the older algorithm.
#[test]
fn only_the_four_lines_in_order_are_accepted() {
    let lines = ["untrusted comment: x", SIGNED, COMMENT, GLOBAL, "", OLD_SIGNED, OLD_COMMENT];
    let key = key(KEY);
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut docs: Vec<Vec<&str>> = vec![Vec::new()];
    for length in 0..=4 {
        for doc in &docs {
            cases += 1;
            let good = length == 4 && doc[1..] == [SIGNED, COMMENT, GLOBAL];
            if verify_with(&key, b"test", &doc.join("\n")).is_ok() != good {
                wrong.push(doc.join("\n"));
            }
        }
        if length < 4 {
            docs = docs
                .iter()
                .flat_map(|d| lines.iter().map(move |line| [d.as_slice(), &[*line]].concat()))
                .collect();
        }
    }
    cases += 1;
    if accepted(OLD_SIGNED, OLD_COMMENT, OLD_GLOBAL) {
        wrong.push("the older algorithm".to_owned());
    }
    done(cases, &wrong);
}

/// Only the key that signed is accepted: each of its letters changed, left out, doubled up or
/// cut, and the key built into the program, which did not make this signature.
#[test]
fn no_other_key_is_accepted() {
    let doc = format!("untrusted comment: x\n{SIGNED}\n{COMMENT}\n{GLOBAL}\n");
    let mut keys: Vec<String> = (0..KEY.len())
        .flat_map(|at| [[changed(KEY, at)].as_slice(), &moved(KEY, at)].concat())
        .map(|line| key(&line))
        .collect();
    keys.extend(["", "x", KEY, "\n"].map(ToOwned::to_owned));
    keys.push(RELEASE_PUBLIC_KEY.to_owned());
    let wrong: Vec<String> =
        keys.iter().filter(|key| verify_with(key, b"test", &doc).is_ok()).cloned().collect();
    for spaced in [key(KEY), format!("\n {}\n\n", key(KEY)), key(KEY).replace('\n', "\r\n")] {
        assert_eq!(verify_with(&spaced, b"test", &doc), Ok(()), "{spaced:?}");
    }
    assert!(verify(b"test", &doc).is_err());
    done(keys.len() + 4, &wrong);
}

/// Oldest first, in the order semver.org gives; the flag says whether it is a beta.
const VERSIONS: [(&str, bool); 15] = [
    ("0.9.10", false),
    ("0.10.0-beta.9", true),
    ("0.10.0", false),
    ("1.0.0-alpha", true),
    ("1.0.0-alpha.1", true),
    ("1.0.0-alpha.beta", true),
    ("1.0.0-beta", true),
    ("1.0.0-beta.2", true),
    ("1.0.0-beta.11", true),
    ("1.0.0-rc.1", true),
    ("1.0.0", false),
    ("1.0.1-0", true),
    ("1.0.1", false),
    ("1.0.10", false),
    ("2.0.0", false),
];
const BROKEN: [&str; 12] = [
    "", "garbage", "v1.0.0", "1.0", "1", "1.0.0.0", "01.0.0", "1.0.0-", "1.0.0-01", " 1.0.0",
    "1.0.0\n", "日",
];

/// Every pair of versions, on both channels, with and without leave to go back: a stable machine
/// never gets a beta or an unreadable version, and nobody gets an older or unreadable one
/// without leave.
#[test]
fn an_update_goes_forward_on_its_own_channel() {
    let all: Vec<(&str, bool, Option<usize>)> = VERSIONS
        .iter()
        .enumerate()
        .map(|(age, (text, beta))| (*text, *beta, Some(age)))
        .chain(BROKEN.map(|text| (text, true, None)))
        .collect();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (running, _, had) in &all {
        for (offered, beta, gets) in &all {
            let older = had.is_none() || gets.is_none() || gets < had;
            if is_downgrade(running, offered) != older {
                wrong.push(format!("{running:?} -> {offered:?}: older should be {older}"));
            }
            for (machine, leave) in [
                (Channel::Stable, false),
                (Channel::Stable, true),
                (Channel::Beta, false),
                (Channel::Beta, true),
            ] {
                cases += 1;
                let as_expected = match update_decision(running, offered, machine, leave) {
                    UpdateDecision::UpToDate => running == offered,
                    _ if running == offered => false,
                    UpdateDecision::WrongChannel => machine == Channel::Stable && *beta,
                    _ if machine == Channel::Stable && *beta => false,
                    UpdateDecision::Downgrade => older && !leave,
                    UpdateDecision::Install => !older || leave,
                };
                if !as_expected {
                    wrong.push(format!("{running:?} -> {offered:?} on {machine}, leave {leave}"));
                }
            }
        }
    }
    done(cases, &wrong);
}

/// A version without a pre-release part is stable, everything else beta. A channel is read back
/// from what is written, in any case and between blanks, and from nothing else.
#[test]
fn a_channel_is_read_as_written() {
    for (version, beta) in VERSIONS.into_iter().chain(BROKEN.map(|text| (text, true))) {
        let want = if beta { Channel::Beta } else { Channel::Stable };
        assert_eq!(Channel::of_version(version), want, "{version:?}");
    }
    let mut cases = VERSIONS.len() + BROKEN.len();
    let mut wrong = Vec::new();
    for channel in [Channel::Stable, Channel::Beta] {
        let name = channel.as_str();
        assert_eq!(serde_json::to_string(&channel).unwrap(), format!("\"{name}\""));
        assert_eq!(channel.to_string(), name);
        for bits in 0..1u32 << name.len() {
            cases += 1;
            let mixed: String = name
                .char_indices()
                .map(|(i, c)| if (bits >> i) & 1 == 1 { c.to_ascii_uppercase() } else { c })
                .collect();
            if format!(" {mixed}\n").parse::<Channel>() != Ok(channel) {
                wrong.push(mixed);
            }
        }
        for at in 0..name.len() {
            for text in moved(name, at).into_iter().chain([name.replacen(&name[at..=at], "x", 1)]) {
                cases += 1;
                if text.parse::<Channel>().is_ok() {
                    wrong.push(text);
                }
            }
        }
    }
    done(cases, &wrong);
}
