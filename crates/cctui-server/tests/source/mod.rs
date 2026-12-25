use std::path::{Path, PathBuf};

pub fn crates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

pub fn is_test_path(path: &Path) -> bool {
    let path = path.strip_prefix(crates_dir()).unwrap_or(path);
    path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "benches")))
        || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            n.ends_with("tests.rs") || n.ends_with("_test.rs") || n == "test_support.rs"
        })
}

pub fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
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
pub fn production_lines(source: &str) -> Vec<String> {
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
