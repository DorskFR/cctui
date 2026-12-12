use std::path::{Path, PathBuf};

const KERNEL: &str = "cctui-server-kernel";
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
