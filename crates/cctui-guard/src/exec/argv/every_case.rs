//! Every short string, pointer array and argv: read whole however the memory hands it over, and
//! judged as the words the kernel runs.

use super::*;
use crate::rules::{check_rules, split_bash_segments};

fn sequences<T: Copy>(blocks: &[T], most: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..most {
        let last = all[from..].to_vec();
        from = all.len();
        for sequence in &last {
            for block in blocks {
                let mut next = sequence.clone();
                next.push(*block);
                all.push(next);
            }
        }
    }
    all
}

fn report(cases: usize, wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(10).collect();
    assert!(wrong.is_empty(), "{} of {cases} wrong: {first:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Memory mapped from `at` to the end of the page its last byte is in, filled up with junk. A read
/// that touches anything outside fails; any other hands over at most `piece` bytes.
struct Mapped {
    at: u64,
    bytes: Vec<u8>,
    piece: usize,
}

impl Mapped {
    fn new(at: u64, mut bytes: Vec<u8>) -> Self {
        let end = (at + bytes.len() as u64).next_multiple_of(CHUNK);
        bytes.resize((end - at) as usize, b'Z');
        Self { at, bytes, piece: usize::MAX }
    }
}

impl Memory for Mapped {
    fn read_at(&self, addr: u64, buf: &mut [u8]) -> io::Result<usize> {
        let from = addr.checked_sub(self.at).ok_or_else(|| io::Error::from_raw_os_error(5))?;
        let from = from as usize;
        let held = self
            .bytes
            .get(from..from + buf.len())
            .ok_or_else(|| io::Error::from_raw_os_error(5))?;
        let n = buf.len().min(self.piece);
        buf[..n].copy_from_slice(&held[..n]);
        Ok(n)
    }
}

const PIECES: [usize; 4] = [1, 3, 8, usize::MAX];

/// A string of up to 9 bytes is read whole or refused as too long, at every distance to a page's
/// end, for every limit up to 10 and in every size of read; without an end it is refused.
#[test]
fn a_string_is_read_whole_or_refused() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 0..=9_usize {
        let text: Vec<u8> = "aé\u{fffd}b\n~".bytes().chain([0xff]).cycle().take(len).collect();
        for back in 1..=12 {
            let at = 2 * CHUNK - back;
            let mut mem = Mapped::new(at, [text.as_slice(), &[0][..]].concat());
            let mut open = Mapped::new(at, vec![b'a'; back as usize]);
            for piece in PIECES {
                mem.piece = piece;
                open.piece = piece;
                cases += 1;
                if read_cstring(&open, at, MAX_PATH).is_ok() {
                    wrong.push(format!("no end, {back} before the page's end, reads of {piece}"));
                }
                for max in 0..=10 {
                    cases += 1;
                    let got = read_cstring(&mem, at, max).ok();
                    if got.as_ref() != (len <= max).then_some(&text) {
                        wrong.push(format!("{len} bytes, {back}, {piece}, max {max}: {got:?}"));
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}

/// An array of pointers is read up to its null, at every distance to a page's end, aligned or not,
/// and refused as soon as it holds one more than the limit.
#[test]
fn a_pointer_array_is_read_up_to_its_null() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for count in [0, 1, 2, 3, 4, 63, 64, 65, 130_usize] {
        let ptrs: Vec<u64> = (1..=count as u64).map(|i| (i << 32) | 0x10).collect();
        let bytes: Vec<u8> = ptrs.iter().chain([&0]).flat_map(|p| p.to_ne_bytes()).collect();
        for back in (1..=40).chain(510..=530) {
            let at = 2 * CHUNK - back;
            let mut mem = Mapped::new(at, bytes.clone());
            for piece in PIECES {
                mem.piece = piece;
                for max in [count, count + 1, MAX_ARGS] {
                    cases += 1;
                    if read_ptr_array(&mem, at, max).ok().as_ref() != Some(&ptrs) {
                        wrong.push(format!("{count} pointers, {back}, {piece}, max {max}"));
                    }
                }
                cases += 1;
                if count > 0 && read_ptr_array(&mem, at, count - 1).is_ok() {
                    wrong.push(format!("{count} pointers, {back}, {piece} pass a lower limit"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Up to four arguments come back in order, each as written; bytes that are no UTF-8 show as such.
/// All of them together may take the limit, not a byte more.
#[test]
fn argv_is_read_as_written() {
    let blocks: [(&[u8], &str); 6] = [
        (b"", ""),
        (b"a", "a"),
        ("é b".as_bytes(), "é b"),
        (b"\xff", "\u{fffd}"),
        (b"--x='\n'", "--x='\n'"),
        ("日本".as_bytes(), "日本"),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for args in sequences(&blocks, 4) {
        let at = CHUNK - 21;
        let mut next = at + 8 * (args.len() as u64 + 1);
        let (mut array, mut strings) = (Vec::new(), Vec::new());
        for (bytes, _) in &args {
            array.extend(next.to_ne_bytes());
            strings.extend_from_slice(bytes);
            strings.push(0);
            next += bytes.len() as u64 + 1;
        }
        array.extend([0; 8]);
        array.extend(strings);
        let want: Vec<&str> = args.iter().map(|(_, text)| *text).collect();
        let got = read_argv(&Mapped::new(at, array), at).unwrap_or_default();
        cases += 1;
        if got != want {
            wrong.push(format!("{want:?}: {got:?}"));
        }
    }
    let one = 1_usize << 16;
    for (count, fits) in [(MAX_ARGV_BYTES / one, true), (MAX_ARGV_BYTES / one + 1, false)] {
        let text = CHUNK + 8 * (count as u64 + 1);
        let mut bytes = text.to_ne_bytes().repeat(count);
        bytes.extend([0; 8]);
        bytes.resize(bytes.len() + one - 1, b'a');
        bytes.push(0);
        cases += 1;
        if read_argv(&Mapped::new(CHUNK, bytes), CHUNK).is_ok() != fits {
            wrong.push(format!("{count} arguments of {one} bytes"));
        }
    }
    report(cases, &wrong);
}

fn request(path: &str, argv: &[&str]) -> ExecRequest {
    ExecRequest { path: path.to_owned(), argv: argv.iter().map(|a| (*a).to_owned()).collect() }
}

/// Whether a step that forbids `phrase` refuses this exec, asked the way the engine asks.
fn refused(request: &ExecRequest, phrase: &str) -> bool {
    request.match_commands().iter().any(|command| {
        let input = serde_json::json!({ "command": command });
        !check_rules("Bash", &input, &["Bash".to_owned()], &[phrase.to_owned()]).0
    })
}

/// Options git takes before its subcommand. The value of one is a single word for git, whatever
/// it holds.
const GIT_OPTIONS: [&[&str]; 13] = [
    &["-C", "/r"],
    &["-C", "/my repo"],
    &["-C", ""],
    &["-C", "/日本/😀/x"],
    &["-c", "user.name=A B"],
    &["-c", "core.pager='less'"],
    &["-c", "alias.x=!a; b"],
    &["--git-dir", "/a(1)/b"],
    &["--git-dir=/a b/c"],
    &["--work-tree=/w"],
    &["--no-pager"],
    &["-p"],
    &["--bare"],
];

/// With up to three options before it, `git push` is refused where the phrase is forbidden, and
/// `git fetch` is not, whether the file or argv[0] is called git.
#[test]
fn a_forbidden_subcommand_is_found_behind_every_option() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for options in sequences(&GIT_OPTIONS, 3) {
        for (path, name) in [("/usr/bin/git", "git"), ("/usr/bin/git", "x"), ("/tmp/x", "git")] {
            if options.len() == 3 && name != "git" {
                continue;
            }
            for (subcommand, forbidden) in [("push", true), ("fetch", false)] {
                let mut argv = vec![name];
                argv.extend(options.iter().copied().flatten());
                argv.extend([subcommand, "origin"]);
                cases += 1;
                if refused(&request(path, &argv), "git push") != forbidden {
                    wrong.push(format!("{path} {argv:?}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A piece of an argument, and what may stay of it: a space for whatever a shell would read.
const TEXT: [(&str, &str); 17] = [
    ("a", "a"),
    ("é", "é"),
    ("日本", "日本"),
    ("-x", "-x"),
    ("A=b", "A=b"),
    ("{}", "{}"),
    ("*?[]!~^%@,:+./_", "*?[]!~^%@,:+./_"),
    (" ", " "),
    ("\n", " "),
    (";", " "),
    ("&&", " "),
    ("|", " "),
    ("'", " "),
    ("\"", " "),
    ("$(", " "),
    ("\\", " "),
    ("#😀", " "),
];

/// Up to three pieces, in one argument or in one each: the command to judge is one command, and
/// holds exactly their plain words in order. The line shown to a person reads back as the argv.
#[test]
fn no_word_of_an_argument_is_lost_and_none_is_shell() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for pieces in sequences(&TEXT, 3) {
        for gap in ["", " "] {
            let texts: Vec<&str> = pieces.iter().map(|p| p.0).collect();
            let joined = texts.concat();
            let args = if gap.is_empty() { vec![joined.as_str()] } else { texts };
            let plain: Vec<&str> = pieces.iter().map(|p| p.1).collect();
            let plain = format!("run {}", plain.join(gap));
            let words: Vec<String> = plain.split_whitespace().map(str::to_owned).collect();
            let run = request("/opt/run", &[&["run"][..], args.as_slice()].concat());
            let commands = run.match_commands();
            cases += 1;
            let one = commands.len() == 1 && split_bash_segments(&commands[0]) == commands;
            if !one || shlex::split(&commands[0]).as_ref() != Some(&words) {
                wrong.push(format!("{args:?}: {commands:?}"));
            }
            let shown = run.display();
            if shlex::split(&shown).as_ref() != Some(&run.argv) {
                wrong.push(format!("{args:?} is shown as {shown}"));
            }
        }
    }
    report(cases, &wrong);
}

/// The arguments are judged whatever the program is called, and under each name it goes by.
#[test]
fn arguments_are_judged_under_every_name() {
    // The path, and the name in it that a phrase can hold.
    let names = [
        ("/opt/run", Some("run")),
        ("run", Some("run")),
        ("./日本", Some("日本")),
        ("/opt/-run", Some("-run")),
        ("/opt/#", None),
        ("/opt/🚀", None),
        ("$", None),
        ("", None),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (path, file) in names {
        for (first, called) in names {
            let run = request(path, &[first, "--force"]);
            cases += 1;
            if !refused(&run, "--force") {
                wrong.push(format!("{path:?} as {first:?} is not judged"));
            }
            for name in [file, called].into_iter().flatten() {
                if !refused(&run, &format!("{name} --force")) {
                    wrong.push(format!("{path:?} as {first:?} is not judged as {name}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A text of up to the limit's characters stays; a longer one keeps that many and gets the mark.
#[test]
fn a_cut_text_keeps_whole_characters() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for letters in sequences(&["a", "é", "日", "😀"], 5) {
        let text = letters.concat();
        for max in 0..=6 {
            let want = if letters.len() <= max {
                text.clone()
            } else {
                format!("{}…", letters[..max].concat())
            };
            cases += 1;
            let got = truncate(&text, max);
            if got != want {
                wrong.push(format!("{text} at {max}: {got}"));
            }
        }
    }
    report(cases, &wrong);
}

/// Git runs `push` when it is called `git-push`, by the file's name or by argv[0], and takes the
/// value of these options as a word of its own.
#[test]
fn a_forbidden_subcommand_is_found_in_the_name_and_behind_rare_options() {
    for (path, argv) in [
        ("/usr/bin/git", &["git-push", "origin"][..]),
        ("/usr/lib/git-core/git-push", &["git-push", "origin"]),
        ("/tmp/x", &["/tmp/git-push"]),
        ("/usr/bin/git", &["git", "--attr-source", "HEAD", "push"]),
        ("/usr/bin/git", &["git", "--shallow-file", "", "push"]),
        ("/usr/bin/git", &["git", "--namespace", "a b", "push"]),
        ("/usr/bin/git", &["git", "--config-env", "a.b=C", "push"]),
    ] {
        assert!(refused(&request(path, argv), "git push"), "{path} {argv:?}");
    }
    for name in ["git-fetch", "git-pushx", "gitpush"] {
        assert!(!refused(&request("/usr/bin/git", &[name, "origin"]), "git push"), "{name}");
    }
}
