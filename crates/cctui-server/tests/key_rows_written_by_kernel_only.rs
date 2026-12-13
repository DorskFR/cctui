use std::path::{Path, PathBuf};

const KERNEL: &str = "cctui-server-kernel";
const KEY_AUTHORITY: &str = "cctui-server-kernel/src/key_authority.rs";

/// Grants no caller's credential bounds: each is minted only where its policy lives.
const SERVER_ISSUED: [(&str, &[&str]); 8] = [
    ("bootstrap_admin", &["cctui-server-kernel/src/auth.rs"]),
    ("primary", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("passkey_login", &["cctui-server-accounts/src/routes/passkeys.rs"]),
    ("device_login", &["cctui-server-accounts/src/routes/device_auth.rs"]),
    ("machine_rotation", &["cctui-server-accounts/src/identity/admin.rs"]),
    ("plugin_host", &["cctui-server-extras/src/plugin_host_token.rs"]),
    ("ephemeral_dispatch", &["cctui-server-dispatch/src/dispatch.rs"]),
    ("provisioned", &["cctui-server-dispatch/src/targets/enrollment.rs"]),
];
/// Bounded by the issuing credential; any route may call these.
const DELEGATED: [&str; 3] = ["delegated", "machine_enrollment", "dispatcher_enrollment"];
const TEST_ONLY: [&str; 1] = ["fixture"];
const FORBIDDEN: [&str; 4] =
    ["insert into auth_keys", "insert into key_acls", "delete from key_acls", "grant::fixture("];

fn crates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn is_test_path(path: &Path) -> bool {
    let path = path.strip_prefix(crates_dir()).unwrap_or(path);
    path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "benches")))
        || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.ends_with("tests.rs") || n.ends_with("_test.rs") || n == "test_support.rs"
        })
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Blanks every `#[cfg(test)]` item, keeping line numbers.
fn production_lines(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut skipping = false;
    let mut opened = false;
    let mut depth = 0usize;
    for line in source.lines() {
        if !skipping && line.trim() == "#[cfg(test)]" {
            skipping = true;
            opened = false;
            depth = 0;
            out.push(String::new());
            continue;
        }
        if !skipping {
            out.push(line.to_owned());
            continue;
        }
        out.push(String::new());
        if !opened && line.trim_start().starts_with("#[") {
            continue;
        }
        for c in line.chars() {
            match c {
                '{' => {
                    opened = true;
                    depth += 1;
                }
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        if (opened && depth == 0) || (!opened && line.trim_end().ends_with(';')) {
            skipping = false;
        }
    }
    out
}

fn offenders_in(source: &str) -> Vec<(usize, String)> {
    production_lines(source)
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let flat = line.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
            let expiry_edit = flat
                .split_once("update auth_keys")
                .is_some_and(|(_, rest)| rest.contains("expires_at"));
            (expiry_edit || FORBIDDEN.iter().any(|f| flat.contains(f)))
                .then(|| (i + 1, line.trim().to_owned()))
        })
        .collect()
}

#[test]
fn only_the_kernel_writes_key_rows() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != KERNEL) {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut offenders = Vec::new();
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        for (line, text) in offenders_in(&source) {
            offenders.push(format!("{}:{line}: {text}", file.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "key rows, grants and expiries are written only by the kernel's key_authority:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_scan_sees_the_kernel_insert_and_skips_test_items() {
    let kernel = crates_dir().join(KERNEL).join("src").join("auth.rs");
    let source = std::fs::read_to_string(kernel).unwrap();
    assert!(!offenders_in(&source).is_empty(), "the pattern matches register_key's insert");

    let sample = "fn a() {\n    q(\"INSERT INTO  auth_keys (x)\");\n}\n\
                  #[cfg(test)]\nmod tests {\n    fn b() { q(\"INSERT INTO key_acls\"); }\n}\n\
                  #[cfg(test)]\nuse x::y;\n\
                  fn c() { q(\"insert into key_acls\"); }\n\
                  fn d() { q(\"UPDATE auth_keys k SET expires_at = now()\"); }\n\
                  fn e() { q(\"UPDATE auth_keys SET revoked_at = now()\"); }\n\
                  fn f() { Grant::fixture([], None); }\n";
    let found: Vec<usize> = offenders_in(sample).into_iter().map(|(line, _)| line).collect();
    assert_eq!(found, [2, 10, 11, 13]);
}

fn relative(path: &Path) -> String {
    let path = path.strip_prefix(crates_dir()).unwrap_or(path);
    path.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Each `Grant` constructor: its name and its whole text, signature and body.
fn grant_constructors(source: &str) -> Vec<(String, String)> {
    let start = source.find("impl Grant {").expect("impl Grant");
    let block = &source[start..];
    let block = &block[..block.find("\n}\n").expect("end of impl Grant")];
    let mut fns: Vec<(String, String)> = Vec::new();
    for line in block.lines().skip(1) {
        let head = line.strip_prefix("    ").filter(|l| !l.starts_with(' '));
        let name = head.and_then(|l| {
            let rest = l.trim_start_matches("pub(crate) ").trim_start_matches("pub ");
            let rest = rest.trim_start_matches("const ");
            rest.strip_prefix("fn ").map(|r| r[..r.find(['(', '<']).unwrap_or(r.len())].to_owned())
        });
        if let Some(name) = name {
            fns.push((name, String::new()));
        }
        if let Some((_, text)) = fns.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    fns.retain(|(_, text)| {
        let signature = &text[..text.find('{').unwrap_or(text.len())];
        signature.contains("-> Self") || signature.contains("-> Option<Self>")
    });
    fns
}

fn call_sites(source: &str, name: &str) -> usize {
    let call = format!("Grant::{name}(");
    production_lines(source).iter().filter(|l| l.contains(&call)).count()
}

#[test]
fn every_grant_constructor_is_classified_and_enrollment_is_delegated() {
    let source = std::fs::read_to_string(crates_dir().join(KEY_AUTHORITY)).unwrap();
    let constructors = grant_constructors(&source);
    assert!(constructors.len() >= SERVER_ISSUED.len(), "found {constructors:?}");
    let server: Vec<&str> = SERVER_ISSUED.iter().map(|(name, _)| *name).collect();
    for (name, text) in &constructors {
        let classes = [&server[..], &DELEGATED[..], &TEST_ONLY[..]];
        assert_eq!(
            classes.iter().filter(|c| c.contains(&name.as_str())).count(),
            1,
            "Grant::{name} must be listed once: SERVER_ISSUED (with the files allowed to call \
             it), DELEGATED or TEST_ONLY"
        );
        if DELEGATED.contains(&name.as_str()) && name != "delegated" {
            assert!(text.contains("Self::delegated("), "Grant::{name} must build on delegated");
        }
    }
    for name in server.iter().chain(&DELEGATED).chain(&TEST_ONLY) {
        assert!(constructors.iter().any(|(n, _)| n == name), "Grant::{name} no longer exists");
    }
}

#[test]
fn server_issued_grants_are_minted_only_where_allowed() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    let mut stray = Vec::new();
    let mut seen: Vec<(&str, String)> = Vec::new();
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        let rel = relative(file);
        for (name, allowed) in SERVER_ISSUED {
            if call_sites(&source, name) == 0 {
                continue;
            }
            if allowed.contains(&rel.as_str()) {
                seen.push((name, rel.clone()));
            } else {
                stray.push(format!("Grant::{name} in {rel}"));
            }
        }
    }
    assert!(
        stray.is_empty(),
        "server-issued grants outside their allowlist:\n{}",
        stray.join("\n")
    );
    for (name, allowed) in SERVER_ISSUED {
        for file in allowed {
            assert!(
                seen.iter().any(|(n, f)| *n == name && f == file),
                "{file} no longer calls Grant::{name}: drop it from the allowlist"
            );
        }
    }
}

#[test]
fn the_constructor_scan_reads_signatures_and_skips_test_items() {
    let sample = "impl Grant {\n    pub fn a(x: u8) -> Self {\n        Self::delegated(x)\n    }\n\n    \
                  pub const fn b(\n        y: u8,\n    ) -> Option<Self> {\n        None\n    }\n\n    \
                  pub fn scopes(&self) -> &Set {\n        &self.s\n    }\n}\n";
    let found = grant_constructors(sample);
    let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert!(found[0].1.contains("Self::delegated("));

    let calls = "fn f() { Grant::primary(c); }\n#[cfg(test)]\nmod t {\n    fn g() { Grant::primary(c); }\n}\n";
    assert_eq!(call_sites(calls, "primary"), 1);
}
