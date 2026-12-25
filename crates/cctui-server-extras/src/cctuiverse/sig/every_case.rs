//! Every small change to a signed request, every order of its parameters, every second of skew.

use super::*;

const KEYID: Uuid = Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
const NONCE: &str = "AbCd-_0123456789zZ";
const PATH: &str = "/cctuiverse/v1/join";
const BODY: &[u8] = b"{\"a\":\"\xc3\xa9\"}";
const NOW: i64 = 1_700_000_000;

fn done(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The secret key of RFC 8032, test 1.
fn seed() -> Seed {
    let hex = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    Seed::from_bytes(&hex::decode(hex).unwrap()).unwrap()
}

/// Its public key, as published.
fn public() -> Vec<u8> {
    hex::decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a").unwrap()
}

fn signed() -> Signed {
    sign(&seed(), "POST", PATH, BODY, KEYID, NOW, NONCE)
}

fn check(headers: &Signed) -> Result<String, SigError> {
    verify(headers, "POST", PATH, BODY, NOW, KEYID, &public())
}

/// Headers around parameters of our choice, with a signature that is right for them.
fn signed_with(params: &str) -> Signed {
    let digest = content_digest(BODY);
    let base = signature_base("POST", PATH, &digest, params);
    let sig = STANDARD.encode(seed().sign_bytes(base.as_bytes()));
    Signed {
        content_digest: digest,
        signature_input: format!("sig1={params}"),
        signature: format!("sig1=:{sig}:"),
    }
}

/// The text with each letter changed, taken out, doubled up with another, or everything from it
/// on cut off.
fn altered(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, c) in text.char_indices() {
        let (before, rest) = text.split_at(at);
        let after = &rest[c.len_utf8()..];
        let other = if c == 'A' { 'B' } else { 'A' };
        out.push(format!("{before}{other}{after}"));
        out.push(format!("{before}{after}"));
        out.push(format!("{before}{other}{rest}"));
        out.push(before.to_owned());
    }
    out
}

/// A request with any one letter of any of its three headers changed, removed or added, or a
/// header cut anywhere, is refused. Blanks around a header are no change.
#[test]
fn no_altered_header_is_accepted() {
    let good = signed();
    let blank = |s: &str| format!(" {s}\t");
    let spaced = Signed {
        content_digest: blank(&good.content_digest),
        signature_input: blank(&good.signature_input),
        signature: blank(&good.signature),
    };
    assert_eq!(check(&good), Ok(NONCE.to_owned()));
    assert_eq!(check(&spaced), Ok(NONCE.to_owned()));
    let mut all: Vec<Signed> = Vec::new();
    for content_digest in altered(&good.content_digest) {
        all.push(Signed { content_digest, ..good.clone() });
    }
    for signature_input in altered(&good.signature_input) {
        all.push(Signed { signature_input, ..good.clone() });
    }
    for signature in altered(&good.signature) {
        all.push(Signed { signature, ..good.clone() });
    }
    let wrong: Vec<String> =
        all.iter().filter(|h| check(h).is_ok()).map(|h| format!("{h:?}")).collect();
    done(all.len(), &wrong);
}

/// The same signature under any other method, path, body, key id or public key is refused: every
/// one-letter change of path and body, every one-bit change of the two keys.
#[test]
fn no_other_request_is_accepted() {
    let good = signed();
    let key = public();
    let refused = |method: &str, path: &str, body: &[u8], keyid: Uuid, key: &[u8]| {
        verify(&good, method, path, body, NOW, keyid, key).is_err()
    };
    assert!(!refused("POST", PATH, BODY, KEYID, &key));
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut note = |refused: bool, what: String| {
        cases += 1;
        if !refused {
            wrong.push(what);
        }
    };
    for method in ["", "GET", "PUT", "POS", "POSTS", "POST ", "PATCH", "DELETE"] {
        note(refused(method, PATH, BODY, KEYID, &key), format!("method {method:?}"));
    }
    let mut paths = altered(PATH);
    paths.extend(["/", "?a=1", "#a", "\n", " "].map(|end| format!("{PATH}{end}")));
    paths.push(PATH.to_uppercase());
    for path in &paths {
        note(refused("POST", path, BODY, KEYID, &key), format!("path {path:?}"));
    }
    for body in altered(std::str::from_utf8(BODY).unwrap()) {
        note(refused("POST", PATH, body.as_bytes(), KEYID, &key), format!("body {body:?}"));
    }
    for bit in 0..128 {
        let other = Uuid::from_u128(KEYID.as_u128() ^ (1 << bit));
        note(refused("POST", PATH, BODY, other, &key), format!("key id {other}"));
    }
    for bit in 0..256 {
        let mut other = key.clone();
        other[bit / 8] ^= 1 << (bit % 8);
        note(refused("POST", PATH, BODY, KEYID, &other), format!("key bit {bit}"));
    }
    for len in 0..32 {
        note(refused("POST", PATH, BODY, KEYID, &key[..len]), format!("key of {len} bytes"));
    }
    done(cases, &wrong);
}

/// The parameters may come in any order, but each of the four exactly once and nothing else:
/// all sequences of up to four from eleven parts, and a fifth part at every place. The right
/// ones are also signed and accepted as they stand.
#[test]
fn each_parameter_comes_exactly_once() {
    let parts = [
        format!("created={NOW}"),
        format!("nonce=\"{NONCE}\""),
        format!("keyid=\"{KEYID}\""),
        "alg=\"ed25519\"".to_owned(),
        "alg=\"hmac-sha256\"".to_owned(),
        "alg=ed25519".to_owned(),
        format!("nonce={NONCE}"),
        "tag=\"x\"".to_owned(),
        format!("Created={NOW}"),
        "created".to_owned(),
        String::new(),
    ];
    let text = |picked: &[usize]| {
        picked.iter().fold(COMPONENTS.to_owned(), |all, p| all + ";" + &parts[*p])
    };
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut picks: Vec<Vec<usize>> = vec![Vec::new()];
    for length in 0..=4 {
        for picked in &picks {
            cases += 1;
            let complete = length == 4 && (0..4).all(|p| picked.contains(&p));
            let params = text(picked);
            let got = parse_input(&format!("sig1={params}"));
            let as_expected = got.map_or(!complete, |got| {
                complete
                    && (got.created, got.nonce.as_str(), got.keyid) == (NOW, NONCE, KEYID)
                    && got.params == params
                    && check(&signed_with(&params)) == Ok(NONCE.to_owned())
            });
            if !as_expected {
                wrong.push(params);
            }
        }
        if length < 4 {
            picks = picks
                .iter()
                .flat_map(|p| (0..parts.len()).map(move |next| [p.as_slice(), &[next]].concat()))
                .collect();
        }
    }
    for at in 0..=4 {
        for extra in 0..parts.len() {
            cases += 1;
            let mut picked = vec![0, 1, 2, 3];
            picked.insert(at, extra);
            let params = text(&picked);
            if check(&signed_with(&params)) != Err(SigError::Malformed) {
                wrong.push(params);
            }
        }
    }
    done(cases, &wrong);
}

/// Only the one list of covered parts is accepted, even when the signature over another list is
/// right: leaving one out would leave it unsigned.
#[test]
fn nothing_may_be_left_uncovered() {
    let good = signature_params(NOW, NONCE, KEYID);
    let rest = good.strip_prefix(COMPONENTS).unwrap();
    assert_eq!(check(&signed_with(&good)), Ok(NONCE.to_owned()));
    let mut lists: Vec<String> = altered(COMPONENTS);
    let names = ["\"@method\"", "\"@path\"", "\"content-digest\"", "\"@query\""];
    let mut picks: Vec<Vec<&str>> = vec![Vec::new()];
    for _ in 0..4 {
        picks = picks
            .iter()
            .flat_map(|p| names.iter().map(move |n| [p.as_slice(), &[*n]].concat()))
            .collect();
        lists.extend(picks.iter().map(|p| format!("({})", p.join(" "))));
    }
    lists.extend(["()", "", " ", "x"].map(ToOwned::to_owned));
    lists.push(format!("{COMPONENTS}x"));
    lists.push(format!("{COMPONENTS} "));
    lists.retain(|list| list != COMPONENTS);
    let wrong: Vec<String> = lists
        .iter()
        .filter(|list| check(&signed_with(&format!("{list}{rest}"))) != Err(SigError::Malformed))
        .cloned()
        .collect();
    done(lists.len(), &wrong);
}

/// A request is good for 60 s before and after its own time, and at no other second: every
/// second within 200, and both ends of the number range, which must not panic.
#[test]
fn the_skew_has_the_right_edges() {
    let good = signed();
    let key = public();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for apart in -200..=200 {
        cases += 1;
        let got = verify(&good, "POST", PATH, BODY, NOW + apart, KEYID, &key).map(|_| ());
        let want = if (-60..=60).contains(&apart) { Ok(()) } else { Err(SigError::Skew) };
        if got != want {
            wrong.push(format!("{apart} s: {got:?}"));
        }
    }
    let ends = [i64::MIN, i64::MIN + 60, i64::MIN + 61, -61, -60, 0, i64::MAX - 60, i64::MAX];
    for created in ends {
        for now in ends {
            cases += 1;
            let headers = sign(&seed(), "POST", PATH, BODY, KEYID, created, NONCE);
            let got = verify(&headers, "POST", PATH, BODY, now, KEYID, &key).is_ok();
            if got != ((i128::from(created) - i128::from(now)).abs() <= 60) {
                wrong.push(format!("made at {created}, now {now}: {got}"));
            }
        }
    }
    done(cases, &wrong);
}

/// A nonce has 16 to 64 letters, digits, dashes or underscores: every length up to 80, and every
/// ASCII sign and some others at the start, inside and at the end.
#[test]
fn a_nonce_is_plain_and_long_enough() {
    let plain = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut expect = |nonce: String, good: bool| {
        cases += 1;
        let got = check(&signed_with(&signature_params(NOW, &nonce, KEYID)));
        let as_expected = match &got {
            Ok(back) => good && *back == nonce,
            Err(why) => !good && *why == SigError::Malformed,
        };
        if !as_expected {
            wrong.push(format!("{nonce:?}: {got:?}"));
        }
    };
    for length in 0..=80 {
        expect("a".repeat(length), (16..=64).contains(&length));
    }
    for c in (0..128u8).map(char::from).chain(['é', '日', '٣', '\u{200b}']) {
        for (before, after) in [("", 19), ("aaaaaaaa", 11), ("aaaaaaaaaaaaaaaaaaa", 0)] {
            expect(format!("{before}{c}{}", "a".repeat(after)), plain.contains(c));
        }
    }
    done(cases, &wrong);
}

/// The signature with the group order of Ed25519 (RFC 8032, 5.1) added to its second half
/// satisfies the same equation, but is a changed signature and refused.
fn with_order_added(sig: &[u8]) -> Vec<u8> {
    let order =
        hex::decode("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010").unwrap();
    let mut out = sig.to_vec();
    let mut carry = 0;
    for (byte, add) in out[32..].iter_mut().zip(order) {
        let sum = u16::from(*byte) + u16::from(add) + carry;
        *byte = sum.to_le_bytes()[0];
        carry = sum >> 8;
    }
    assert_eq!(carry, 0);
    out
}

/// The right 64 bytes are accepted in one spelling only, and no other bytes at all.
#[test]
fn a_signature_has_one_spelling() {
    let good = signed();
    let b64 = good.signature.strip_prefix("sig1=:").and_then(|s| s.strip_suffix(':')).unwrap();
    let raw = STANDARD.decode(b64).unwrap();
    let mut others: Vec<String> = [
        hex::encode(&raw),
        b64.trim_end_matches('=').to_owned(),
        format!("{b64}="),
        format!(" {b64}"),
        format!("{b64}:"),
        format!("{b64}:, sig1=:{b64}"),
        URL_SAFE_NO_PAD.encode(&raw),
        STANDARD.encode(with_order_added(&raw)),
        STANDARD.encode([&raw[32..], &raw[..32]].concat()),
        STANDARD.encode([raw.as_slice(), &[0]].concat()),
    ]
    .map(|s| format!("sig1=:{s}:"))
    .to_vec();
    others.extend((0..64).map(|len| format!("sig1=:{}:", STANDARD.encode(&raw[..len]))));
    // The last letter before the padding carries four bits that mean nothing.
    let (body, last) = b64.trim_end_matches('=').split_at(85);
    for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".chars() {
        if !last.contains(c) {
            others.push(format!("sig1=:{body}{c}==:"));
        }
    }
    others.extend([
        format!("sig2=:{b64}:"),
        format!("SIG1=:{b64}:"),
        format!("sig1={b64}"),
        format!("sig1=\"{b64}\""),
        format!("sig1=:{b64}"),
        format!("sig2=:{b64}:, {}", good.signature),
        b64.to_owned(),
    ]);
    let wrong: Vec<String> = others
        .iter()
        .filter(|signature| {
            check(&Signed { signature: (*signature).clone(), ..good.clone() }).is_ok()
        })
        .cloned()
        .collect();
    done(others.len(), &wrong);
}

/// What is signed is accepted and gives back its nonce, for every mix of method, path, body,
/// key id and nonce; no header shows the seed; a seed is 32 bytes and nothing else.
#[test]
fn what_is_signed_is_accepted() {
    let seed = seed();
    let secrets = [hex::encode(seed.as_bytes()), STANDARD.encode(seed.as_bytes())];
    let long = [0xff; 4096];
    assert_eq!(seed.public_key().to_vec(), public());
    let mut cases = 0;
    let mut wrong = Vec::new();
    for method in ["POST", "patch"] {
        for path in ["/", "", PATH, "/a%20b/é", "/a//b;c=\"d\""] {
            for body in [&b""[..], b"\0", b"\r\n", BODY, &long] {
                for keyid in [Uuid::nil(), KEYID] {
                    for nonce in [NONCE, "----------------"] {
                        cases += 1;
                        let headers = sign(&seed, method, path, body, keyid, NOW, nonce);
                        let got = verify(&headers, method, path, body, NOW, keyid, &public());
                        let text = format!("{headers:?}");
                        if got.as_deref() != Ok(nonce) || secrets.iter().any(|s| text.contains(s)) {
                            wrong.push(format!("{method} {path} {keyid} {nonce}: {got:?}"));
                        }
                    }
                }
            }
        }
    }
    for len in 0..=65 {
        cases += 1;
        if Seed::from_bytes(&vec![7; len]).is_some() != (len == 32) {
            wrong.push(format!("a seed of {len} bytes"));
        }
    }
    done(cases, &wrong);
}

/// The three headers are taken only together, each into its own place, and only if readable:
/// each one there, missing or not ASCII.
#[test]
fn all_three_headers_are_needed() {
    let names = ["content-digest", "signature-input", "signature"];
    let mut wrong = Vec::new();
    for state in 0..27 {
        let states = [state % 3, state / 3 % 3, state / 9];
        let mut map = axum::http::HeaderMap::new();
        for (name, state) in names.into_iter().zip(states) {
            let value = if state == 1 { name.as_bytes() } else { "é".as_bytes() };
            if state != 0 {
                map.insert(name, axum::http::HeaderValue::from_bytes(value).unwrap());
            }
        }
        let want = (states == [1, 1, 1]).then(|| Signed {
            content_digest: names[0].to_owned(),
            signature_input: names[1].to_owned(),
            signature: names[2].to_owned(),
        });
        if from_headers(&map) != want {
            wrong.push(format!("{states:?}"));
        }
    }
    done(27, &wrong);
}
