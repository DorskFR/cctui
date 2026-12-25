//! Every small change to a signed token, every mix of token parts, keys and times.

use super::test_keys::pod_claims;
use super::*;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};

const ISS: &str = "https://oidc.example.test/id/cluster-a";
const NOW: i64 = 1_800_000_000;
const JOB: &str = "cctui-worker-0123456789ab";
const HEADER: &str = r#"{"alg":"ES256","kid":"k1"}"#;

fn done(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Signs any header and claims, so that only the rule under test can refuse the token.
struct Issuer {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl Issuer {
    fn new() -> Self {
        let rng = SystemRandom::new();
        let alg = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap();
        Self { pair, rng }
    }

    fn sign(&self, header: &str, claims: &str) -> String {
        let input =
            format!("{}.{}", URL_SAFE_NO_PAD.encode(header), URL_SAFE_NO_PAD.encode(claims));
        let sig = self.pair.sign(&self.rng, input.as_bytes()).unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref()))
    }

    fn jwk(&self, kid: Option<&str>) -> Jwk {
        let point = self.pair.public_key().as_ref();
        Jwk {
            kty: "EC".to_owned(),
            kid: kid.map(ToOwned::to_owned),
            crv: Some("P-256".to_owned()),
            x: Some(URL_SAFE_NO_PAD.encode(&point[1..33])),
            y: Some(URL_SAFE_NO_PAD.encode(&point[33..])),
            ..Jwk::default()
        }
    }

    fn jwks(&self) -> Jwks {
        Jwks { keys: vec![self.jwk(Some("k1"))] }
    }
}

fn claims(pod: &str) -> String {
    pod_claims(ISS, "cctui", pod, NOW).to_string()
}

fn check(token: &str, jwks: &Jwks) -> Result<PodIdentity, Rejection> {
    parse(token).and_then(|t| verify(t, jwks, NOW))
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

/// A token with any one letter changed, removed or added, or cut anywhere, is refused, and the
/// reason shows neither the claims nor the signature. The last letter of the signature takes all
/// 64 values, since four of its bits carry nothing.
#[test]
fn no_altered_token_is_accepted() {
    let issuer = Issuer::new();
    let jwks = issuer.jwks();
    let token = issuer.sign(HEADER, &claims("w-aaaaa"));
    assert!(check(&token, &jwks).is_ok());
    assert!(check(&format!(" {token}\n"), &jwks).is_ok(), "blanks around it are no change");
    let mut all = altered(&token);
    let (body, last) = token.split_at(token.len() - 1);
    for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_+/=".chars() {
        if !last.contains(c) {
            all.push(format!("{body}{c}"));
        }
    }
    all.extend([format!("{token}="), format!("{token}A"), format!("{token}."), token.repeat(2)]);
    let secret: Vec<&str> = token.split('.').skip(1).map(|part| &part[20..40]).collect();
    let mut wrong = Vec::new();
    for changed in &all {
        match check(changed, &jwks) {
            Ok(_) => wrong.push(format!("accepted: {changed}")),
            Err(why) => {
                let text = format!("{why} {why:?}");
                if secret.iter().any(|part| text.contains(part)) {
                    wrong.push(format!("shown: {text}"));
                }
            }
        }
    }
    done(all.len(), &wrong);
}

/// Of all tokens put together from up to four parts, only header, claims and signature that were
/// signed together are accepted. Two tokens share a header, so both of them are.
#[test]
fn only_parts_signed_together_are_accepted() {
    let issuer = Issuer::new();
    let jwks = issuer.jwks();
    let (one, two) = (issuer.sign(HEADER, &claims("w-1")), issuer.sign(HEADER, &claims("w-2")));
    let one: Vec<&str> = one.split('.').collect();
    let two: Vec<&str> = two.split('.').collect();
    let none = URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
    let padded = format!("{}=", one[1]);
    let blocks =
        [one[0], one[1], one[2], two[1], two[2], none.as_str(), padded.as_str(), "", "e30", "é"];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut tokens: Vec<Vec<&str>> = vec![Vec::new()];
    for _ in 0..4 {
        tokens = tokens
            .iter()
            .flat_map(|t| blocks.iter().map(move |b| [t.as_slice(), &[*b]].concat()))
            .collect();
        for parts in &tokens {
            cases += 1;
            let genuine = *parts == one || *parts == two;
            if check(&parts.join("."), &jwks).is_ok() != genuine {
                wrong.push(parts.join("."));
            }
        }
    }
    done(cases, &wrong);
}

const RFC_CLAIMS: &str = "eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
/// RFC 7515 A.2, RS256: modulus and signature.
const RSA_N: &str = "ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp-Vaw-4qPCJrcS2mJPMEzP1Pt0B\
    m4d4QlL-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSHSXndS5\
    z5rexMdbBYUsLA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9kG4LT6_I5IhlJH7\
    aGhyxXFvUK-DWNmoudF8NAco9_h9iaGNj8q2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQ";
const RSA_SIG: &str = "cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2F\
    p5jujGbds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQB\
    MHlb1L07Qe7K0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeY\
    I2w9QOYEUipUTI8np6LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw";
/// RFC 7515 A.3, ES256: the point and the signature.
const EC_X: &str = "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU";
const EC_Y: &str = "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0";
const EC_SIG: &str =
    "DtEhU3ljbEg8L38VWAfUAqOyKAM6-Xx-F4GawxaepmXFCgfTjDxw5djxLa8ISlSApmWQxfKTUJqPP3-Kg6NU1Q";

fn rfc_key(kty: &str) -> Jwk {
    let text = |s: &str| Some(s.to_owned());
    if kty == "RSA" {
        Jwk { kty: kty.to_owned(), n: text(RSA_N), e: text("AQAB"), ..Jwk::default() }
    } else {
        let (crv, x, y) = (text("P-256"), text(EC_X), text(EC_Y));
        Jwk { kty: kty.to_owned(), crv, x, y, ..Jwk::default() }
    }
}

/// The keys of the RFC, whole and spoilt. The flag says whether the key still is what it was.
fn rfc_keys() -> Vec<(bool, Jwk)> {
    let (rsa, ec) = (rfc_key("RSA"), rfc_key("EC"));
    let raw = |s: &str| URL_SAFE_NO_PAD.decode(s).unwrap();
    let text = |b: &[u8]| Some(URL_SAFE_NO_PAD.encode(b));
    let point = [raw(EC_X), raw(EC_Y)].concat();
    let mut keys = vec![
        (true, Jwk { kid: Some("any".to_owned()), ..rsa.clone() }),
        (false, Jwk { kty: "EC".to_owned(), ..rsa.clone() }),
        (false, Jwk { kty: "rsa".to_owned(), ..rsa.clone() }),
        (false, Jwk { n: None, ..rsa.clone() }),
        (false, Jwk { e: None, ..rsa.clone() }),
        (false, Jwk { e: Some("Aw".to_owned()), ..rsa.clone() }),
        (false, Jwk { e: Some(String::new()), ..rsa.clone() }),
        (false, Jwk { n: text(&raw(RSA_N)[1..]), ..rsa.clone() }),
        (false, Jwk { n: text(&raw(RSA_N)[..255]), ..rsa.clone() }),
        (false, Jwk { n: Some(format!("{RSA_N}==")), ..rsa.clone() }),
        (true, ec.clone()),
        (false, Jwk { kty: "RSA".to_owned(), ..ec.clone() }),
        (false, Jwk { kty: "oct".to_owned(), ..ec.clone() }),
        (false, Jwk { crv: None, ..ec.clone() }),
        (false, Jwk { crv: Some("P-384".to_owned()), ..ec.clone() }),
        (false, Jwk { x: None, ..ec.clone() }),
        (false, Jwk { y: None, ..ec.clone() }),
        (false, Jwk { x: ec.y.clone(), y: ec.x.clone(), ..ec.clone() }),
        (false, Jwk { x: ec.y.clone(), ..ec.clone() }),
        (false, Jwk { x: Some(format!("{EC_X}=")), ..ec.clone() }),
    ];
    // The same 64 bytes, but not cut in the middle.
    for cut in (0..=64).filter(|cut| *cut != 32) {
        keys.push((false, Jwk { x: text(&point[..cut]), y: text(&point[cut..]), ..ec.clone() }));
    }
    keys.push((true, rsa));
    keys
}

/// The two signed examples of RFC 7515 verify only under their own algorithm name, with their
/// own unspoilt key and for their own text: every algorithm name with every key.
#[test]
fn the_rfc_examples_verify_only_as_published() {
    let texts =
        [("eyJhbGciOiJSUzI1NiJ9", RSA_SIG, "RS256"), ("eyJhbGciOiJFUzI1NiJ9", EC_SIG, "ES256")];
    let names =
        ["RS256", "ES256", "HS256", "RS384", "PS256", "ES384", "EdDSA", "none", "es256", ""];
    let keys = rfc_keys();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (header, sig, made_with) in texts {
        let sig = URL_SAFE_NO_PAD.decode(sig).unwrap();
        for claims in [RFC_CLAIMS, "e30"] {
            let message = format!("{header}.{claims}");
            for (whole, key) in &keys {
                for name in names {
                    cases += 1;
                    let kty = if made_with == "RS256" { "RSA" } else { "EC" };
                    let good =
                        *whole && key.kty == kty && name == made_with && claims == RFC_CLAIMS;
                    if verifies(name, key, message.as_bytes(), &sig) != good {
                        wrong.push(format!("{made_with} as {name:?} with {key:?}, {claims}"));
                    }
                }
            }
        }
    }
    done(cases, &wrong);
}

/// Each of the 256 bytes of the RFC's RSA signature and the 64 of its ECDSA one counts, and so
/// does the length.
#[test]
fn every_byte_of_a_signature_counts() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (name, kty, header, sig) in [
        ("RS256", "RSA", "eyJhbGciOiJSUzI1NiJ9", RSA_SIG),
        ("ES256", "EC", "eyJhbGciOiJFUzI1NiJ9", EC_SIG),
    ] {
        let (key, message) = (rfc_key(kty), format!("{header}.{RFC_CLAIMS}"));
        let sig = URL_SAFE_NO_PAD.decode(sig).unwrap();
        let mut changed: Vec<Vec<u8>> = (0..sig.len())
            .map(|at| {
                let mut other = sig.clone();
                other[at] ^= 1 << (at % 8);
                other
            })
            .collect();
        changed.extend((0..sig.len()).map(|len| sig[..len].to_vec()));
        changed.push([sig.as_slice(), &[0]].concat());
        changed.push([&[0], sig.as_slice()].concat());
        assert!(verifies(name, &key, message.as_bytes(), &sig));
        for other in &changed {
            cases += 1;
            if verifies(name, &key, message.as_bytes(), other) {
                wrong.push(format!("{name}: {}", URL_SAFE_NO_PAD.encode(other)));
            }
        }
    }
    done(cases, &wrong);
}

/// A token signed by the right key is still refused when its header names any algorithm but
/// ES256, or none.
#[test]
fn a_correct_signature_does_not_excuse_the_algorithm() {
    let issuer = Issuer::new();
    let mut wrong = Vec::new();
    let names = [
        "none",
        "None",
        "NONE",
        "",
        "HS256",
        "HS384",
        "HS512",
        "RS256",
        "RS384",
        "RS512",
        "PS256",
        "ES384",
        "ES512",
        "ES256K",
        "EdDSA",
        "es256",
        "ES256 ",
        " ES256",
        "ES256,none",
    ];
    for name in names {
        let token = issuer.sign(&format!(r#"{{"alg":"{name}"}}"#), &claims("w-aaaaa"));
        let want = if name == "RS256" {
            Rejection::BadSignature
        } else {
            Rejection::UnsupportedAlgorithm(name.to_owned())
        };
        if check(&token, &issuer.jwks()) != Err(want) {
            wrong.push(name.to_owned());
        }
    }
    let headers = [
        "{}",
        r#"{"kid":"k1"}"#,
        r#"{"alg":null}"#,
        r#"{"alg":["ES256"]}"#,
        r#"{"alg":"none","alg":"ES256"}"#,
        r#"{"alg":"ES256"} x"#,
        r#"{"alg":"ES256""#,
        "",
    ];
    for header in headers {
        let token = issuer.sign(header, &claims("w-aaaaa"));
        if check(&token, &issuer.jwks()) != Err(Rejection::Malformed("header")) {
            wrong.push(header.to_owned());
        }
    }
    done(names.len() + headers.len(), &wrong);
}

/// A key counts only if the token names no key or names this one: every set of up to two keys,
/// right and wrong, under three names, for every name in the token.
#[test]
fn only_the_named_key_is_tried() {
    let (issuer, stranger) = (Issuer::new(), Issuer::new());
    let mut keys = Vec::new();
    for (right, by) in [(true, &issuer), (false, &stranger)] {
        keys.extend([None, Some("a"), Some("b")].map(|kid| (right, kid, by.jwk(kid))));
    }
    let mut sets: Vec<Vec<usize>> = vec![Vec::new()];
    sets.extend((0..keys.len()).map(|k| vec![k]));
    sets.extend((0..keys.len() * keys.len()).map(|k| vec![k / keys.len(), k % keys.len()]));
    let mut cases = 0;
    let mut wrong = Vec::new();
    for named in [None, Some("a"), Some("b"), Some("c"), Some("")] {
        let kid = named.map_or_else(String::new, |kid| format!(r#","kid":"{kid}""#));
        let token = issuer.sign(&format!(r#"{{"alg":"ES256"{kid}}}"#), &claims("w-aaaaa"));
        for set in &sets {
            cases += 1;
            let jwks = Jwks { keys: set.iter().map(|k| keys[*k].2.clone()).collect() };
            let fits: Vec<bool> = set
                .iter()
                .filter(|k| named.is_none() || keys[**k].1 == named)
                .map(|k| keys[*k].0)
                .collect();
            let got = check(&token, &jwks).map(|_| ());
            let as_expected = match got {
                Ok(()) => fits.contains(&true),
                Err(Rejection::BadSignature) => !fits.is_empty() && !fits.contains(&true),
                Err(Rejection::NoKey { .. }) => fits.is_empty(),
                Err(_) => false,
            };
            if !as_expected {
                wrong.push(format!("token {named:?}, keys {set:?}: {got:?}"));
            }
        }
    }
    done(cases, &wrong);
}

/// A refusal has to give a reason that is true, and a token without any fault has to pass. It
/// expires 30 s after `exp`, begins 30 s before `nbf`, and is made for one hour and 30 s at most,
/// counted from `iat`, or from now if that is missing or still to come.
fn wrong_times(exps: &[i64], nbfs: &[Option<i64>], iats: &[Option<i64>]) -> (usize, Vec<String>) {
    let now = i128::from(NOW);
    let mut cases = 0;
    let mut wrong = Vec::new();
    for &exp in exps {
        for &nbf in nbfs {
            for &iat in iats {
                cases += 1;
                let aud = Audience::One(AUDIENCE.to_owned());
                let times = Claims { iss: ISS.to_owned(), aud, exp, nbf, iat, kubernetes: None };
                let expired = now >= i128::from(exp) + 30;
                let early = nbf.is_some_and(|nbf| now < i128::from(nbf) - 30);
                let start = iat.map_or(now, |iat| i128::from(iat).min(now));
                let long = i128::from(exp) - start > 3630;
                let got = check_times(&times, NOW);
                let as_expected = match got {
                    Ok(()) => !expired && !early && !long,
                    Err(Rejection::Expired) => expired,
                    Err(Rejection::NotYetValid) => early,
                    Err(Rejection::LifetimeTooLong(_)) => long,
                    Err(_) => false,
                };
                if !as_expected {
                    let of_now = |t: i64| i128::from(t) - now;
                    wrong.push(format!(
                        "exp {}, nbf {:?}, iat {:?} from now: {got:?}",
                        of_now(exp),
                        nbf.map(of_now),
                        iat.map(of_now)
                    ));
                }
            }
        }
    }
    (cases, wrong)
}

const EDGES: [i64; 24] = [
    -86_400, -3631, -3630, -3600, -601, -600, -31, -30, -29, -1, 0, 1, 29, 30, 31, 600, 3000, 3029,
    3030, 3031, 3600, 3629, 3630, 3631,
];

/// Every mix of `exp`, `nbf` and an `iat` in the past, one second on each side of every limit.
#[test]
fn the_times_have_the_right_edges() {
    let exps = EDGES.map(|t| NOW + t);
    let mut some: Vec<Option<i64>> = exps.iter().copied().map(Some).collect();
    some.push(None);
    let past: Vec<Option<i64>> =
        some.iter().copied().filter(|iat| iat.is_none_or(|t| t <= NOW)).collect();
    let (cases, wrong) = wrong_times(&exps, &some, &past);
    done(cases, &wrong);
}

/// An `iat` in the future does not stretch the life of a token.
#[test]
fn a_token_made_in_the_future_lives_no_longer() {
    let later = [1, 30, 31, 600, 3600, 86_400, 315_360_000];
    let exps: Vec<i64> =
        later.iter().flat_map(|t| [0, 600, 3600, 3630, 3631].map(|life| NOW + t + life)).collect();
    let iats = later.map(|t| Some(NOW + t));
    let (cases, wrong) = wrong_times(&exps, &[None, Some(NOW)], &iats);
    done(cases, &wrong);
}

/// The ends of the number range are times like any other: refused where they should be, and
/// never a panic or a wrap to the other side.
#[test]
fn times_at_the_ends_of_the_range() {
    let ends = [i64::MIN, i64::MIN + 29, i64::MIN + 30, 0, NOW, NOW + 600, i64::MAX - 30];
    let exps = [ends.as_slice(), &[i64::MAX - 29, i64::MAX]].concat();
    let mut some: Vec<Option<i64>> = exps.iter().copied().map(Some).collect();
    some.push(None);
    let (cases, wrong) = wrong_times(&exps, &some, &some);
    done(cases, &wrong);
}

/// The claims of a correctly signed token: which are accepted and which refused, and why. A
/// claim given twice is refused, whichever of the two would do.
#[test]
fn signed_claims_are_still_checked() {
    let issuer = Issuer::new();
    let jwks = issuer.jwks();
    let whole = claims("w-aaaaa");
    let aud = r#""aud":["cctui"]"#;
    let exp = format!(r#""exp":{}"#, NOW + 600);
    let pod = r#""pod":{"name":"w-aaaaa","uid":"pod-uid-1"}"#;
    let bad = || Err(Rejection::Malformed("claims"));
    let table = [
        (aud, r#""aud":"cctui""#, Ok(())),
        (aud, r#""aud":["x","cctui"]"#, Ok(())),
        (aud, r#""aud":[]"#, Err(Rejection::WrongAudience)),
        (aud, r#""aud":"""#, Err(Rejection::WrongAudience)),
        (aud, r#""aud":["CCTUI"]"#, Err(Rejection::WrongAudience)),
        (aud, r#""aud":"cctui2""#, Err(Rejection::WrongAudience)),
        (aud, r#""aud":["cctu","cctui "]"#, Err(Rejection::WrongAudience)),
        (aud, r#""aud":null"#, bad()),
        (aud, r#""aud":[["cctui"]]"#, bad()),
        (aud, r#""aud":["x"],"aud":["cctui"]"#, bad()),
        (aud, r#""aud":["cctui"],"aud":["x"]"#, bad()),
        (aud, r#""x":0"#, bad()),
        (exp.as_str(), r#""x":0"#, bad()),
        (exp.as_str(), r#""exp":null"#, bad()),
        (exp.as_str(), r#""exp":"1800000600""#, bad()),
        (exp.as_str(), r#""exp":1e99"#, bad()),
        (exp.as_str(), r#""exp":9223372036854775808"#, bad()),
        (exp.as_str(), r#""exp":1,"exp":1800000600"#, bad()),
        (pod, r#""x":0"#, Err(Rejection::NotAPod)),
        (pod, r#""pod":null"#, Err(Rejection::NotAPod)),
        (pod, r#""pod":{"name":"w-aaaaa"}"#, bad()),
        (pod, r#""pod":{"uid":"pod-uid-1"}"#, bad()),
        (r#""kubernetes.io":"#, r#""kubernetes":"#, Err(Rejection::NotAPod)),
        (r#""namespace":"cctui""#, r#""x":0"#, bad()),
    ];
    let mut wrong = Vec::new();
    for (from, to, want) in &table {
        assert_eq!(whole.matches(*from).count(), 1, "{from} in {whole}");
        let token = issuer.sign(HEADER, &whole.replacen(*from, to, 1));
        let got = check(&token, &jwks).map(|_| ());
        if got != *want {
            wrong.push(format!("{from} -> {to}: {got:?}"));
        }
    }
    let got = check(&issuer.sign(HEADER, &whole), &jwks);
    let want = PodIdentity {
        issuer: ISS.to_owned(),
        namespace: "cctui".to_owned(),
        pod_name: "w-aaaaa".to_owned(),
        pod_uid: "pod-uid-1".to_owned(),
        service_account: Some("worker".to_owned()),
    };
    assert_eq!(got, Ok(want));
    done(table.len() + 1, &wrong);
}

/// A pod belongs to the Job only if its name is the Job's, a dash and five small letters or
/// digits: every ending of up to six signs from five kinds, and the names of near Jobs.
#[test]
fn only_the_pods_of_the_job_are_bound() {
    let id = |namespace: &str, pod_name: String| PodIdentity {
        issuer: ISS.to_owned(),
        namespace: namespace.to_owned(),
        pod_name,
        pod_uid: "u".to_owned(),
        service_account: None,
    };
    let grow = |from: &[String], signs: &[&str]| -> Vec<String> {
        from.iter().flat_map(|s| signs.iter().map(move |c| format!("{s}{c}"))).collect()
    };
    let mut good = vec!["-".to_owned()];
    for _ in 0..5 {
        good = grow(&good, &["a", "7"]);
    }
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut endings = vec![String::new()];
    for length in 0..=6 {
        for ending in &endings {
            cases += 1;
            let bound = check_binding(&id("ns", format!("{JOB}{ending}")), "ns", JOB).is_ok();
            if bound != (length == 6 && good.contains(ending)) {
                wrong.push(ending.clone());
            }
        }
        if length < 6 {
            endings = grow(&endings, &["-", "a", "7", "A", "é"]);
        }
    }
    for (pod, namespace) in [
        (format!("{JOB}-aaaaaa"), "ns"),
        (format!("{JOB}-aaaaa\n"), "ns"),
        (format!("{JOB}-aaaaa-aaaaa"), "ns"),
        (format!("x{JOB}-aaaaa"), "ns"),
        (format!("{}-aaaaa", &JOB[1..]), "ns"),
        (format!("{}-aaaaa", &JOB[..JOB.len() - 1]), "ns"),
        (format!("{}-aaaaa", JOB.to_uppercase()), "ns"),
        (format!("{JOB}-aaaaa"), "NS"),
        (format!("{JOB}-aaaaa"), "ns2"),
        (format!("{JOB}-aaaaa"), "n"),
        (format!("{JOB}-aaaaa"), ""),
    ] {
        cases += 1;
        if check_binding(&id(namespace, pod.clone()), "ns", JOB).is_ok() {
            wrong.push(format!("{namespace}/{pod}"));
        }
    }
    done(cases, &wrong);
}
