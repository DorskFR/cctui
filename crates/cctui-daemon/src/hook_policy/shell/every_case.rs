//! The lines a model writes all day pass both shell shims.

use crate::hook_policy::codex::interactive::opened_session;
use crate::hook_policy::no_direct_harness::launched_harness;
use crate::hook_policy::shell_quote;

const LINES: &[&str] = &[
    "ls 2>&1 | tee out.log",
    "cargo test 2>&1 | tail -40",
    "cmd > /dev/null 2>&1 || true",
    "make &> build.log",
    "make &>> build.log && echo ok",
    "echo err >&2",
    "exec 3>&1 4<f 5>&-",
    "claude --version 2>&1",
    "codex --help 2>/dev/null | head -5",
    "diff <(sort a) <(sort b)",
    "comm -12 <(git ls-files | sort) <(ls | sort) > both",
    "make > >(tee out.log) 2> >(tee err.log >&2)",
    "while read -r l; do echo \"$l\"; done < <(git status --short)",
    "git commit -m \"$(cat <<'EOF'\nfix(claude): it's the codex path (part 1\n\nDon't start `claude` here.\nEOF\n)\"",
    "gh pr create --title t --body \"$(cat <<EOF\n- it's done\nEOF\n)\" --draft",
    "cat <<EOF > doc.md\nclaude -p x\nbash -i\nEOF",
    "cat > x.py <<'PY'\nprint(\"it's\")\nPY\npython3 x.py",
    "python3 - <<'PY' | head -3\nimport os\nprint('codex')\nPY",
    "python3 - a b <<'PY'\nprint(1)\nPY",
    "bash -s <<'EOF'\nset -e\nls\nEOF",
    "cat <<-EOF\n\tvim\n\tEOF\necho done",
    "psql \"$URL\" <<SQL\nselect 'x';\nSQL",
    "env A=b cargo test",
    "env -i PATH=\"$PATH\" ls",
    "A=b C=\"d e\" make -j4",
    "time cargo build",
    "time -p make",
    "/usr/bin/time -v ls",
    "timeout 60 cargo test -p x",
    "timeout --kill-after=5 60s python3 x.py",
    "nice -n 19 make",
    "sudo systemctl restart x",
    "sudo -u postgres psql -c 'select 1'",
    "sudo -n true",
    "bash -euo pipefail -c 'ls | wc -l'",
    "bash -lc 'nvm use && npm test'",
    "bash scripts/test.sh --fast",
    "curl -fsSL https://x/install.sh | sh",
    "curl -s https://x | bash -s -- --yes",
    "cat setup.sql | psql db",
    "cat ids | xargs -I{} sh -c 'echo {}'",
    "find . -name '*.rs' -print0 | xargs -0 -n 20 grep -l codex",
    "echo $((1 + 2)) $(( (3 + 4) * 2 )) done",
    "x=$(( n << 2 )); echo $x",
    "for f in *.md; do sed -i 's/a/b/' \"$f\"; done",
    "if [[ $a == b && -f c ]]; then ls; fi",
    "[ -f x ] && . ./x || true",
    "f() { ls \"$1\"; }; f x",
    "arr=(a b c); echo \"${arr[@]}\" \"${#arr[@]}\"",
    "echo \"${x:-it's}\" '$(claude)' # bash -i",
    "printf 'a\\nb\\n' | sort | uniq -c",
    "printf $'a\\tit\\'s\\n'",
    "awk '{ print $1 }' f | sort > g",
    "jq -r '.a | .b' <<< \"$json\"",
    "rg -n 'claude|codex' src | head",
    "which claude codex; command -v gemini",
    "npx tsc --noEmit && npm run codex",
    "node -e 'console.log(1)' < /dev/null",
    "nohup python3 -u server.py > log 2>&1 &",
    "docker exec app ls /etc/codex",
    "ls ~/.claude/projects/*/memory | cat",
    "name=$(echo ${line%%(*}); echo \"$name\"",
    "printf %s ${sig#*(} ${sig%)*} ${a//;/|} ${b:-<<}",
    "echo \"${sig%%\"(\"*}\" ${x:-\"it's\"} ${x:-${y##*(}} ${x%\\}}",
    "echo $((1<<(n+1))) $(((1<<4) | 3)) $(( 1 << 2\n))",
    "((y=1<<2)); echo $y",
    "((y=1<<2)); cat <<E\nit's\nE",
    "for ((;;)); do ls; break; done",
    "for ((i=1; i<<1 < 9; i++)); do ls; done",
    "files=($(rg -l claude src)); ls \"${files[@]}\"",
    "a=(claude codex) b+=(gemini\n  opencode # it's\n)",
    "[[ $x =~ (claude|codex) ]] && ls",
    "if ! [[ $x =~ ^(a|(codex|b))$ || ( a < b && b > c ) ]]; then ls; fi",
    "case $x in claude) ls;; codex|gemini) pwd;; esac",
    "case $x in\n  # it's\n  (claude) echo it\\'s ;;\n  codex | bash)\n    ls\n    ;&\n  *) ;;\nesac 2>&1",
    "case $x in a) cat <<E;;\nclaude's (\nE\n  vim) ls\nesac",
    "case $x in a) case $y in codex) ls;; esac;; claude) pwd;; esac | sort",
];

/// Redirects, heredocs, substitutions, wrappers and pipes of ordinary work pass both shims: each
/// line alone, among others, in a substitution, a subshell, a script and a heredoc.
#[test]
fn ordinary_lines_pass() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for line in LINES {
        for text in [
            (*line).to_owned(),
            format!("cd /w\n{line}\nls"),
            format!("out=$({line}\n)"),
            format!("( {line}\n) 2>&1 | tail -5"),
            format!("bash -c {}", shell_quote(line)),
            format!("set -e; bash <<'OUTER'\n{line}\nOUTER"),
        ] {
            cases += 1;
            if (launched_harness(&text), opened_session(&text)) != (Ok(None), Ok(None)) {
                wrong.push(text);
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}: {wrong:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
