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

/// Credential writes the kernel does not make itself, each with why it stays
/// where it is: `(file, rule, reason)`.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "cctui-server-accounts/src/identity/admin.rs",
        "user_tokens insert",
        "mint_user_key writes the token listing row beside register_key; \
         key_authority::mirror_user_token is the kernel writer to move it to",
    ),
    (
        "cctui-server-dispatch/src/targets/enrollment.rs",
        "machines.key_hash",
        "the machine row carries the hash its auth_keys row authenticates, inserted in the \
         enroll transaction after enrollment_grant",
    ),
    (
        "cctui-server-dispatch/src/targets/dispatcher.rs",
        "dispatchers.key_hash",
        "the dispatcher row carries the hash live_dispatcher authenticates, inserted in the \
         enroll transaction after enrollment_grant",
    ),
    (
        "cctui-server-dispatch/src/dispatch.rs",
        "machines.key_hash",
        "the per-user dispatch machine row only ever holds an unusable 'retired:' hash",
    ),
];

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

/// Every string literal in `source`, whitespace-collapsed and lowercased, with
/// the line it starts on. Comments and char literals are skipped; a `\` line
/// continuation joins the lines it splits.
fn string_literals(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line) = (0, 1);
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && at(i + 1) == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && at(i + 1) == '*' {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && at(i + 1) == '/') {
                line += usize::from(chars[i] == '\n');
                i += 1;
            }
            i += 2;
        } else if c == '\'' {
            i += if at(i + 1) == '\\' {
                chars[i + 2..].iter().position(|&c| c == '\'').map_or(1, |p| p + 3)
            } else if at(i + 2) == '\'' {
                3
            } else {
                1
            };
        } else if c == 'r'
            && (at(i + 1) == '"' || at(i + 1) == '#')
            && !ident(at(i.wrapping_sub(1)))
        {
            let hashes = chars[i + 1..].iter().take_while(|&&c| c == '#').count();
            if at(i + 1 + hashes) != '"' {
                i += 1;
                continue;
            }
            let start = line;
            let mut text = String::new();
            i += hashes + 2;
            while i < chars.len()
                && !(chars[i] == '"'
                    && chars[i + 1..].iter().take(hashes).all(|&c| c == '#')
                    && chars.len() > i + hashes)
            {
                line += usize::from(chars[i] == '\n');
                text.push(chars[i]);
                i += 1;
            }
            i += hashes + 1;
            out.push((start, collapse(&text)));
        } else if c == '"' {
            let start = line;
            let mut text = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    if at(i + 1) == '\n' {
                        line += 1;
                        text.push(' ');
                    } else {
                        text.push(at(i + 1));
                    }
                    i += 2;
                    continue;
                }
                line += usize::from(chars[i] == '\n');
                text.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push((start, collapse(&text)));
        } else {
            i += 1;
        }
    }
    out
}

const fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// What follows each `<verb> <table>` in `sql`, where the table name ends there.
fn after<'a>(sql: &'a str, verb: &str, table: &str) -> Vec<&'a str> {
    let head = format!("{verb} {table}");
    sql.match_indices(&head)
        .map(|(at, _)| &sql[at + head.len()..])
        .filter(|rest| rest.is_empty() || rest.starts_with([' ', '(']))
        .collect()
}

/// Whether `sql` sets any of `columns` on `table`, by INSERT or UPDATE.
fn writes(sql: &str, table: &str, columns: &[&str]) -> bool {
    let inserted = after(sql, "insert into", table)
        .into_iter()
        .any(|rest| columns.iter().any(|c| rest.split(')').next().unwrap_or("").contains(c)));
    let updated = after(sql, "update", table)
        .into_iter()
        .any(|rest| columns.iter().any(|c| rest.split(" where ").next().unwrap_or("").contains(c)));
    inserted || updated
}

type Rule = (&'static str, fn(&str) -> bool);

const RULES: [Rule; 7] = [
    ("auth_keys insert", |sql| !after(sql, "insert into", "auth_keys").is_empty()),
    ("auth_keys expiry or hash", |sql| {
        after(sql, "update", "auth_keys").into_iter().any(|rest| {
            let set = rest.split(" where ").next().unwrap_or("");
            set.contains("expires_at") || set.contains("key_hash")
        })
    }),
    ("key_acls write", |sql| {
        !after(sql, "insert into", "key_acls").is_empty()
            || !after(sql, "delete from", "key_acls").is_empty()
    }),
    ("user_tokens insert", |sql| !after(sql, "insert into", "user_tokens").is_empty()),
    ("users.key_hash", |sql| writes(sql, "users", &["key_hash"])),
    ("machines.key_hash", |sql| writes(sql, "machines", &["key_hash"])),
    ("dispatchers.key_hash", |sql| writes(sql, "dispatchers", &["key_hash"])),
];

/// `(line, rule, text)` for each credential write in `source`'s production code.
fn offenders_in(source: &str) -> Vec<(usize, &'static str, String)> {
    let production = production_lines(source);
    let mut found: Vec<(usize, &'static str, String)> = string_literals(&production.join("\n"))
        .into_iter()
        .flat_map(|(line, sql)| {
            RULES
                .iter()
                .filter(|(_, hit)| hit(&sql))
                .map(|(rule, _)| (line, *rule, sql.clone()))
                .collect::<Vec<_>>()
        })
        .collect();
    for (i, line) in production.iter().enumerate() {
        if collapse(line).contains("grant::fixture(") {
            found.push((i + 1, "Grant::fixture", line.trim().to_owned()));
        }
    }
    found.sort_by_key(|(line, _, _)| *line);
    found
}

#[test]
fn only_the_kernel_writes_credentials() {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && path.file_name().is_some_and(|n| n != KERNEL) {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut offenders = Vec::new();
    let mut used = vec![false; ALLOWED.len()];
    for file in files.iter().filter(|f| !is_test_path(f)) {
        let source = std::fs::read_to_string(file).unwrap();
        let rel = relative(file);
        for (line, rule, text) in offenders_in(&source) {
            match ALLOWED.iter().position(|(f, r, _)| *f == rel && *r == rule) {
                Some(i) => used[i] = true,
                None => offenders.push(format!("{rel}:{line}: [{rule}] {text}")),
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "credentials are written only by the kernel, or by an ALLOWED entry saying why:\n{}",
        offenders.join("\n")
    );
    let stale: Vec<String> = ALLOWED
        .iter()
        .zip(used)
        .filter(|(_, used)| !used)
        .map(|((file, rule, _), _)| format!("{file} [{rule}]"))
        .collect();
    assert!(stale.is_empty(), "ALLOWED entries that no longer match:\n{}", stale.join("\n"));
}

#[test]
fn the_scan_reads_whole_literals_and_skips_test_items() {
    let kernel = crates_dir().join(KERNEL).join("src").join("auth.rs");
    let source = std::fs::read_to_string(kernel).unwrap();
    assert!(!offenders_in(&source).is_empty(), "the pattern matches register_key's insert");

    let sample = "fn a() {\n    q(\"INSERT INTO  auth_keys (x)\");\n}\n\
                  #[cfg(test)]\nmod tests {\n    fn b() { q(\"INSERT INTO key_acls\"); }\n}\n\
                  #[cfg(test)]\nuse x::y;\n\
                  fn c() { q(\"insert into key_acls\"); }\n\
                  fn d() { q(\"UPDATE auth_keys k SET expires_at = now()\"); }\n\
                  fn e() { q(\"UPDATE auth_keys SET revoked_at = now() WHERE expires_at < now()\"); }\n\
                  fn f() { Grant::fixture([], None); }\n\
                  fn g() { q(\"INSERT INTO \\\n               auth_keys (x)\"); }\n\
                  fn h() { q(\"UPDATE auth_keys \\\n         SET key_hash = $1\"); }\n\
                  fn i() { q(\"INSERT INTO user_tokens (a) VALUES ($1)\"); }\n\
                  fn j() { q(\"UPDATE users SET key_hash = $1 WHERE id = $2\"); }\n\
                  fn k() { q(\"INSERT INTO machines (id, key_hash) VALUES ($1, $2)\"); }\n\
                  fn l() { q(r#\"UPDATE dispatchers SET\n  key_hash = $1\"#); }\n\
                  fn m() { q(\"UPDATE users SET name = $1 WHERE key_hash = $2\"); }\n\
                  // q(\"INSERT INTO auth_keys\")\n\
                  fn n() { q(\"SELECT 1 FROM user_tokens_archive\"); let c = '\"'; }\n";
    let found: Vec<(usize, &str)> =
        offenders_in(sample).into_iter().map(|(line, rule, _)| (line, rule)).collect();
    assert_eq!(
        found,
        [
            (2, "auth_keys insert"),
            (10, "key_acls write"),
            (11, "auth_keys expiry or hash"),
            (13, "Grant::fixture"),
            (14, "auth_keys insert"),
            (16, "auth_keys expiry or hash"),
            (18, "user_tokens insert"),
            (19, "users.key_hash"),
            (20, "machines.key_hash"),
            (21, "dispatchers.key_hash"),
        ]
    );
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
