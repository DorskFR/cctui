use super::*;
use crate::redact::{CompiledPatterns, compile, redact_json};

const STD: &str = "ZjupoUt6/AlXzqJoE++9dpFVhCebB1+PD/kNIG9f4G7L";
const URL: &str = "J5xDtF1wF-V-JC3qs5AQKYeMyd1dcLk_r7sWEb2pUUe";
const ALNUM: &str = "9dWm217wSvOznemVDI3RgUZ0NPG8aeGj3DkkcoJh";
const PEM_64: &str = "zjfSFwoZE1tQPdgprf4mWwJ3tMQOWU/vCH+epmu9T6+hKLI0UknJqgz9sDIrK8Cy";
const PEM_76: &str = "GqrPMpWbEuqYOhDjBnQf5Qz13vOdikLxFucwDHf4Nx4vIgKot2cSmUZEoapyTaFXt/C6+mMZ7I25";
const WIDE_77: &str =
    "QIPRUiFSWrZoYwBgxFx6LTmVE/fBSdkv5yO+epP48wviugysMDENaY49A6b3lCDHd9hM0npumOcjq";
const HEX: &str = "eb8450ae2a1c5ed5571342c3967d286c8a160d1cf407d30366a02402f6d2c62451184813c751b2b3be6c60ca0d367e8a299310cdfb72d73cbb49580158534011e6";

/// Random runs, some just inside a limit: two digits, four capitals, four small letters, one
/// separator per twelve characters, five characters in ascending order.
const SECRETS: [&str; 11] = [
    STD,
    URL,
    ALNUM,
    "2aY3NkZvvBurRs/XnQWwOxxRMW9Emomo+HOV2F45efPc6g==",
    "zJmkQbwyTntDvQbuIFd9mOugG6xWcafHNKPZZXTj",
    "unA7ttgevRxcaly3jK043qa2uw0xm2iC8f81ro6p",
    "RP4TM2v6J03408ABXMZ6QCKOZ1AFLaIH1OWuXG5h",
    "q4JjAwHqZaD_tyE6FGU3cpo2uCkfOP7d-LQsiO-3",
    "8_e6z0tT-rBcAypIxW0UEFR-2Xlqdp_vxSXoYC9MmdBvmrDQ",
    "1ZtAzqVtk6Gs0ZsdaN6J9pJrICkF5E3wEfrQRSTU",
    WIDE_77,
];

/// The same just outside a limit (the first has 39 characters without its padding), then a
/// repeated word, an id, a path and a name.
const ORDINARY: [&str; 11] = [
    "5JGWZjIQtI3k4lShe7HnbxjUAw9uhcma1DDd7LV==",
    "NDVoPniL5XrnDYcRHEcQCHAthwrIAzymqsabgJlK",
    "gef82z4qspvfq6Dby8pZ6139wtuuhnrd7sio0e4A",
    "cAZTJKRYjPECVN30Z4SPI4116ST2Q873OoEU5HKQ",
    "2Xt4qApdSmnMowFN__Zx-ZlRT8gG3s1ufE3AqS-V",
    "HlOQ/3/P0/MSuvmgdSoAIhzwpl7IyqsW/Rg/R513KNQXcDje",
    "1ZtAzqVtk6Gs0ZsdaN6J9pJrICkF5E3wEfQRSTUV",
    "Ab1Cd2EfAb1Cd2EfAb1Cd2EfAb1Cd2EfAb1Cd2EfAb1Cd2Ef",
    "3f2a8c1e-9b4d-4e7a-8f6b-2c1d0e9a7b3c",
    "/home/user/Documents/Projects2026/Client/src/KeepAlive12/mod",
    "ConversationComposerVoiceControlsHarnessBuilder2026",
];

const BEFORE: [&str; 11] =
    [" ", "é", "日本語☂", "\n", "\"", "key=", "id: ", "(", "v1.", "\u{1b}[31m", "🔑:"];
const AFTER: [&str; 8] = ["", " ", "é", "\"", ")", "\n", ".", "\u{1b}[0m"];

type Rule = fn(&str, usize, usize) -> bool;

/// Every run with the rule it is for and whether it is a secret.
fn runs() -> Vec<(String, Rule, bool)> {
    let mut out: Vec<(String, Rule, bool)> = Vec::new();
    out.extend(SECRETS.map(|run| (run.to_owned(), base64_secret as Rule, true)));
    out.extend(ORDINARY.map(|run| (run.to_owned(), base64_secret as Rule, false)));
    let sri = ["sha1-", "sha256-", "sha384-", "sha512-"];
    out.extend(sri.map(|p| (format!("{p}{ALNUM}"), base64_secret as Rule, false)));
    out.extend([48, 49, 62].map(|n| (HEX[..n].to_owned(), hex_secret as Rule, true)));
    out.push((HEX[..50].to_uppercase(), hex_secret, true));
    let digests = [32, 40, 47, 56, 64, 96, 128];
    out.extend(digests.map(|n| (HEX[..n].to_owned(), hex_secret as Rule, false)));
    out.push(("ab".repeat(25), hex_secret, false));
    out.push((format!("abcdef{}", &HEX[..44]), hex_secret, false));
    out
}

fn judged(before: &str, run: &str, after: &str, rule: Rule) -> bool {
    rule(&format!("{before}{run}{after}"), before.len(), before.len() + run.len())
}

fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn masked(text: &str, patterns: &CompiledPatterns) -> String {
    let mut value = serde_json::Value::from(text);
    redact_json(&mut value, patterns);
    value.as_str().unwrap().to_owned()
}

/// Whether a run is a secret depends on the run alone, whatever plain text of up to two pieces
/// stands before it and one piece after it. Assumed: the text names no digest.
#[test]
fn a_run_is_judged_by_itself() {
    let mut fronts = vec![String::new()];
    for a in BEFORE {
        fronts.push(a.to_owned());
        fronts.extend(BEFORE.map(|b| format!("{a}{b}")));
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (run, rule, secret) in runs() {
        for before in &fronts {
            for after in AFTER {
                cases += 1;
                if judged(before, &run, after, rule) != secret {
                    wrong.push(format!("{before:?} {run} {after:?}: not {secret}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// The whole detector masks exactly the secret run and leaves every other text as it is: every
/// run between one piece before and one after.
#[test]
fn a_text_loses_its_secrets_only() {
    let patterns = compile(true, &[], b"");
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (run, rule, secret) in runs() {
        let hex = !judged("", &run, "", base64_secret) && judged("", &run, "", rule);
        let kind = if hex { "hex" } else { "base64" };
        for before in BEFORE {
            for after in AFTER {
                cases += 1;
                let text = format!("{before}{run}{after}");
                let want = if secret {
                    format!("{before}[REDACTED:high_entropy_{kind}]{after}")
                } else {
                    text.clone()
                };
                let got = masked(&text, &patterns);
                if got != want {
                    wrong.push(format!("{text:?}: {got:?}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// A hex run right after the name of a digest is a digest; a name further away says nothing.
#[test]
fn a_named_digest_is_no_secret() {
    let named = [
        "sha256:",
        "sha-256 ",
        "SHA1 ",
        "sha ",
        "sha512sum: ",
        "shasum: ",
        "commit_sha=",
        "\"sha\":\"",
        "md5=",
        "md5sum ",
        "blake2b-",
        "BLAKE3 é ",
        "SHAKE256: ",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for run in [48, 50, 62].map(|n| &HEX[..n]) {
        for (names, secret) in [(&named[..], false), (&["sha1 is old, my key is "][..], true)] {
            for before in names {
                cases += 1;
                if judged(before, run, "", hex_secret) != secret {
                    wrong.push(format!("{before:?} {run}: not {secret}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// `sha` inside a word names no digest: what follows `shared key: ` is a secret.
#[test]
fn a_shared_key_is_a_secret() {
    let mut wrong = Vec::new();
    let words = ["shared key: ", "shared: ", "share ", "Shared=", "marshal=", "shaft é "];
    for before in words {
        if !judged(before, &HEX[..48], "", hex_secret) {
            wrong.push(format!("{before:?}"));
        }
    }
    settle(words.len(), &wrong);
}

/// A line of a public PEM block is no secret, up to 76 characters wide; after the end of the block
/// it is one again. Every label, line end and up to three lines before.
#[test]
fn a_public_pem_line_is_no_secret() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for label in ["CERTIFICATE", "PUBLIC KEY", "CERTIFICATE REQUEST"] {
        for eol in ["\n", "\r\n", "\\n", "\n    "] {
            for lines in 0..=3 {
                let body = format!("{PEM_64}{eol}").repeat(lines);
                let open = format!("ca:{eol}-----BEGIN {label}-----{eol}{body}");
                let closed = format!("{open}-----END {label}-----{eol}");
                let again = format!("{closed}{open}");
                for (before, public) in [(&open, true), (&closed, false), (&again, true)] {
                    for (run, fits) in [(PEM_64, true), (PEM_76, true), (WIDE_77, false)] {
                        cases += 1;
                        if judged(before, run, eol, base64_secret) == (public && fits) {
                            wrong.push(format!("{before:?} {run}: public {public}"));
                        }
                    }
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// Only the lines of a block belong to it: text about a block, or after one that was cut off,
/// shields nothing.
#[test]
fn a_cut_pem_block_shields_nothing_else() {
    let mut wrong = Vec::new();
    let fronts = [
        "grep -c '-----BEGIN ' *.pem\nkey: ".to_owned(),
        "expected -----BEGIN CERTIFICATE-----, got ".to_owned(),
        format!("-----BEGIN CERTIFICATE-----\n{PEM_64}\n... (truncated)\nkey: "),
        format!("-----BEGIN CERTIFICATE-----\n{PEM_64}\nTOKEN="),
    ];
    let mut cases = 0;
    for before in &fronts {
        for run in [STD, URL, ALNUM] {
            cases += 1;
            if !judged(before, run, "\n", base64_secret) {
                wrong.push(format!("{before:?} {run}"));
            }
        }
    }
    settle(cases, &wrong);
}

/// The lines of a public block stay as they are when a key server adds a header, a tool puts a file
/// name, a number or a service before each line, or a shell joins them with spaces.
#[test]
fn a_public_block_is_known_in_tool_output() {
    let blocks = [
        format!("-----BEGIN PGP PUBLIC KEY BLOCK-----\nVersion: GnuPG v2\n\n{PEM_64}\n"),
        format!("-----BEGIN PGP PUBLIC KEY BLOCK-----\\nComment: 12AB 34CD\\n\\n{PEM_64}\\n"),
        format!("ca.pem:1:-----BEGIN CERTIFICATE-----\nca.pem:2:{PEM_64}\nca.pem:3:"),
        format!("  9 │ -----BEGIN CERTIFICATE-----\n 10 │ {PEM_64}\n 11 │ "),
        format!("web-1  | -----BEGIN CERTIFICATE-----\nweb-1  | {PEM_64}\nweb-1  | "),
        format!("echo -----BEGIN CERTIFICATE----- {PEM_64} {PEM_64} "),
    ];
    let mut wrong = Vec::new();
    for block in &blocks {
        if judged(block, PEM_64, "\n", base64_secret) {
            wrong.push(format!("{block:?}: masked"));
        }
        if !judged(&format!("{block}\nkey: "), STD, "\n", base64_secret) {
            wrong.push(format!("{block:?}: shields a key"));
        }
    }
    settle(blocks.len() * 2, &wrong);
}

/// A digest with its name stays one when a diff, a path or an escaped line break is glued to it.
#[test]
fn a_glued_digest_is_no_secret() {
    let patterns = compile(true, &[], b"");
    let digest = format!("sha512-{PEM_64}{}==", &PEM_76[..22]);
    let mut wrong = Vec::new();
    let fronts = ["+", "-", "cache/", "{\"out\":\"\\n"];
    for front in fronts {
        let text = format!("{front}{digest}");
        let got = masked(&text, &patterns);
        if got != text {
            wrong.push(format!("{text}: {got}"));
        }
    }
    settle(fronts.len(), &wrong);
}

/// The id in a link to a shared document is no secret, or the link is gone from the text; behind
/// another host it is.
#[test]
fn a_document_link_stays_usable() {
    let patterns = compile(true, &[], b"");
    let id = "1aZ-9xQ_7bT4kLmN0pRsUvWy2cDeFgHiJ5oKqXz8Yt_V";
    for host in ["docs.google.com/document/d", "drive.google.com/file/d"] {
        let link = format!("see https://{host}/{id}/edit#gid=0 there");
        assert_eq!(masked(&link, &patterns), link);
        let other = link.replace("google.com", "google.com.example");
        assert!(!masked(&other, &patterns).contains(&id[..12]), "{other}");
    }
}

/// A link to a chat message is no secret. Whatever else stands in it, or beside it, still is.
#[test]
fn a_chat_link_stays_usable() {
    let patterns = compile(true, &[], b"");
    for channel in ["C08QZ4M7XKT", "D06TR2W9BNA", "G7HK3PVX5"] {
        let link = format!("https://some-team2.slack.com/archives/{channel}/p1735441208364517");
        let thread = format!("{link}?thread_ts=1735441197.403829&cid={channel}");
        for text in [
            link.clone(),
            thread.clone(),
            format!("see <{link}|this> and [that]({thread})."),
            format!(r#"{{"url": "{thread}"}}"#),
            format!("{link}\n{link}"),
        ] {
            assert_eq!(masked(&text, &patterns), text);
        }
        for secret in [STD, URL, ALNUM] {
            for text in [
                format!("{link}?token={secret}"),
                format!("{thread}&x={secret}"),
                format!("{link}#{secret}"),
                format!("{link}/{secret}"),
                format!("{link}{secret}"),
                format!("{link} {secret}"),
                format!("{secret} {link}"),
                format!("https://some-team2.slack.com/archives/{channel}/{secret}"),
                format!("https://some-team2.slack.com/archives/{secret}/p1735441208364517"),
                format!("https://hooks.slack.com/services/{channel}/{secret}"),
            ] {
                let shown = masked(&text, &patterns);
                assert!(!shown.contains(&secret[..12]), "{text}: {shown}");
            }
        }
    }
    let link = "https://team.slack.com/archives/C08QZ4M7XKT/p1735441208364517";
    for other in [
        link.replace("https://team.", "team."),
        link.replace("https://", "http://"),
        link.replace("team.slack.", "team.slack.example."),
        link.replace("slack.", "notslack."),
        link.replace("/archives/", "/archive2/"),
        link.replace("C08QZ4M7XKT", "X08QZ4M7XKT"),
        link.replace("C08QZ4M7XKT", "C08QZ4m7XKT"),
        link.replace("p1735441208364517", "p17354412083645172"),
        link.replace("p1735441208364517", "p173544120836451a"),
    ] {
        assert_ne!(masked(&other, &patterns), other);
    }
}

/// File names and links to one version of a file stay readable; a secret among words in a path is
/// still found.
#[test]
fn a_long_file_name_is_no_secret() {
    let patterns = compile(true, &[], b"");
    let commit = "3f2a8c1e9b4d4e7a8f6b2c1d0e9a7b3c1a2b3c4d";
    for path in [
        "tests/e2e_flows/UserProfilePictureUploadHandlesJpeg2048AndWebpV2Test.java",
        "UserProfilePictureUploadHandlesJpeg2048AndWebpV2Test.java",
        &format!("https://github.com/NVIDIA/cutlass/blob/{commit}/test/unit_tests"),
        &format!("https://github.com/Org/Some-Repo2/blob/{commit}/src/lib/KeepAlive12.ts"),
    ] {
        assert_eq!(masked(path, &patterns), path);
    }
    for front in ["/services/incoming/webhooks/", "/api_v2/incoming/webhooks/"] {
        let text = format!("{front}{ALNUM}");
        assert!(!masked(&text, &patterns).contains(&ALNUM[..12]), "{text}");
    }
}

/// A secret stays one when a flag, a name or a path is glued to it. The regex takes all of it as
/// one run.
#[test]
fn a_glued_secret_is_a_secret() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (fronts, run) in
        [(["-p", "api_key_", "x-key-"], STD), (["/webhook/", "hooks/in/", "a+"], URL)]
    {
        for front in fronts {
            for before in BEFORE {
                cases += 1;
                if !judged(before, &format!("{front}{run}"), "", base64_secret) {
                    wrong.push(format!("{before:?} {front}{run}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

/// In a string that holds JSON a line starts after the two characters `\n`: a secret behind them
/// is masked, and the escape stays whole, or the string is no JSON any more. A colour code may be
/// written out too.
#[test]
fn a_secret_after_an_escape_is_masked() {
    let patterns = compile(true, &[], b"");
    let mut cases = 0;
    let mut wrong = Vec::new();
    for escape in ["\\n", "\\t", "\\r\\n", "é\\n", "\\u001b[31m"] {
        for (run, kind) in [(&HEX[..48], "hex"), (STD, "base64"), (URL, "base64")] {
            cases += 1;
            let text = format!("{{\"out\":\"key{escape}{run}\\n\"}}");
            let want = format!("{{\"out\":\"key{escape}[REDACTED:high_entropy_{kind}]\\n\"}}");
            let got = masked(&text, &patterns);
            if got != want {
                wrong.push(format!("{text}: {got}"));
            }
        }
    }
    settle(cases, &wrong);
}

/// `k` different bytes, each equally often, hold `log2 k` bits each. Every `k`, up to four times.
#[test]
fn entropy_counts_the_different_bytes() {
    let mut cases = 0;
    for k in 1..=256_usize {
        for times in 1..=4 {
            cases += 1;
            let bytes: Vec<u8> = (0..k * times).map(|i| (i % k) as u8).collect();
            assert!((shannon_entropy(&bytes) - (k as f64).log2()).abs() < 1e-9, "{k} x {times}");
        }
    }
    assert!(shannon_entropy(b"").abs() < f64::EPSILON);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
