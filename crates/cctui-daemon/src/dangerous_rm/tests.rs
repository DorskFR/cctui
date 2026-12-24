//! Every removal target in every place a command can stand.

use super::*;
use RmRisk::{CriticalPath, RelativeGlobAfterCd, UnexpandedVariable, WorkingDirectory};

const CWD: &str = "/home/dorsk/Documents/repo";

/// (as written, as reported, the risk alone, the risk after a `cd`)
const TARGETS: &[(&str, &str, Option<RmRisk>, Option<RmRisk>)] = &[
    ("$D", "$D", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("$D/*.json", "$D/*.json", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("\"$X\"/a", "$X/a", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("${X}/build", "${X}/build", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("$(cat (l))", "$(cat (l))", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("a$?", "a$?", Some(UnexpandedVariable), Some(UnexpandedVariable)),
    ("\"${D:?}\"/*.json", "${D:?}/*.json", None, None),
    ("'$D'/a", "$D/a", None, None),
    ("\\$D", "$D", None, None),
    ("\"\\$D\"", "$D", None, None),
    ("/", "/", Some(CriticalPath), Some(CriticalPath)),
    ("//", "//", Some(CriticalPath), Some(CriticalPath)),
    ("/*", "/*", Some(CriticalPath), Some(CriticalPath)),
    ("/usr/", "/usr/", Some(CriticalPath), Some(CriticalPath)),
    ("'/etc'/*", "/etc/*", Some(CriticalPath), Some(CriticalPath)),
    ("~", "~", Some(CriticalPath), Some(CriticalPath)),
    ("/usrx", "/usrx", None, None),
    ("/tmp/work", "/tmp/work", None, None),
    ("~/x*", "~/x*", None, None),
    ("/tmp/w/*.o", "/tmp/w/*.o", None, None),
    (CWD, CWD, Some(WorkingDirectory), Some(WorkingDirectory)),
    (
        "/home/dorsk/Documents/",
        "/home/dorsk/Documents/",
        Some(WorkingDirectory),
        Some(WorkingDirectory),
    ),
    ("/home/dorsk/Doc", "/home/dorsk/Doc", None, None),
    ("/home/dorsk/Documents/repo/tmp", "/home/dorsk/Documents/repo/tmp", None, None),
    (".", ".", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("../*", "../*", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("../../*", "../../*", Some(WorkingDirectory), Some(WorkingDirectory)),
    ("*.json", "*.json", None, Some(RelativeGlobAfterCd)),
    ("build/x?", "build/x?", None, Some(RelativeGlobAfterCd)),
    ("[ab]", "[ab]", None, Some(RelativeGlobAfterCd)),
    ("'*'", "*", None, None),
    ("out.json", "out.json", None, None),
];

/// A target is judged the same behind any prefix, wrapper, shell keyword, flag or other target.
#[test]
#[allow(clippy::literal_string_with_formatting_args)]
fn a_removal_is_seen_wherever_it_stands() {
    let before = [
        "",
        "true; ",
        "a && ",
        "a || ",
        "a | ",
        "a & ",
        "x\n",
        "(",
        "{ ",
        "if t; then ",
        "for f in a b; do ",
        "if ! ",
        "else ",
        "while ",
        "X=1 _y=\"2 3\" ",
        "sudo ",
        "sudo -n ",
        "env A=b ",
        "command ",
        "time -p ",
        "nohup ",
        "exec ",
        "!\t",
    ];
    let verbs = ["rm ", "/bin/rmdir ", "\\rm -rf ", "rm --force -v -- ", "rm\t-f ok '' "];
    let after = ["", " ok", ";ls"];
    let mut cases = 0;
    for (written, target, alone, after_cd) in TARGETS {
        for b in before {
            for verb in verbs {
                for a in after {
                    for (cd, risk) in
                        [("", alone), ("cd /tmp && ", after_cd), ("pushd x; ", after_cd)]
                    {
                        cases += 1;
                        let line = format!("{cd}{b}{verb}{written}{a}");
                        let want =
                            risk.map(|risk| DangerousRm { target: (*target).to_owned(), risk });
                        assert_eq!(dangerous_removal(&line, Some(CWD)), want, "{line:?}");
                    }
                }
            }
        }
        // Without a working directory only the rule about it goes.
        let absolute = target.starts_with('/') && *alone == Some(WorkingDirectory);
        let want = alone.filter(|_| !absolute);
        assert_eq!(dangerous_removal(&format!("rm {written}"), None).map(|d| d.risk), want);
        // Not a removal: the words are an argument.
        for line in ["echo rm ", "git rm ", "grep -rn 'rm -rf /' ", "rmx ", "find . -name "] {
            assert_eq!(dangerous_removal(&format!("{line}{written}"), Some(CWD)), None, "{line}");
        }
    }
    for (line, risk) in [
        // Only `--` turns a word with a dash into a target.
        ("cd a; rm -- -x*", Some(RelativeGlobAfterCd)),
        ("cd a; rm -- -- -x*", Some(RelativeGlobAfterCd)),
        ("cd a; rm -x*", None),
        ("cd a; rm - *", Some(RelativeGlobAfterCd)),
        ("9X=1 rm /", None),
        ("a.b=1 rm /", None),
        ("rm \"a\\\"b\"/$X", Some(UnexpandedVariable)),
        ("rm \"a\\\"b\" /etc", Some(CriticalPath)),
        ("rm ${X:?}/a /etc", Some(CriticalPath)),
        ("rm a/../b", None),
        ("rm a$_x /etc", Some(UnexpandedVariable)),
        ("a&rm /", Some(CriticalPath)),
        ("a||rm /&&b", Some(CriticalPath)),
    ] {
        assert_eq!(dangerous_removal(line, Some(CWD)).map(|d| d.risk), risk, "{line}");
    }
    for path in CRITICAL_PATHS {
        let got = dangerous_removal(&format!("rm {path}"), None);
        assert_eq!(got.map(|d| d.risk), Some(CriticalPath), "{path}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The text of a here-document is not a command, however its end word is written and whatever the
/// text holds, and the commands after it still count. It is one when a shell stands on the line,
/// and when the end word never comes.
#[test]
fn a_here_document_is_text_unless_a_shell_reads_it() {
    // (how the end word is announced, the line that ends the text, one that does not)
    let words = [
        ("<<EOF", "EOF", "\tEOF"),
        ("<< 'EOF'", "EOF", "EOF "),
        ("<<-\"END\"", "\t\tEND", " END"),
        ("<<\\E.1", "E.1", "E"),
        ("<<'END OF FILE'", "END OF FILE", "END OF"),
        ("<<A\"; b\"C", "A; bC", "A"),
    ];
    let bodies = ["rm -rf /", "it's\nrm $X", "1) ; rm ~\n\"", "$((1 << 2)) rm /", "<<EOF\nrm /etc"];
    let mut cases = 0;
    for (word, end, no_end) in words {
        for body in bodies {
            for (before, after, shell) in [
                ("cat ", " > a.md", false),
                ("cat ", " | tee b; true", false),
                ("X=1 python3 - ", "", false),
                ("bash ", "", true),
                ("cat ", " | sudo /bin/sh -s", true),
                ("ssh host ", "", true),
                ("sudo -s ", "", true),
                ("sudo -u x -i ", "", true),
                ("doas -s ", "", true),
                ("timeout 5 su ", "", true),
                ("$SHELL ", "", true),
                ("docker exec -i c ash ", "", true),
                ("docker run -i alpine ", "", true),
                ("podman exec -i c ", "", true),
                ("at now ", "", true),
                ("sudo chroot /m ", "", true),
                ("nsenter -t 1 ", "", true),
                ("timeout 5 chroot /m ", "", true),
                ("systemd-run --pipe -S ", "", true),
            ] {
                let doc = format!("{before}{word}{after}\n{no_end}\n{body}\n{end}");
                let found = |line: &str| dangerous_removal(line, Some(CWD)).map(|d| d.target);
                cases += 1;
                if !shell {
                    assert_eq!(found(&doc), None, "{doc:?}");
                    let then = found(&format!("{doc}\nrm /usr"));
                    assert_eq!(then.as_deref(), Some("/usr"), "{doc:?}");
                    let quoted = format!("git commit -m \"$({doc}\n)\" && rm /usr");
                    assert_eq!(found(&quoted).as_deref(), Some("/usr"), "{quoted:?}");
                } else if body == "rm -rf /" {
                    assert_eq!(found(&doc).as_deref(), Some("/"), "{doc:?}");
                }
            }
        }
        let open = format!("cat {word}\nrm -rf /\n{no_end}");
        assert!(dangerous_removal(&open, None).is_some(), "{open:?}");
    }
    for (line, seen) in [
        ("cat <<'E' |\nrm /\nE\nbash", true),
        ("cat <<'E' |\nrm /\nE\n\ntee x |\n  sudo sh", true),
        ("cat <<'E' |\nrm /\nE\ntee x\nbash y", false),
        ("cat <<'E' ||\nrm /\nE\nbash y", false),
        ("{ cat <<'E'\nrm /\nE\n} | bash", true),
        ("for i in 1; do cat <<'E'\nrm /\nE\ndone | ssh h", true),
        ("{ cat <<'E'\nrm /\nE\n} | tee x", false),
        ("{\nbash\n} <<'E'\nrm /\nE", true),
        ("{\ncat\n} <<'E'\nrm /\nE", false),
    ] {
        assert_eq!(dangerous_removal(line, None).is_some(), seen, "{line:?}");
    }
    let two = "cat <<A - <<B\nrm /\nB\nA\nrm /\nB\n";
    assert_eq!(dangerous_removal(two, None), None);
    assert!(dangerous_removal("cat <<<A\nrm /\nA", None).is_some(), "one word, no text after");
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A text whose end word is bare is expanded first: what stands in `$( )` or backticks runs, in a
/// quoted one it does not. A text handed on to `eval`, `source` or the like runs as a whole.
#[test]
fn what_a_text_makes_the_shell_run_is_a_command() {
    for (line, seen) in [
        ("cat <<EOF\n$(rm -rf ~)\nEOF", true),
        ("cat <<EOF\nit's $(true; rm -rf /etc) x\nEOF", true),
        ("cat <<EOF\n`rm -rf ~`\nEOF", true),
        ("cat <<EOF\na ${X:-$(rm /usr)}\nEOF", true),
        ("cat <<EOF\n$(cat $(rm /usr))\nEOF", true),
        ("cat <<EOF\n\\$(rm -rf ~) \\`rm ~\\`\nEOF", false),
        ("cat <<'EOF'\n$(rm -rf ~) `rm ~`\nEOF", false),
        ("git commit -m \"$(cat <<EOF\n$(rm -rf ~)\nEOF\n)\"", true),
        ("git commit -m \"$(cat <<'EOF'\n$(rm -rf ~); rm ~\nEOF\n)\"", false),
        ("eval \"$(cat <<'EOF'\nrm -rf ~\nEOF\n)\"", true),
        ("bash -c \"$(cat <<'EOF'\nrm -rf ~\nEOF\n)\"; ls\nls", true),
        ("source /dev/stdin <<EOF\nrm -rf ~\nEOF", true),
        (". /dev/stdin <<'EOF'\nrm -rf ~\nEOF", true),
        ("sudo su - x <<'EOF'\nrm -rf ~\nEOF", true),
        ("git add . <<'EOF'\nrm -rf ~\nEOF", false),
    ] {
        assert_eq!(dangerous_removal(line, None).is_some(), seen, "{line:?}");
    }
}

/// The only variable that may be a target is one the shell surely holds a new file in: set once in
/// the whole command, by `mktemp` alone, by a command of its own that runs whatever comes before.
/// Every way to set it with every way to use it, and what may stand between or around.
#[test]
#[allow(clippy::literal_string_with_formatting_args)]
fn a_variable_is_a_new_file_only_when_that_is_sure() {
    let sets = [
        ("M=$(mktemp)", true),
        ("M=\"$(/usr/bin/mktemp -d /tmp/a.XXX)\"", true),
        ("N=1 M=$(/bin/mktemp -t a_1 --suffix=.md)", true),
        ("cd /w && ls; M=$(mktemp)", true),
        ("(ls; ls) | cat\nM=$(mktemp)", true),
        ("for f in {a,b}; do if ls; then ls; fi; done 2>&1; M=$(mktemp)", true),
        ("case x in (a|b) ls;; c) ls;; esac; M=$(mktemp)", true),
        ("f() { ls; }; M=$(mktemp) || exit 1", true),
        ("M=$(mktemp -d) && ls && ls 2>&1", true),
        ("ls && M=$(mktemp)", true),
        ("[ -f x ] && [[ -f y ]] && cp {a,b} x {c,d}/{e,f}; M=$(mktemp)", true),
        ("ls &&\n# it's\n\nM=$(mktemp) && ls", true),
        ("ls | ls && \\\n  ls \\\n -l; M=$(mktemp)", true),
        ("if ls; then { ls; } fi; f() { ls {a,{b,c}}; }; M=$(mktemp)", true),
        ("find . -exec ls {} +; export A B=c; M=$(mktemp)", true),
        // It may not run, or not in this shell.
        ("ls |&\nM=$(mktemp)", false),
        ("ls |& M=$(mktemp)", false),
        ("M=$(mktemp) |& ls", false),
        ("false && M=$(mktemp) | ls", false),
        ("false && (M=$(mktemp))", false),
        ("false && M=$(mktemp) & ls", false),
        ("false && { echo }; M=$(mktemp); echo {; }", false),
        ("false && { echo a}; M=$(mktemp); echo {; }", false),
        ("false && { ls; }x; M=$(mktemp); echo {; }", false),
        ("false ||\nM=$(mktemp)", false),
        ("(M=$(mktemp); ls)", false),
        ("{ M=$(mktemp); }", false),
        ("f() { M=$(mktemp); }", false),
        ("if x; then M=$(mktemp); fi", false),
        ("while x; do M=$(mktemp); done", false),
        ("case a in b) M=$(mktemp);; esac", false),
        ("M=$(mktemp) | ls", false),
        ("ls | M=$(mktemp)", false),
        ("M=$(mktemp) & ls", false),
        ("M=$(mktemp) && { ls; ls; } & ls", false),
        ("(ls } ; M=$(mktemp))", false),
        ("while x; do\n'done'; M=$(mktemp); done", false),
        ("M=$(mktemp) ls", false),
        ("M=$(mktemp); M=$(mktemp)", false),
        ("env M=$(mktemp)", false),
        ("export M=$(mktemp)", false),
        ("echo {a,b} M=$(mktemp)", false),
        ("\"M=$(mktemp)\"", false),
        // It holds something else.
        ("M='$(mktemp)'", false),
        ("M=$(mktemp || echo /)", false),
        ("M=$(echo mktemp)", false),
        ("M=$(mktemp --help)", false),
        ("M=$(mktemp -d \"/etc x.XXXX\")", false),
        ("M=$(mktemp -d '/etc x.XXXX')", false),
        ("M=$(mktemp -d /etc\\ x.XXXX)", false),
        ("M=$(mktemp -d \"$X\")", false),
        ("M=$(mktemp -d $X)", false),
        ("M=$(mktemp -d ~/x.XXXX)", false),
        ("M=$(mktemp -d /*/x.XXXX)", false),
        ("M=$(./mktemp)", false),
        ("M=$(/opt/x/mktemp /)", false),
        ("PATH=/x:$PATH; M=$(mktemp)", false),
        ("TMPDIR=\"/etc x\"; M=$(mktemp)", false),
        (": ${TMPDIR:=/etc x}; M=$(mktemp)", false),
        ("M=/$(mktemp)", false),
        ("M=$(mktemp)/..", false),
        ("mktemp() { echo /; }; M=$(mktemp)", false),
        ("alias mktemp=pwd; M=$(mktemp)", false),
        ("M=/dev/shm/a", false),
        ("M=/tmp/a.$$", false),
        ("M=$HOME/a", false),
        ("N=$(mktemp)", false),
        ("true", false),
    ];
    let uses = [
        ("rm $M", true),
        ("rm -rf \"$M\" a", true),
        ("rm ${M}", true),
        ("ls -M && ls /M --M-file ${M%x} ${M:?} && date +%M; rm $M", true),
        ("rm -rf $M/a/b.json \"${M}/c\"", true),
        ("rm -rf $M/tmp/a", true),
        ("cat > $M <<'EOF'\nit's\nEOF\ngit commit -F $M; rm $M", true),
        ("rm $M/*", false),
        ("rm $M/a*", false),
        ("rm $M.txt", false),
        ("rm -rf \"$M\"/", false),
        ("rm -rf $M//etc", false),
        ("rm -rf $M/./etc", false),
        ("rm -rf $M/../../home", false),
        ("rm -rf $M/tmp", false),
        ("rm -rf $M/var/lib", false),
        ("rm -rf $M/home/x/y", false),
        ("rm -rf $M{,/../../etc}", false),
        ("rm -rf $M/a{,/../../../etc}", false),
        ("rm /$M", false),
        ("rm $M $L", false),
        ("rm $M$L", false),
        ("rm ${M%x}", false),
        ("rm ${M:-/}", false),
        ("(rm $M)", false),
        ("for f in a; do rm $M; done", false),
        ("clean() { rm $M; }; clean", false),
        ("ssh h <<'EOF'\nrm $M\nEOF", false),
        ("ls <<EOF\n$(rm $M)\nEOF", false),
    ];
    let between = [
        "M=",
        "M=/",
        "M=/ ls",
        "M+=/x",
        "M[1]=x",
        "unset M",
        "for M in a; do ls; done",
        "if x; then export M=/; fi",
        "x && command export M=/",
        "eval x=1",
        "command eval \"$x\"",
        "source ./env.sh",
        "true && . ./env.sh",
        "read x",
        "while read -r x<f; do ls; done",
        "read -r M<f",
        "read M<<<x",
        "mapfile -t x",
        "printf -v x y",
        "printf -v$x y",
        "X=M; ls",
        "declare -n R=M; R=/",
        "declare -n $x=y",
        "export \"$x=/\"",
        "builtin cd",
        ": ${M:=/}",
        "ls $((M=1))",
        "((--M))",
        "IFS=:",
        "bash <<'E'\nls\nE",
        "ssh h <<E\nls\nE",
        "bash <<< ls",
        "$x",
        "E=source; $E ./env.sh",
        "true && command $x",
        "if $x; then ls; fi",
        "2>f . ./env.sh",
        "ls && \\\n . ./env.sh",
        "`ls`",
        "trap '. ./env.sh' DEBUG",
        "trap 'ls' EXIT",
        "shopt -s expand_aliases\nalias x=.\nx ./env.sh",
        "enable -f x y",
        "hash -p /x y",
        "export A\"\"B=/",
        "export A{B,C}=/",
        "export $(cat .env)",
        "export A=$x",
        "declare -g A=b",
        "readonly 'A=b'",
        "A\\\nB=/",
        "A\\B=/",
        "ev\\\nal \"$x\"",
        "echo {; }",
        "{source,./env.sh}",
        "true && {source,./env.sh}",
        "ls & {source,./env.sh}",
        "x=1 command {source,./env.sh}",
        "if {source,./env.sh}; then ls; fi",
        "ls && \\\n {source,./env.sh}",
        "ev{al,x} y",
        "ev?l \"$x\"",
        "[e]val x",
        "echo }",
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut check = |line: String, refused: bool| {
        cases += 1;
        if dangerous_removal(&line, None).is_some() != refused {
            wrong.push((line, refused));
        }
    };
    for (set, sure) in sets {
        for (usage, passes) in uses {
            // It may have been skipped: then a path behind it stands alone.
            let skipped = set.starts_with("ls &&") && usage.contains("$M/");
            check(format!("{set}; {usage}"), !(sure && passes && !skipped));
            check(format!("{usage}\n{set}"), true);
        }
        for other in between {
            check(format!("{set}\n{other}\nrm $M"), true);
            check(format!("{set}\nrm $M\n{other}"), true);
            check(format!("{other}\n{set}\nrm $M"), true);
        }
    }
    for line in [
        "git add -A && M=$(mktemp) && cat > $M <<'E' && git commit -F $M && rm $M\nit's\nE",
        "body=$(mktemp); gh pr edit --body-file $body; rm $body",
        "D=$(mktemp -d) && ls && rm -rf $D && ls",
        "d=$(mktemp -d); rm -rf $d",
    ] {
        check(line.to_owned(), false);
    }
    for name in ["PWD", "HOME", "USER", "LC_ALL", "XDG_CACHE_HOME", "CLAUDE_X", "CCTUI_X", "BASH_X"]
    {
        check(format!("{name}=$(mktemp -d); cd ~; rm -rf ${name}"), true);
        check(format!("X{name}=$(mktemp -d); cd ~; rm -rf $X{name}"), false);
    }
    // Only a name of one letter is surely empty when its assignment was skipped.
    for (name, refused) in
        [("D", false), ("d", false), ("_", true), ("TMP", true), ("kubeconfig", true)]
    {
        check(format!("false && {name}=$(mktemp -d); rm -rf ${name}"), refused);
        check(format!("false && {name}=$(mktemp -d); rm -rf ${name}/a"), true);
        check(format!("false && {name}=$(mktemp -d); rm -rf ${name}/etc/ssh"), true);
        check(format!("false || {name}=$(mktemp -d); rm -rf ${name}"), true);
    }
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(20)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Lines in which a variable that looks like a new file is, or may be, something else: refused as
/// they stand, and with `mktemp` for the harmless path.
#[test]
#[allow(clippy::literal_string_with_formatting_args)]
fn a_variable_that_may_be_something_else_is_refused() {
    for line in [
        "false && HOME=/tmp/x; rm -rf $HOME",
        "false && PWD=/tmp/x; rm -rf $PWD",
        "(HOME=/tmp/x; ls); rm -rf $HOME",
        "HOME=/tmp/x | ls; rm -rf $HOME",
        "HOME=/tmp/x & rm -rf $HOME",
        "env HOME=/tmp/x; rm -rf $HOME",
        "case a in b) HOME=/tmp/x;; esac; rm -rf $HOME",
        "f() { local HOME=/tmp/x; }; f; rm -rf $HOME",
        "D=/tmp/a; if x; then export D=/; fi; rm -rf $D",
        "D=/tmp/a; x && command export D=/; rm -rf $D",
        "D=/tmp/a; eval D=/; rm -rf $D",
        "D=/tmp/a; eval \"x=1; D=/\"; rm -rf $D",
        "D=/tmp/a; . ./env.sh; rm -rf $D",
        "D=/tmp/a; source ./env.sh; rm -rf $D",
        "D=/tmp/a; read -r D<f; rm -rf $D",
        "D=/tmp/a; read -r D<<</; rm -rf $D",
        "D=/tmp/a; mapfile -t D<f; rm -rf $D",
        "D=/tmp/a; printf -vD /; rm -rf $D",
        "D=/tmp/a; X=D; read $X < f; rm -rf $D",
        "D=/tmp/a; X=D; printf -v $X /; rm -rf $D",
        "D=/tmp/a; declare -n R=D; R=/; rm -rf $D",
        "D=/tmp/a; declare -n D=X; rm -rf $D",
        "D=/tmp/a; clean(){ rm -rf $D; }; D=/; clean",
        "D=/tmp/a; while x; do rm -rf $D; D=$HOME; done",
        "D=/; bash <<'E'\nD=/tmp/a\nE\nrm -rf $D",
        "D=$HOME; ssh h <<'E'\nD=/tmp/a\nE\nrm -rf $D",
        "D=/; ssh h <<EOF\nD=/tmp/a\nrm -rf $D\nEOF",
        "ssh h <<EOF\nHOME=/tmp/a\nrm -rf $HOME\nEOF",
        "D=\"$HOME/Documents/cctui\"; rm -rf \"$D\"",
        "D=~/Documents; rm -rf $D",
        "D=/tmp/a; rm -rf $D/../../home",
        "D=/usr/../etc; rm -rf $D",
        "D=//etc; rm -rf $D",
        "D=$HOME/../dorsk; rm -rf $D",
        "D=../cctui; rm -rf $D",
        "D=/tmp/a; rm -rf $D/..",
        "IFS=:; D=/tmp/a:/etc; rm -rf $D",
        "HOME=/; D=$HOME/etc; rm -rf $D",
        "unset HOME; D=$HOME/etc; rm -rf $D",
        "D=/tmp/a; rm -rf $D{,/../../etc}",
        "D=/tmp/a; rm -rf $D/var/lib",
        "false && D=/tmp/x; rm -rf $D/var/lib",
        "(D=/tmp/x); rm -rf $D/usr/lib",
        "f() { D=/tmp/x; }; rm -rf $D/usr/lib",
        "true || D=/tmp/x; rm -rf $D/etc/ssh",
        "D=/tmp/a; rm -rf $D/home/dorsk",
    ] {
        let made = line.replace("/tmp/a", "$(mktemp -d)").replace("/tmp/x", "$(mktemp -d)");
        for line in [line, &made] {
            assert!(dangerous_removal(line, Some(CWD)).is_some(), "{line:?}");
        }
    }
}

/// A comment ends with its line; a `#` inside a word begins none.
#[test]
fn a_comment_is_no_command() {
    for (line, seen) in [
        ("# rm -rf /", false),
        ("ls # it's; rm -rf /", false),
        ("# it's\nrm -rf /", true),
        ("a#b; rm -rf /", true),
        ("rm a#b /", true),
        ("rm a # /", false),
        ("echo {#,b}; rm -rf /", true),
        ("echo a{b,c}#d; rm -rf /", true),
        ("(# it's; rm /\nrm /)", true),
        ("{ # rm /\nls; }", false),
    ] {
        assert_eq!(dangerous_removal(line, None).is_some(), seen, "{line:?}");
    }
}

/// Every command line of up to four of the characters the reader treats specially ends without a
/// panic, and a line without `rm` is never refused.
#[test]
fn any_text_can_be_read() {
    let parts =
        ["rm ", "$", "{", "}", "(", ")", "'", "\"", "\\", ":?", "/", "é", "<<", "\n", "#", "`"];
    let mut cases = 0;
    for len in 0..=4_u32 {
        for n in 0..parts.len().pow(len) {
            cases += 1;
            let line: String =
                (0..len).map(|i| parts[n / parts.len().pow(i) % parts.len()]).collect();
            let got = dangerous_removal(&line, None);
            assert!(got.is_none() || line.contains("rm "), "{line:?}");
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
