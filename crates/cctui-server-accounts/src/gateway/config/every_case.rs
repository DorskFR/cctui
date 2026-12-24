//! Every call a harness can make through the gateway, in every spelling and with every small
//! detour in its path, and what a stored setting is read as.

use super::*;
use serde_json::{Value, json};

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

const FAMILIES: [Family; 4] =
    [Family::Anthropic, Family::Openai, Family::Fireworks, Family::Google];

/// A path, whether all below it is open too, and its methods for each of the [`FAMILIES`].
const CALLS: [(&str, bool, [&str; 4]); 15] = [
    ("/v1/messages", false, ["POST", "", "", ""]),
    ("/v1/messages/count_tokens", false, ["POST", "", "", ""]),
    ("/v1/complete", false, ["POST", "", "", ""]),
    ("/v1/models", true, ["GET", "", "", "GET POST"]),
    ("/v1beta/models", true, ["", "", "", "GET POST"]),
    ("/responses", true, ["", "GET POST", "", ""]),
    ("/images/generations", false, ["", "POST", "", ""]),
    ("/images/edits", false, ["", "POST", "", ""]),
    ("/chat/completions", false, ["", "POST", "POST", ""]),
    ("/completions", false, ["", "POST", "POST", ""]),
    ("/embeddings", false, ["", "", "POST", ""]),
    ("/models", true, ["", "GET", "GET", ""]),
    ("/me", false, [""; 4]),
    ("/v1/organizations", false, [""; 4]),
    ("/api/oauth/usage", false, [""; 4]),
];

/// The account's credential goes only to the calls a harness makes: for each family, path (alone,
/// with a slash, one below, or a longer word) and method, plain or with any one letter encoded.
#[test]
fn only_the_calls_of_the_family_are_forwarded() {
    let mut cases = 0;
    for (path, below, by_family) in CALLS {
        for (family, methods) in FAMILIES.into_iter().zip(by_family) {
            for (end, inside) in
                [("", true), ("/", true), ("/x", below), ("/x/y/", below), ("x", false)]
            {
                let tail = format!("{path}{end}");
                for method in ["GET", "POST", "post", "PUT", "DELETE", ""] {
                    let named = method.to_uppercase();
                    let want = if !inside || methods.is_empty() {
                        Err(GatewayPathError::NotAllowed)
                    } else if methods.split(' ').any(|m| m == named) {
                        Ok(())
                    } else {
                        Err(GatewayPathError::MethodNotAllowed)
                    };
                    for i in 0..tail.len() {
                        cases += 1;
                        let (head, rest) = tail.split_at(i);
                        let spelled = match rest.as_bytes()[0] {
                            _ if i == 0 => tail.clone(),
                            c if i % 2 == 0 => format!("{head}%{c:02x}{}", &rest[1..]),
                            c => format!("{head}%{c:02X}{}", &rest[1..]),
                        };
                        let got = gateway_path_permitted(family, method, &spelled);
                        assert_eq!(got, want, "{family:?} {method} {spelled}");
                    }
                }
            }
        }
    }
    searched(cases);
}

/// A path is read as the upstream could read it, decoded: one with a dot segment, an empty one, a
/// backslash or a control character is refused, whatever else it holds. Every path of up to 3
/// parts, each as written and as it decodes.
#[test]
fn a_path_that_could_lead_elsewhere_is_refused() {
    const PARTS: [(&str, &str); 19] = [
        ("responses", "responses"),
        ("a", "a"),
        ("...", "..."),
        ("%2e.a", "..a"),
        ("%", "%"),
        ("%2", "%2"),
        ("%zz", "%zz"),
        ("%252e%252e", "%2e%2e"),
        ("%ff", "\u{fffd}"),
        ("", ""),
        (".", "."),
        ("..", ".."),
        (".%2E", ".."),
        ("%2e", "."),
        ("a%2F..", "a/.."),
        ("%2f", "/"),
        ("a\\", "\\"),
        ("%5c", "\\"),
        ("%00", "\0"),
    ];
    let mut paths: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut longest = paths.clone();
    for _ in 0..3 {
        longest = longest
            .iter()
            .flat_map(|(raw, read)| {
                PARTS.iter().map(move |(r, d)| (format!("{raw}/{r}"), format!("{read}/{d}")))
            })
            .collect();
        paths.extend_from_slice(&longest);
    }
    for (raw, read) in &paths {
        let mut parts: Vec<&str> = read.split('/').skip(1).collect();
        if parts.last() == Some(&"") {
            parts.pop();
        }
        let dots = parts.iter().any(|p| [".", ".."].contains(p));
        let empty = parts.contains(&"");
        let control = read.contains(['\\', '\0']);
        let got = gateway_path_permitted(Family::Openai, "POST", raw);
        let want = match (dots, empty, control) {
            (false, false, false) if parts.first() == Some(&"responses") => Ok(()),
            (true, false, false) => Err(GatewayPathError::DotSegment),
            (false, true, false) => Err(GatewayPathError::EmptySegment),
            (false, false, _) => Err(GatewayPathError::NotAllowed),
            // More than one trouble: refused for either.
            _ => {
                assert!(got.is_err(), "{raw:?}");
                continue;
            }
        };
        assert_eq!(got, want, "{raw:?}");
    }
    for byte in 0..=127_u8 {
        let c = char::from(byte);
        for spelled in [format!("{c}"), format!("%{byte:02x}"), format!("%{byte:02X}")] {
            assert_eq!(percent_decode(&spelled), c.to_string());
            let got =
                gateway_path_permitted(Family::Openai, "GET", &format!("/models/a{spelled}b"));
            assert_eq!(got.is_err(), c.is_control() || c == '\\', "{spelled:?}");
        }
    }
    for unrooted in ["responses", "", "http://e.com/responses", "@e.com/responses"] {
        let got = gateway_path_permitted(Family::Openai, "POST", unrooted);
        assert_eq!(got, Err(GatewayPathError::NotAllowed), "{unrooted}");
    }
    searched(paths.len() + 3 * 128 + 4);
}

/// The model of a Gemini call is what stands between `models/` and the next `:`, `/` or `?`, read
/// decoded: a call that is forwarded must not hide its model from the price and the limits.
#[test]
fn the_model_of_a_gemini_call_is_in_its_path() {
    let mut cases = 0;
    for (prefix, reads) in [
        ("/v1beta/models/", true),
        ("/v1/models/", true),
        ("/v1beta%2fmodels/", true),
        ("/%761/mode%6Cs%2F", true),
        ("/v1/model/", false),
        ("/v1alpha/models/", false),
        ("/v1beta/files/", false),
        ("v1/models/", false),
        ("/x/v1/models/", false),
    ] {
        for (spelled, model) in [
            ("gemini-2.5-pro", "gemini-2.5-pro"),
            ("gemini%2D2.5-pr%6f", "gemini-2.5-pro"),
            ("a", "a"),
            ("", ""),
        ] {
            for end in [
                "",
                ":generateContent",
                "%3AgenerateContent",
                "%3ax?alt=sse",
                "%2Fx",
                ":streamGenerateContent?alt=sse",
                "?a=b:c/d",
                "/x:y",
            ] {
                cases += 1;
                let want = (reads && !model.is_empty()).then(|| model.to_owned());
                assert_eq!(
                    google_path_model(&format!("{prefix}{spelled}{end}")),
                    want,
                    "{prefix}{spelled}{end}"
                );
            }
        }
    }
    searched(cases);
}

/// A setting that is absent or of the wrong type is the default: a token lives 12 hours, affinity
/// is on, no billing key. A key name is trimmed, a blank one is none.
#[test]
fn a_setting_that_does_not_hold_is_the_default() {
    for (raw, hours) in
        [("1", 1), ("48", 48), ("0", 12), ("-1", 12), ("", 12), ("x", 12), ("1.5", 12)]
    {
        assert_eq!(ttl_hours_from(Some(raw.to_owned())), hours, "{raw:?}");
    }
    assert_eq!(ttl_hours_from(None), 12);

    let absent = json!("absent");
    let affinities = [
        (absent.clone(), true),
        (Value::Null, true),
        (json!(true), true),
        (json!(false), false),
        (json!(0), true),
    ];
    let keys = [
        (absent.clone(), None),
        (Value::Null, None),
        (json!(""), None),
        (json!(" \t"), None),
        (json!(" k "), Some("k")),
        (json!("a b"), Some("a b")),
        (json!(7), None),
    ];
    for (affinity, on) in &affinities {
        for (key, name) in &keys {
            let mut stored = json!({"unknown": 1});
            for (field, value) in [("session_affinity", affinity), ("billing_api_key_name", key)] {
                if *value != absent {
                    stored[field] = value.clone();
                }
            }
            let got = FireworksSettings::resolve(Some(&stored));
            assert_eq!(got.session_affinity, *on, "{stored}");
            assert_eq!(got.billing_api_key_name.as_deref(), *name, "{stored}");
        }
    }
    for broken in [None, Some(Value::Null), Some(json!([false])), Some(json!("x"))] {
        let got = FireworksSettings::resolve(broken.as_ref());
        assert!(got.session_affinity && got.billing_api_key_name.is_none(), "{broken:?}");
    }
    for (langfuse, metered) in [(false, false), (false, true), (true, false), (true, true)] {
        assert_eq!(tees_response(langfuse, metered), [langfuse, metered].contains(&true));
    }
    searched(8 + affinities.len() * keys.len() + 8);
}
