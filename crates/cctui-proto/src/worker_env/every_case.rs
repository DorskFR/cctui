use serde_json::json;

use super::*;

/// Names the server may set and a caller may not; `*` stands for any text.
const SERVER_ONLY: &str =
    "CCTUI_CODEX_CONFIG_TOML *_PROXY SSL_CERT_FILE SSL_CERT_DIR CURL_CA_BUNDLE";
/// Names not even the server may set: the dispatcher's own, and what root's tools obey.
const NOBODY: &str = "CCTUI_* SESSION_ID REPLY_URL TASK_* WORKER_* GUARD_* PROXY_* POLICY_* CONTEXT_* \
    KUBERNETES_* PRIVATE_ALLOW_FILE TERMINATION_LOG DISPATCH_ENV_URL NET_MODE ACP_AGENTS \
    WARM_REPO_DIR PACK_WORKSPACE_DIR CODEX_PACKAGE_DIR RESOLV_CONF DAEMON_PID IFS \
    AWS_CONTAINER_CREDENTIALS_FULL_URI AWS_WEB_IDENTITY_TOKEN_FILE \
    AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE AZURE_FEDERATED_TOKEN_FILE LD_* DYLD_* GIT_* BASH_ENV \
    ENV PATH HOME XDG_CONFIG_HOME CURL_HOME SSH_ASKPASS SSLKEYLOGFILE GCONV_PATH OPENSSL_* \
    XTABLES_LIBDIR LOCALDOMAIN HOSTALIASES CODEX_HOME \
    CLAUDE_CONFIG_DIR OPENCODE_CONFIG_DIR";
/// Open all the same: which pack, and who commits. `CONTEXT_PACK_TOKEN_FROM` is not.
const OPEN: &str = "CONTEXT_PACK_* GIT_AUTHOR_* GIT_COMMITTER_*";
/// Names a plugin may not take on top of these.
const NOT_FOR_PLUGINS: &str = "HOME SHELL USER NODE_OPTIONS TMPDIR XDG_CONFIG_HOME ANTHROPIC_* \
    CLAUDE_* OPENAI_* FIREWORKS_* CODEX_* GEMINI_* GOOGLE_* QWEN_* GOOSE_*";

fn listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|pattern| match pattern.split_once('*') {
        Some((start, end)) => {
            name.len() >= pattern.len() - 1 && name.starts_with(start) && name.ends_with(end)
        }
        None => name == pattern,
    })
}

/// Every pattern filled in and bare, and the same with a letter added or missing at either end,
/// in capitals, in small letters and mixed.
fn names() -> Vec<String> {
    let mut out = vec!["FEATURE".to_owned(), "CONTEXT_PACK_TOKEN_FROM".to_owned()];
    for pattern in
        [SERVER_ONLY, NOBODY, OPEN, NOT_FOR_PLUGINS].iter().flat_map(|l| l.split_whitespace())
    {
        for full in [pattern.replace('*', ""), pattern.replace('*', "X1")] {
            out.push(format!("X{full}"));
            out.push(format!("{full}X"));
            out.push(full[1..].to_owned());
            out.push(full[..full.len() - 1].to_owned());
            out.push(full);
        }
    }
    let mixed = |n: &String| n[..n.len().min(1)].to_owned() + &n.to_lowercase()[n.len().min(1)..];
    let small: Vec<_> = out.iter().flat_map(|n| [n.to_lowercase(), mixed(n)]).collect();
    out.extend(small);
    out.extend(["", "1A", "A-B", "A B", "PATH=/x", "É"].map(Into::into));
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether nobody but the dispatcher may set `name`, and whether a caller may not.
fn owners(name: &str) -> (bool, bool) {
    let name = name.to_uppercase();
    let open = listed(OPEN, &name) && name != "CONTEXT_PACK_TOKEN_FROM";
    let dispatcher = listed(NOBODY, &name) && !open && name != "CCTUI_CODEX_CONFIG_TOML";
    (dispatcher, dispatcher || listed(SERVER_ONLY, &name))
}

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A caller may set any name that is on neither list, whatever its letter case; the server may
/// also set the names it lists itself, spelled the same, unless they are the dispatcher's. The
/// refusal names the key. What is no variable name is refused to both. Bound: every name of the
/// lists and its neighbours, listed as the server's, listed in other letters, or not listed.
#[test]
fn a_reserved_name_is_refused_unless_the_server_set_it() {
    let names = names();
    for name in &names {
        let (dispatcher, reserved) = owners(name);
        assert_eq!(is_reserved_env_key(name), reserved, "{name}");
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let formed = !name.is_empty()
            && name.chars().all(word)
            && !name.starts_with(|c: char| c.is_ascii_digit());
        assert_eq!(is_operator_only(name), !formed || dispatcher, "{name}");
        let other_case = if name.to_lowercase() == *name { "OTHER" } else { &name.to_lowercase() };
        for (listed, may) in [
            (json!([name]), !dispatcher),
            (json!([1, "OTHER", name]), !dispatcher),
            (json!([other_case]), !reserved),
            (json!(name), !reserved),
            (json!(null), !reserved),
        ] {
            let payload = json!({ "env": { "OK": "1", name: "x" }, "server_env_keys": listed });
            let told = [check_payload_env(&payload), check_caller_payload_env(&payload)];
            assert_eq!(told[0].is_ok(), formed && (may || !reserved), "{payload}");
            assert_eq!(told[1].is_ok(), formed && !reserved, "{payload}");
            let says = |e: &String| e.contains(&format!("`{name}`"));
            assert!(told.iter().all(|t| t.as_ref().err().is_none_or(says)), "{told:?}");
        }
    }
    for payload in [json!({}), json!(null), json!({ "env": null }), json!({ "env": {} })] {
        assert_eq!(check_payload_env(&payload), Ok(()));
        assert_eq!(check_caller_payload_env(&payload), Ok(()));
    }
    searched(names.len() * 5 + 4);
}

/// One allowed key never hides a refused one. Bound: every pair out of a free name, one of the
/// server's and one of the dispatcher's, with every choice of names listed as the server's.
#[test]
fn each_key_of_a_payload_is_judged() {
    let keys = [
        ("FREE", 0),
        ("CCTUI_CODEX_CONFIG_TOML", 1),
        ("PATH", 2),
        ("SESSION_ID", 2),
        ("ZZ_PROXY", 1),
    ];
    let mut cases = 0;
    for (a, x) in keys {
        for (b, y) in keys {
            for bits in 0..32_u8 {
                cases += 1;
                let of_server = |k: &str| {
                    keys.iter().zip(0..).any(|((n, _), i)| *n == k && bits & (1 << i) != 0)
                };
                let listed: Vec<_> =
                    keys.map(|k| k.0).into_iter().filter(|k| of_server(k)).collect();
                let payload = json!({ "env": { a: "", b: "" }, "server_env_keys": listed });
                let may = |k, tier| tier == 0 || tier == 1 && of_server(k);
                assert_eq!(
                    check_payload_env(&payload).is_ok(),
                    may(a, x) && may(b, y),
                    "{payload}"
                );
                assert_eq!(check_caller_payload_env(&payload).is_ok(), x + y == 0, "{payload}");
            }
        }
    }
    searched(cases);
}

/// A plugin's name is 1 to 64 capital letters, digits and `_`, starts with a letter, and is on
/// none of the lists. Bound: every text of up to three characters out of nine, the lists and
/// their neighbours, and both sides of 64.
#[test]
fn a_plugin_name_is_well_formed_and_free() {
    let letters = ['A', 'Z', 'a', '0', '9', '_', '-', ' ', 'É'];
    let mut all = names();
    all.extend([1, 63, 64, 65].map(|n| "A".repeat(n)));
    for a in letters {
        all.push(a.into());
        for b in letters {
            all.push([a, b].iter().collect());
            all.extend(letters.map(|c| [a, b, c].iter().collect::<String>()));
        }
    }
    for name in &all {
        let allowed = |c: char| matches!(c, 'A'..='Z' | '0'..='9' | '_');
        let formed = name.starts_with(|c: char| c.is_ascii_uppercase())
            && name.chars().all(allowed)
            && name.len() < 65;
        let free = !owners(name).1 && !listed(NOT_FOR_PLUGINS, name);
        assert_eq!(valid_plugin_env_name(name), formed && free, "{name}");
    }
    searched(all.len());
}
