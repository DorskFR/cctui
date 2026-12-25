//! Paths, queries and headers put together from parts whose canonical form is known, and every
//! part of a request changed in turn.

use super::*;
use chrono::TimeZone as _;
use std::collections::HashSet;
use std::time::Duration;

const SCOPE: Scope<'static> = Scope { region: "us-east-1", service: "service" };
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

fn done(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// One byte as AWS writes it: letters, digits and `-._~` stay, all else is `%` and two capital
/// hex digits.
fn written(byte: u8) -> String {
    let plain = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let c = char::from(byte);
    if plain.contains(c) { c.to_string() } else { format!("%{byte:02X}") }
}

/// All sequences of up to `max` numbers below `count`.
fn sequences(count: usize, max: usize) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..max {
        let to = out.len();
        for at in from..to {
            for next in 0..count {
                let longer = [out[at].as_slice(), &[next]].concat();
                out.push(longer);
            }
        }
        from = to;
    }
    out
}

/// Pieces of a query as sent and in canonical form. Those cut off after `%` have no hex digit
/// after them in any sequence.
const PIECES: [(&str, &str); 14] = [
    ("k", "k"),
    ("é", "%C3%A9"),
    ("%c3%a9", "%C3%A9"),
    ("日", "%E6%97%A5"),
    ("+", "%20"),
    ("%20", "%20"),
    ("%2b", "%2B"),
    ("%26", "%26"),
    ("%3D", "%3D"),
    ("%25", "%25"),
    ("%7E", "~"),
    ("/", "%2F"),
    ("%", "%25"),
    ("%g1", "%25g1"),
];

/// Up to three of fourteen pieces, with the `=` at every place among them, come out as the same
/// pieces in canonical form, and the canonical form stays as it is.
#[test]
fn a_query_is_encoded_once() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for seq in sequences(PIECES.len(), 3) {
        for cut in 0..=seq.len() {
            cases += 1;
            let sent = |part: &[usize]| part.iter().map(|p| PIECES[*p].0).collect::<String>();
            let form = |part: &[usize]| part.iter().map(|p| PIECES[*p].1).collect::<String>();
            let (name, value) = seq.split_at(cut);
            let want = format!("{}={}", form(name), form(value));
            let sent = format!("{}={}", sent(name), sent(value));
            if canonical_query(&sent) != want || canonical_query(&want) != want {
                wrong.push(format!("{sent}: {}", canonical_query(&sent)));
            }
        }
    }
    done(cases, &wrong);
}

/// `%` and any two ASCII signs: two hex digits are one byte, anything else is three signs. Bytes
/// from 128 on and a `+` before a digit have their own tests.
#[test]
fn a_percent_sign_needs_two_hex_digits() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for a in 0..128u8 {
        for b in 0..128u8 {
            let digits = [char::from(a), char::from(b)];
            let byte = digits[0].to_digit(16).zip(digits[1].to_digit(16)).map(|(h, l)| h * 16 + l);
            let plus_digit = digits[0] == '+' && digits[1].is_ascii_hexdigit();
            if digits.contains(&'&') || plus_digit || byte.is_some_and(|byte| byte > 127) {
                continue;
            }
            cases += 1;
            let sign = |c: u8| if c == b'+' { "%20".to_owned() } else { written(c) };
            let want = byte.map_or_else(
                || format!("k=%25{}{}", sign(a), sign(b)),
                |byte| format!("k={}", written(byte as u8)),
            );
            let sent = format!("k=%{}{}", digits[0], digits[1]);
            if canonical_query(&sent) != want {
                wrong.push(format!("{sent:?}: {}", canonical_query(&sent)));
            }
        }
    }
    done(cases, &wrong);
}

/// `+` is no hex digit, so `%+5` is a percent sign, a blank and a 5.
#[test]
fn a_plus_is_no_hex_digit() {
    let mut wrong = Vec::new();
    let digits = "0123456789abcdefABCDEF";
    for digit in digits.chars() {
        let got = canonical_query(&format!("k=%+{digit}"));
        if got != format!("k=%25%20{digit}") {
            wrong.push(format!("%+{digit}: {got}"));
        }
    }
    done(digits.len(), &wrong);
}

/// Every byte sent as `%XX`, alone and between letters, keeps its value, whether or not it is
/// text.
#[test]
fn every_escaped_byte_keeps_its_value() {
    let mut wrong = Vec::new();
    for byte in 0..=u8::MAX {
        let got = canonical_query(&format!("k%{byte:02x}={byte}%{byte:02X}k"));
        if got != format!("k{0}={byte}{0}k", written(byte)) {
            wrong.push(format!("%{byte:02X}: {got}"));
        }
    }
    done(256, &wrong);
}

/// Pairs come out sorted by name and then by value, with none lost and empty ones left out: all
/// sequences of up to four from eight, which stand here in the right order.
#[test]
fn pairs_are_sorted_and_none_is_lost() {
    let pairs = [
        ("é=1", "%C3%A9=1"),
        ("A", "A="),
        ("A=1", "A=1"),
        ("A=%32", "A=2"),
        ("A-=1", "A-=1"),
        ("B=x=y", "B=x%3Dy"),
        ("b=+", "b=%20"),
        ("", ""),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for seq in sequences(pairs.len(), 4) {
        cases += 1;
        let sent = seq.iter().map(|p| pairs[*p].0).collect::<Vec<_>>().join("&");
        let mut sorted = seq;
        sorted.sort_unstable();
        sorted.retain(|p| *p != 7);
        let want = sorted.iter().map(|p| pairs[*p].1).collect::<Vec<_>>().join("&");
        if canonical_query(&sent) != want {
            wrong.push(format!("{sent}: {}", canonical_query(&sent)));
        }
    }
    done(cases, &wrong);
}

/// Up to two folders with up to two detours put in anywhere come out as the folders alone, each
/// encoded again. A detour at the end leaves a slash there. The path may lack its first slash.
#[test]
fn a_path_loses_its_detours_only() {
    let names = [
        ("a", "a"),
        ("é", "%C3%A9"),
        ("a b", "a%20b"),
        ("%2F", "%252F"),
        ("...", "..."),
        ("..a", "..a"),
        ("a.", "a."),
    ];
    let detours: [&[&str]; 5] = [&[""], &["."], &["x", ".."], &["x", "y", "..", ".."], &[".."]];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let with_detour = |path: &[&'static str]| -> Vec<Vec<&'static str>> {
        let mut out = vec![path.to_vec()];
        for (which, detour) in detours.iter().enumerate() {
            // Going up is a detour at the root only, where there is nothing above.
            for at in 0..=(if which == 4 { 0 } else { path.len() }) {
                out.push([&path[..at], *detour, &path[at..]].concat());
            }
        }
        out
    };
    for folders in sequences(names.len(), 2) {
        let sent: Vec<&str> = folders.iter().map(|n| names[*n].0).collect();
        let want: Vec<&str> = folders.iter().map(|n| names[*n].1).collect();
        let want = format!("/{}", want.join("/"));
        for path in with_detour(&sent).iter().flat_map(|path| with_detour(path)) {
            cases += 1;
            let at_end = path.last().is_some_and(|last| ["", ".", ".."].contains(last));
            let slash = if at_end && want != "/" { "/" } else { "" };
            let text = path.join("/");
            for text in [format!("/{text}"), text] {
                if canonical_uri(&text) != format!("{want}{slash}") {
                    wrong.push(format!("{text:?}: {}", canonical_uri(&text)));
                }
            }
        }
    }
    done(cases, &wrong);
}

/// An S3 key is encoded once and never tidied up: all sequences of up to three from fourteen
/// parts, and every ASCII sign.
#[test]
fn an_s3_path_is_kept_as_it_is() {
    let parts = [
        ("/", "/"),
        ("//", "//"),
        (".", "."),
        ("..", ".."),
        ("k", "k"),
        ("é", "%C3%A9"),
        ("日", "%E6%97%A5"),
        ("%", "%25"),
        ("%2F", "%252F"),
        ("+", "%2B"),
        (" ", "%20"),
        ("~", "~"),
        ("&?#", "%26%3F%23"),
        ("\n", "%0A"),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for seq in sequences(parts.len(), 3) {
        cases += 1;
        let sent: String = seq.iter().map(|p| parts[*p].0).collect();
        let mut want: String = seq.iter().map(|p| parts[*p].1).collect();
        if !want.starts_with('/') {
            want.insert(0, '/');
        }
        if s3_canonical_uri(&sent) != want {
            wrong.push(format!("{sent:?}: {}", s3_canonical_uri(&sent)));
        }
    }
    for byte in (0..128u8).filter(|byte| *byte != b'/') {
        cases += 1;
        let sent = format!("/{}", char::from(byte));
        if s3_canonical_uri(&sent) != format!("/{}", written(byte)) {
            wrong.push(format!("{sent:?}: {}", s3_canonical_uri(&sent)));
        }
    }
    done(cases, &wrong);
}

const fn request<'a>(headers: &'a [(&'a str, &'a str)]) -> Request<'a> {
    Request {
        method: "GET",
        host: "example.amazonaws.com",
        path: "/",
        query: "",
        headers,
        body: b"",
    }
}

fn at(time: &str) -> SystemTime {
    chrono::DateTime::parse_from_rfc3339(time).unwrap().into()
}

fn authorization(signed: &[(&'static str, String)]) -> String {
    signed.iter().find(|(k, _)| *k == "authorization").unwrap().1.clone()
}

/// The signature published for `get-vanilla` in the AWS test suite.
#[test]
fn the_published_signature_comes_out() {
    let creds = AwsCredentials::new("AKIDEXAMPLE", SECRET);
    let signed = sign(&creds, SCOPE, &request(&[]), at("2015-08-30T12:36:00Z"));
    assert_eq!(signed[0], ("x-amz-date", "20150830T123600Z".to_owned()));
    assert_eq!(
        authorization(&signed),
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
    done(1, &[]);
}

/// Every one of twelve parts of a request counts: with two values for each, all mixes in which up
/// to four differ from the first give different signatures. The secret is never in what is sent.
#[test]
fn every_part_of_a_request_is_signed() {
    let mut seen = HashSet::new();
    let mut wrong = Vec::new();
    let mixes: Vec<usize> = (0..1 << 12).filter(|mix: &usize| mix.count_ones() <= 4).collect();
    for mix in &mixes {
        let pick = |part: usize, one: &'static str, two: &'static str| {
            if (mix >> part) & 1 == 0 { one } else { two }
        };
        let mut creds = AwsCredentials::new("AKIDEXAMPLE", pick(0, SECRET, "other-secret"));
        creds.session_token = Some(pick(1, "token-1", "token-2").to_owned());
        let scope =
            Scope { region: pick(2, "us-east-1", "us-east-2"), service: pick(3, "s3", "sts") };
        let headers = [(pick(4, "x-amz-meta-a", "x-amz-meta-b"), pick(5, "1", "2"))];
        let req = Request {
            method: pick(6, "GET", "PUT"),
            host: pick(7, "h", "h:8443"),
            path: pick(8, "/a", "/a/"),
            query: pick(9, "a=1", "a=2"),
            headers: &headers,
            body: pick(10, "", "b").as_bytes(),
        };
        let now = at(pick(11, "2024-02-29T23:59:59Z", "2024-03-01T00:00:00Z"));
        let signed = sign(&creds, scope, &req, now);
        let all = format!("{signed:?}");
        let auth = authorization(&signed);
        let signature = auth.rsplit_once("Signature=").unwrap().1.to_owned();
        if all.contains(&creds.secret_key) || signature.len() != 64 || !seen.insert(signature) {
            wrong.push(format!("{mix:012b}: {all}"));
        }
    }
    done(mixes.len(), &wrong);
}

/// Neither the order of the headers, nor the case of their names, nor blanks around or doubled in
/// their values change what is signed: all orders of up to four different headers in two
/// spellings.
#[test]
fn headers_are_signed_in_one_form() {
    let creds = AwsCredentials::new("AKIDEXAMPLE", SECRET);
    // Spellings of the same header stand side by side, the headers in sorted order.
    let spellings = [
        ("content-type", "t/p; q"),
        ("Content-Type", " t/p;  q "),
        ("x-amz-meta", "é"),
        (" X-Amz-Meta", "é "),
        ("x-amz-meta-a", ""),
        ("X-AMZ-META-A", "  "),
        ("zone", "Z  z"),
        ("ZONE ", "Z z"),
    ];
    // All lines in order, with the spellings each comes from; the signer adds the two without.
    let lines = [
        ("content-type:t/p; q", Some(0)),
        ("host:example.amazonaws.com", None),
        ("x-amz-date:DATE", None),
        ("x-amz-meta:é", Some(1)),
        ("x-amz-meta-a:", Some(2)),
        ("zone:Z z", Some(3)),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for seq in sequences(spellings.len(), 4) {
        let mut which: Vec<usize> = seq.iter().map(|s| s / 2).collect();
        which.sort_unstable();
        which.dedup();
        if which.len() != seq.len() {
            continue;
        }
        cases += 1;
        let headers: Vec<(&str, &str)> = seq.iter().map(|s| spellings[*s]).collect();
        let got = canonical_headers(&creds, &request(&headers), "DATE");
        let want: Vec<&str> = lines
            .iter()
            .filter(|(_, from)| from.is_none_or(|from| which.contains(&from)))
            .map(|(line, _)| *line)
            .collect();
        let names: Vec<&str> = want.iter().map(|line| line.split_once(':').unwrap().0).collect();
        let written: Vec<String> = got.iter().map(|(k, v)| format!("{k}:{v}")).collect();
        if written != want || signed_headers(&got) != names.join(";") {
            wrong.push(format!("{headers:?}: {written:?}"));
        }
    }
    done(cases, &wrong);
}

/// A header given several times is signed as one, its values joined by commas in the order they
/// were sent: all sequences of up to four from three values of one name and a stranger between.
#[test]
fn a_repeated_header_is_signed_as_one() {
    let creds = AwsCredentials::new("AKIDEXAMPLE", SECRET);
    let given =
        [("x-amz-meta-a", "2"), ("X-Amz-Meta-A", "1"), ("x-amz-meta-a", " 3 "), ("x-b", "9")];
    let now = at("2015-08-30T12:36:00Z");
    let mut cases = 0;
    let mut wrong = Vec::new();
    for seq in sequences(given.len(), 4) {
        if seq.iter().filter(|s| **s == 3).count() > 1 {
            continue;
        }
        cases += 1;
        let headers: Vec<(&str, &str)> = seq.iter().map(|s| given[*s]).collect();
        let values: Vec<&str> =
            seq.iter().filter(|s| **s != 3).map(|s| given[*s].1.trim()).collect();
        let joined = values.join(",");
        let mut one = Vec::new();
        if !values.is_empty() {
            one.push(("x-amz-meta-a", joined.as_str()));
        }
        if seq.contains(&3) {
            one.push(given[3]);
        }
        let got = authorization(&sign(&creds, SCOPE, &request(&headers), now));
        if got != authorization(&sign(&creds, SCOPE, &request(&one), now)) {
            wrong.push(format!("{headers:?}: {got}"));
        }
    }
    done(cases, &wrong);
}

/// The time is written in UTC to the second, cut and not rounded, and the scope has its day: the
/// first, a middle and the last day of every month of six years, at both ends of a day.
#[test]
fn the_time_is_cut_to_the_second() {
    let creds = AwsCredentials::new("AKIDEXAMPLE", SECRET);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (year, february) in [(1970, 28), (1999, 28), (2000, 29), (2024, 29), (2026, 28), (2100, 28)]
    {
        let days = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for (month, last) in (1..=12u32).zip(days) {
            for day in [1, 9, last] {
                for (h, m, s) in [(0, 0, 0), (9, 5, 7), (12, 0, 0), (23, 59, 59)] {
                    cases += 1;
                    let start = chrono::Utc.with_ymd_and_hms(year, month, day, h, m, s).unwrap();
                    let late = SystemTime::from(start) + Duration::from_millis(999);
                    let date = format!("{year}{month:02}{day:02}");
                    let want = format!("{date}T{h:02}{m:02}{s:02}Z");
                    let signed = sign(&creds, SCOPE, &request(&[]), late);
                    let scope = format!("AKIDEXAMPLE/{date}/us-east-1/service/aws4_request,");
                    if signed[0].1 != want || !authorization(&signed).contains(&scope) {
                        wrong.push(format!("{want}: {signed:?}"));
                    }
                }
            }
        }
    }
    done(cases, &wrong);
}

/// The token of temporary credentials is sent as well as signed, and the hash given for a body is
/// the one signed, so that a body left out of the signature may change.
#[test]
fn the_token_is_sent_and_the_given_hash_is_signed() {
    let mut creds = AwsCredentials::new("AKIDEXAMPLE", SECRET);
    let now = at("2013-05-24T00:00:00Z");
    let bodies: [&[u8]; 3] = [b"", b"a", b"b"];
    let plain = |creds: &AwsCredentials, body: &'static [u8], hash: &str| {
        let req = Request { body, ..request(&[]) };
        sign_with_payload_hash(creds, SCOPE, &req, hash, now)
    };
    for token in [None, Some("token")] {
        creds.session_token = token.map(ToOwned::to_owned);
        let first = plain(&creds, b"", UNSIGNED_PAYLOAD);
        let sent =
            first.iter().find(|(k, _)| *k == "x-amz-security-token").map(|(_, v)| v.as_str());
        assert_eq!(sent, token);
        assert_eq!(first.len(), 2 + usize::from(token.is_some()));
        for body in bodies {
            assert_eq!(plain(&creds, body, UNSIGNED_PAYLOAD), first);
            let hash = hex::encode(Sha256::digest(body));
            let req = Request { body, ..request(&[]) };
            assert_eq!(plain(&creds, b"other", &hash), sign(&creds, SCOPE, &req, now));
        }
    }
    done(12, &[]);
}
