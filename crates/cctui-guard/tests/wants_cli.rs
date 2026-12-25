//! The exit codes of `cctui-guard wants`, which the worker's start script acts on.

use std::process::Command;

fn wants(name: &str, text: Option<&str>) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_cctui-guard")).arg("wants").arg(&path).output();
    let out = out.unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn a_prompt_with_rules_ends_with_0_and_one_without_with_3() {
    let (code, said) = wants("p.md", Some("# Step 1\n[disallowed]: git push\n"));
    assert_eq!((code, said.starts_with("rules in ")), (Some(0), true), "{said}");
    let (code, said) = wants("p.md", Some("# Step 1\nFix it.\n"));
    assert_eq!((code, said.starts_with("no rules in ")), (Some(3), true), "{said}");
    assert_eq!(wants("p.json", Some("{}")).0, Some(0));
}

#[test]
fn no_answer_is_neither_of_them() {
    let (code, _) = wants("p.md", None);
    assert!(!matches!(code, Some(0 | 3)), "{code:?}");
}
