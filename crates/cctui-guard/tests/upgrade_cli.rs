//! `cctui-guard upgrade-check` on a pack that is laid over another one.

use std::process::Command;

#[test]
fn a_pack_is_read_as_a_worker_would_and_no_text_of_it_is_printed() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("shared/guard-rules.md", "[look]: Read, Grep\n");
    write("mine/pack.toml", "pack_format = 1\nbase = \"../shared\"\n");
    write("mine/prompts/a.md", "# Step 1: Topsecret\n[allowed]: look\nTopsecret `git log -1`\n");
    write("mine/prompts/sub/b.md", "# Step 1: Topsecret\n[allowed]: look, Bash\n");
    write("mine/prompts/free.md", "# Step 1: Topsecret\nDo it.\n");
    let run = || {
        let mut check = Command::new(env!("CARGO_BIN_EXE_cctui-guard"));
        let out = check.arg("upgrade-check").arg(dir.path().join("mine")).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
    };

    let (code, said) = run();
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("prompts/a.md: step 1: [allowed] names only tools"), "{said}");
    assert!(said.contains("1 of 2 steps change, in 2 prompts with rules (1 without"), "{said}");
    assert!(!said.contains("Topsecret") && !said.contains("git log"), "{said}");

    write("mine/prompts/c.md", "# Step 1\n[allowed]: no-such-set\n");
    let (code, said) = run();
    assert_eq!(code, Some(1), "a prompt it can't judge is no clean result: {said}");
    assert!(said.contains("prompts/c.md: uses a set that is not defined"), "{said}");
}
