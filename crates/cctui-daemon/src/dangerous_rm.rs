//! Detector for `rm`/`rmdir` invocations that trip Claude Code's
//! `dangerousRemoval` safety check, which is `bypassImmune` — it prompts even
//! in `bypassPermissions`, where nothing can answer it.
//!
//! The parser is shallow (split on separators, find `rm`/`rmdir` heads,
//! classify targets) and errs towards refusing.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RmRisk {
    /// Target contains an expansion that may expand to nothing (`$D`, `${X}`).
    UnexpandedVariable,
    /// Relative glob in a command that also changes directory.
    RelativeGlobAfterCd,
    /// The filesystem root, a top-level system directory, or `~`.
    CriticalPath,
    /// The working directory or one of its ancestors.
    WorkingDirectory,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DangerousRm {
    pub target: String,
    pub risk: RmRisk,
}

impl RmRisk {
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::UnexpandedVariable => "an unexpanded shell variable that may expand to nothing",
            Self::RelativeGlobAfterCd => "a relative glob in a command that also changes directory",
            Self::CriticalPath => "a critical system path",
            Self::WorkingDirectory => "the working directory or one of its ancestors",
        }
    }
}

const CRITICAL_PATHS: &[&str] = &[
    "/", "~", "/bin", "/boot", "/dev", "/etc", "/home", "/lib", "/lib32", "/lib64", "/media",
    "/mnt", "/opt", "/proc", "/root", "/run", "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var",
];

/// Classify `command`, returning the first `rm`/`rmdir` target that would trip
/// the bypass-immune check. `cwd` is the session working directory when known.
#[must_use]
pub fn dangerous_removal(command: &str, cwd: Option<&str>) -> Option<DangerousRm> {
    scan(command, cwd, &mut false)
}

fn scan(command: &str, cwd: Option<&str>, changes_dir: &mut bool) -> Option<DangerousRm> {
    let (segments, run) = lex(command);
    let new_files = new_files(command, &segments);
    for (at, Segment { tokens: segment, top, .. }) in segments.iter().enumerate() {
        let head = command_start(segment);
        let Some(first) = segment.get(head) else { continue };
        match basename(&first.text) {
            "cd" | "pushd" => {
                *changes_dir = true;
                continue;
            }
            "rm" | "rmdir" => {}
            _ => continue,
        }
        let mut flags_done = false;
        for token in &segment[head + 1..] {
            if !flags_done && token.text == "--" {
                flags_done = true;
                continue;
            }
            if !flags_done && token.text.len() > 1 && token.text.starts_with('-') {
                continue;
            }
            let made =
                |name: &str| *top && new_files.iter().any(|(set, n)| *set < at && *n == name);
            if token.text.is_empty() || is_new_file(token, made, cwd) {
                continue;
            }
            if let Some(risk) = classify(token, *changes_dir, cwd) {
                return Some(DangerousRm { target: token.text.clone(), risk });
            }
        }
    }
    run.iter().find_map(|text| scan(text, cwd, changes_dir))
}

/// Whether `token` is a variable for which `made` holds, or a path below it that is no risk alone
/// either: should `mktemp` fail, that is what `rm` gets.
fn is_new_file(token: &Token, made: impl Fn(&str) -> bool, cwd: Option<&str>) -> bool {
    if token.glob || token.cut || token.expansion != Expansion::Unprotected {
        return false;
    }
    let Some(target) = token.text.strip_prefix('$') else { return false };
    let braced = target.strip_prefix('{').and_then(|t| t.split_once('}'));
    let (name, rest) = braced
        .unwrap_or_else(|| target.split_at(target.find(|c| !in_name(c)).unwrap_or(target.len())));
    let in_a_system_folder = CRITICAL_PATHS.iter().any(|path| {
        !matches!(*path, "/" | "/tmp")
            && rest.strip_prefix(path).is_some_and(|below| below.starts_with('/'))
    });
    let plain_path = || {
        let alone = Token { text: rest.to_owned(), expansion: Expansion::None, ..token.clone() };
        rest.strip_prefix('/').is_some_and(|r| r.split('/').all(|p| !matches!(p, "" | "." | "..")))
            && !rest.contains(['$', '`', '\n'])
            && classify(&alone, false, cwd).is_none()
            && !in_a_system_folder
    };
    made(name) && (rest.is_empty() || plain_path())
}

const fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The variables that hold what `mktemp` made in every command after the one they are listed with:
/// set there and nowhere else, by a command that surely runs in this shell. Nothing when the
/// command holds anything that may set a variable without naming it.
fn new_files<'a>(command: &'a str, segments: &'a [Segment]) -> Vec<(usize, &'a str)> {
    if segments.iter().any(|s| may_set_any(&s.tokens)) || words(command, "IFS").next().is_some() {
        return Vec::new();
    }
    let sure = |s: &&Segment| s.top && s.starts && s.tokens.iter().all(|t| is_assignment(&t.text));
    let set = segments.iter().enumerate().filter(|(_, s)| sure(s));
    set.flat_map(|(at, s)| s.tokens.iter().filter_map(made_by_mktemp).map(move |name| (at, name)))
        .filter(|(_, name)| !set_by_the_shell(name) && set_once(command, name))
        .collect()
}

/// The variable `token` sets to what `mktemp` alone prints.
fn made_by_mktemp(token: &Token) -> Option<&str> {
    let (name, value) = token.text.split_once('=')?;
    let made = value.strip_prefix("$(")?.strip_suffix(')')?;
    let alone = !made.contains([';', '|', '&', '(', ')', '`', '\n']);
    let mut words = made.split_whitespace();
    let by_mktemp = words.next().is_some_and(|word| basename(word) == "mktemp");
    let makes = words.all(|word| !word.starts_with("--h") && !word.starts_with("--v"));
    (alone && by_mktemp && makes).then_some(name)
}

fn set_by_the_shell(name: &str) -> bool {
    matches!(
        name,
        "_" | "PWD"
            | "OLDPWD"
            | "REPLY"
            | "OPTARG"
            | "OPTIND"
            | "RANDOM"
            | "SRANDOM"
            | "SECONDS"
            | "LINENO"
            | "PIPESTATUS"
            | "DIRSTACK"
            | "GROUPS"
            | "FUNCNAME"
            | "MAPFILE"
            | "COPROC"
            | "UID"
            | "EUID"
            | "PPID"
            | "SHLVL"
            | "LINES"
            | "COLUMNS"
    ) || name.starts_with("BASH")
        || name.starts_with("EPOCH")
}

/// Whether `segment` may set a variable whose name does not stand in the command, or make `mktemp`
/// mean something else.
fn may_set_any(segment: &[Token]) -> bool {
    const SETS: [&str; 6] = ["eval", "source", "read", "mapfile", "readarray", "builtin"];
    const DECLARES: [&str; 7] =
        ["declare", "typeset", "local", "export", "readonly", "let", "unset"];
    let any = |names: &[&str]| segment.iter().any(|t| names.contains(&t.text.as_str()));
    let named_later = |t: &Token| t.text.split('=').next().is_some_and(|n| n.contains(['$', '`']));
    // An empty command stands for a here-document that a shell reads.
    segment.is_empty()
        || any(&SETS)
        || segment.get(command_start(segment)).is_some_and(|head| head.text == ".")
        || segment.iter().any(|t| t.text.starts_with("mktemp"))
        || (any(&["printf"]) && segment.iter().any(|t| t.text.starts_with("-v")))
        || (any(&DECLARES) && segment.iter().any(named_later))
        || (runs_its_input(segment) && segment.iter().any(|t| t.text.contains("<<<")))
}

/// What stands before and after `word` wherever it is a whole word of `text`.
fn words<'a>(text: &'a str, word: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    let len = word.len();
    let places = text.match_indices(word).map(move |(at, _)| (&text[..at], &text[at + len..]));
    places.filter(|(before, after)| !before.ends_with(in_name) && !after.starts_with(in_name))
}

/// Whether `name` stands in `command`, its texts included, only where it is set to `$(…)`, once,
/// and where it is read. Everything else that names it is taken for something that sets it.
fn set_once(command: &str, name: &str) -> bool {
    let mut sets = 0;
    for (before, after) in words(command, name) {
        if before.ends_with("${") {
            // `${M:=…}` sets it.
            if !(after.starts_with(['}', '%', '#']) || after.starts_with(":?")) {
                return false;
            }
        } else if !(before.ends_with('$') || is_part_of_a_word(before) && !after.starts_with('=')) {
            let starts = before.is_empty() || before.ends_with([' ', '\t', '\n', ';']);
            if !starts || !(after.starts_with("=$(") || after.starts_with("=\"$(")) {
                return false;
            }
            sets += 1;
        }
    }
    sets == 1
}

/// Whether what follows `before` is an option letter or a file name: `-d`, `/d`.
fn is_part_of_a_word(before: &str) -> bool {
    before.ends_with('/') || (before.ends_with('-') && !before.ends_with("--"))
}

/// Where the command itself begins, after assignments, wrappers with their
/// flags, and the shell keywords a command can follow.
fn command_start(segment: &[Token]) -> usize {
    let mut wrapped = false;
    let own = segment.iter().position(|token| {
        let word = basename(&token.text);
        if matches!(word, "sudo" | "doas" | "env" | "command" | "nohup" | "time" | "exec") {
            wrapped = true;
            return false;
        }
        let keyword =
            matches!(word, "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "!");
        !(keyword || is_assignment(&token.text) || (wrapped && token.text.starts_with('-')))
    });
    own.unwrap_or(segment.len())
}

fn classify(token: &Token, changes_dir: bool, cwd: Option<&str>) -> Option<RmRisk> {
    if token.expansion == Expansion::Unprotected {
        return Some(RmRisk::UnexpandedVariable);
    }
    let trimmed = {
        let t = token.text.trim_end_matches('/');
        if t.is_empty() { "/" } else { t }
    };
    let base = {
        let b = trimmed.strip_suffix("/*").unwrap_or(trimmed);
        if b.is_empty() { "/" } else { b }
    };
    if CRITICAL_PATHS.contains(&base) {
        return Some(RmRisk::CriticalPath);
    }
    if base.split('/').all(|part| part == "." || part == "..") {
        return Some(RmRisk::WorkingDirectory);
    }
    if base.starts_with('/')
        && let Some(cwd) = cwd
    {
        let cwd = cwd.trim_end_matches('/');
        if !cwd.is_empty() && (cwd == base || cwd.starts_with(&format!("{base}/"))) {
            return Some(RmRisk::WorkingDirectory);
        }
    }
    if changes_dir
        && token.glob
        && token.expansion == Expansion::None
        && !base.starts_with('/')
        && !base.starts_with('~')
    {
        return Some(RmRisk::RelativeGlobAfterCd);
    }
    None
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else { return false };
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Expansion {
    None,
    /// `${X:?}` — the shell aborts rather than expanding to nothing.
    Protected,
    Unprotected,
}

const fn merge(a: Expansion, b: Expansion) -> Expansion {
    match (a, b) {
        (Expansion::Unprotected, _) | (_, Expansion::Unprotected) => Expansion::Unprotected,
        (Expansion::Protected, _) | (_, Expansion::Protected) => Expansion::Protected,
        _ => Expansion::None,
    }
}

#[derive(Clone, Debug)]
struct Token {
    text: String,
    expansion: Expansion,
    glob: bool,
    /// Holds a quote or a backslash, so it is no keyword.
    quoted: bool,
    /// A brace follows without a blank: the word goes on there.
    cut: bool,
}

/// A command, and what is sure about it.
struct Segment {
    tokens: Vec<Token>,
    /// Outside of every block, function and subshell, and not in the background.
    top: bool,
    /// It runs whatever the commands before it return, and not in a pipe.
    starts: bool,
}

/// Where the reader stands among blocks and lists.
struct Place {
    /// What closes the open blocks.
    open: Vec<&'static str>,
    /// Something was closed that was not open: nothing is sure from there on.
    lost: bool,
    after: After,
    /// The first command of the list that a `&` would put in the background.
    list: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    /// `;`, a newline, or nothing.
    End,
    /// `&&`, `||`, `|`.
    Link,
    Other,
}

impl Place {
    const fn new() -> Self {
        Self { open: Vec::new(), lost: false, after: After::End, list: 0 }
    }

    fn close(&mut self, with: &str) {
        self.after = After::Other;
        // A pattern of a `case` ends with a bracket that nothing opened.
        if !(with == ")" && self.open.last() == Some(&"esac")) {
            self.lost |= self.open.pop() != Some(with);
        }
    }

    const fn is_top(&self) -> bool {
        self.open.is_empty() && !self.lost
    }

    fn end_command(&mut self, tokens: &mut Vec<Token>, segments: &mut Vec<Segment>) {
        if tokens.is_empty() {
            return;
        }
        let words = tokens.iter().map(|t| if t.quoted { "" } else { t.text.as_str() });
        for (i, word) in words.enumerate() {
            match word {
                "if" => self.open.push("fi"),
                "while" | "until" | "for" | "select" => self.open.push("done"),
                "case" => self.open.push("esac"),
                "fi" | "done" | "esac" if i == 0 => self.close(word),
                "then" | "do" | "else" | "elif" | "!" | "time" => {}
                _ => break,
            }
        }
        let starts = self.after == After::End;
        self.after = After::Other;
        segments.push(Segment { tokens: std::mem::take(tokens), top: self.is_top(), starts });
    }

    /// Takes the bracket or operator that follows `segments`.
    fn separator(&mut self, c: char, segments: &mut [Segment]) {
        match c {
            '(' => self.open.push(")"),
            '{' => self.open.push("}"),
            ')' => self.close(")"),
            '}' => self.close("}"),
            '|' => {
                if let Some(last) = segments.last_mut() {
                    last.starts = false;
                }
                self.after = After::Link;
            }
            // A line may end after `&&`.
            '\n' if self.after == After::Link => {}
            _ => {
                self.after = if c == '&' { After::Other } else { After::End };
                if self.is_top() {
                    if c == '&' {
                        segments[self.list..].iter_mut().for_each(|s| s.top = false);
                    }
                    self.list = segments.len();
                }
            }
        }
    }
}

struct Builder {
    text: String,
    expansion: Expansion,
    glob: bool,
    quoted: bool,
    started: bool,
    /// Commands that run while an expansion is read, and texts it holds.
    run: Vec<String>,
    texts: Vec<String>,
}

impl Builder {
    const fn new() -> Self {
        Self {
            text: String::new(),
            expansion: Expansion::None,
            glob: false,
            quoted: false,
            started: false,
            run: Vec::new(),
            texts: Vec::new(),
        }
    }

    /// Returns the next index.
    fn push_expansion(&mut self, chars: &[char], at: usize) -> usize {
        let mut texts = Vec::new();
        let (literal, kind, consumed) = read_expansion(chars, at, &mut texts);
        for text in texts {
            self.run.extend(text.run);
            self.texts.extend(text.all);
        }
        self.text.push_str(&literal);
        self.expansion = merge(self.expansion, kind);
        at + consumed
    }

    /// Returns the next index. Nothing inside a single-quoted run expands.
    fn read_single_quoted(&mut self, chars: &[char], at: usize) -> usize {
        self.started = true;
        self.quoted = true;
        let mut i = at + 1;
        while i < chars.len() && chars[i] != '\'' {
            self.text.push(chars[i]);
            i += 1;
        }
        i + usize::from(i < chars.len())
    }

    /// Returns the next index. Expansions inside double quotes still count.
    fn read_double_quoted(&mut self, chars: &[char], at: usize) -> usize {
        self.started = true;
        self.quoted = true;
        let mut i = at + 1;
        while i < chars.len() && chars[i] != '"' {
            if chars[i] == '\\' && i + 1 < chars.len() {
                self.text.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if chars[i] == '$' {
                i = self.push_expansion(chars, i);
                continue;
            }
            self.text.push(chars[i]);
            i += 1;
        }
        i + usize::from(i < chars.len())
    }

    fn flush(&mut self, segment: &mut Vec<Token>) {
        if self.started {
            segment.push(Token {
                text: std::mem::take(&mut self.text),
                expansion: self.expansion,
                glob: self.glob,
                quoted: self.quoted,
                cut: false,
            });
            self.quoted = false;
            self.expansion = Expansion::None;
            self.glob = false;
            self.started = false;
        }
    }
}

/// A here-document still to come: the word that ends it, and whether that line may be indented.
struct HereDoc {
    end: String,
    indented: bool,
    /// Its end word is quoted: the shell expands nothing in the text.
    quoted: bool,
}

/// The `<<WORD` starting at `chars[at]` and the index after it. `<<<` is not one.
fn read_here_doc(chars: &[char], at: usize) -> Option<(HereDoc, usize)> {
    let is = |i: usize, c: char| chars.get(i) == Some(&c);
    if !is(at, '<') || !is(at + 1, '<') || is(at + 2, '<') || (at > 0 && is(at - 1, '<')) {
        return None;
    }
    let indented = is(at + 2, '-');
    let mut i = at + 2 + usize::from(indented);
    while is(i, ' ') || is(i, '\t') {
        i += 1;
    }
    let mut end = String::new();
    let mut quoted = false;
    while let Some(&c) = chars.get(i).filter(|c| !c.is_whitespace() && !";|&<>()".contains(**c)) {
        i += 1;
        match c {
            '\'' | '"' => {
                let len = chars[i..].iter().position(|q| *q == c)?;
                end.extend(&chars[i..i + len]);
                i += len + 1;
                quoted = true;
            }
            '\\' => {
                end.push(*chars.get(i)?);
                i += 1;
                quoted = true;
            }
            c => end.push(c),
        }
    }
    (quoted || !end.is_empty()).then_some((HereDoc { end, indented, quoted }, i))
}

/// The texts of here-documents, and the index behind the last one.
struct Texts {
    end: usize,
    /// What the shell runs while it reads them: `$(…)` and backticks.
    run: Vec<String>,
    all: Vec<String>,
}

/// Reads the texts of `docs`, which start after the newline at `at`. `None` when one never ends:
/// then it may not have been a here-document at all.
fn read_texts(chars: &[char], at: usize, docs: &[HereDoc]) -> Option<Texts> {
    let mut texts = Texts { end: at, run: Vec::new(), all: Vec::new() };
    for doc in docs {
        let first = texts.end + 1;
        loop {
            let start = texts.end + 1;
            let line = chars.get(start..)?;
            let len = line.iter().position(|c| *c == '\n').unwrap_or(line.len());
            texts.end = start + len;
            let text: String = line[..len].iter().collect();
            if doc.end == if doc.indented { text.trim_start_matches('\t') } else { &text } {
                let body = &chars[first..start];
                if !doc.quoted {
                    texts.run.extend(substitutions(body));
                }
                texts.all.push(body.iter().collect());
                break;
            }
        }
    }
    Some(texts)
}

/// The commands in `$(…)` and in backticks.
fn substitutions(text: &[char]) -> Vec<String> {
    let mut found = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let len = match text[i] {
            '\\' => 2,
            '$' if text.get(i + 1) == Some(&'(') => {
                let len = read_expansion(text, i, &mut Vec::new()).2;
                let inner = &text[i + 2..i + len];
                found.push(inner.iter().collect());
                found.extend(substitutions(inner));
                len
            }
            '`' => {
                let rest = &text[i + 1..];
                let len = rest.iter().position(|c| *c == '`').unwrap_or(rest.len());
                found.push(rest[..len].iter().collect());
                len + 2
            }
            _ => 1,
        };
        i += len;
    }
    found
}

/// Whether a text given to `segment` is run as commands.
fn runs_its_input(segment: &[Token]) -> bool {
    let named = |t: &Token, names: &[&str]| names.contains(&basename(&t.text));
    let any = |names: &[&str]| segment.iter().any(|t| named(t, names));
    let asks_for_a_shell = |t: &Token| {
        let short = t.text.strip_prefix('-').filter(|f| !f.starts_with('-') && f.len() < 5);
        matches!(t.text.as_str(), "--login" | "--shell")
            || short.is_some_and(|f| f.contains(['s', 'i']))
    };
    let shells = ["sh", "bash", "zsh", "dash", "ksh", "ash", "fish", "ssh", "su"];
    let openers = ["chroot", "nsenter", "unshare", "machinectl", "systemd-run"];
    if any(&shells)
        || any(&openers)
        || (any(&["sudo", "doas"]) && segment.iter().any(asks_for_a_shell))
    {
        return true;
    }
    let Some(head) = segment.get(command_start(segment)) else { return false };
    let runner = ["eval", "source", ".", "xargs", "parallel", "at", "batch"];
    named(head, &runner)
        || (head.text.starts_with('$') && head.expansion != Expansion::None)
        || (named(head, &["docker", "podman", "kubectl"]) && any(&["run", "exec"]))
}

/// Whether `line` closes a block or a loop.
fn closes(line: &str) -> bool {
    let first = line.trim_start();
    first.starts_with(['}', ')'])
        || ["done", "fi", "esac"].iter().any(|word| {
            let rest = first.strip_prefix(word);
            rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        })
}

/// Whether what `line` prints goes to a command that runs it, on one of the lines after the texts:
/// the pipe goes on there, or ends the block around it.
fn runs_later(line: &str, after: &[char]) -> bool {
    let goes_on = |line: &str| {
        let line = line.trim_end().trim_end_matches('&');
        line.ends_with('|') && !line.ends_with("||")
    };
    let runs = |line: &str| lex(line).0.iter().any(|s| runs_its_input(&s.tokens));
    let mut piped = goes_on(line);
    for line in after.split(|c| *c == '\n').skip(1) {
        let line: String = line.iter().collect();
        if (piped || (closes(&line) && line.contains('|'))) && runs(&line) {
            return true;
        }
        piped = goes_on(&line) || (piped && line.trim().is_empty());
    }
    false
}

/// Whether a text is run by a command on another line than the one that ends `before` it: earlier
/// in the block that line closes, or `after` the text.
fn runs_around(earlier: &[Segment], before: &[char], after: &[char]) -> bool {
    let start = before.iter().rposition(|c| *c == '\n').map_or(0, |at| at + 1);
    let line: String = before[start..].iter().collect();
    (closes(&line) && earlier.iter().any(|s| runs_its_input(&s.tokens))) || runs_later(&line, after)
}

/// The commands of `command`, and the texts in it that run too. An empty command stands before the
/// text of a here-document that is read as commands.
fn lex(command: &str) -> (Vec<Segment>, Vec<String>) {
    let chars: Vec<char> = command.chars().collect();
    let len = chars.len();
    let mut segments: Vec<Segment> = Vec::new();
    let mut place = Place::new();
    let mut segment: Vec<Token> = Vec::new();
    let mut tok = Builder::new();
    let mut docs: Vec<HereDoc> = Vec::new();
    let mut line_start = 0;
    // Commands inside texts, and the texts inside expansions of the current line.
    let mut run: Vec<String> = Vec::new();
    let mut i = 0;
    while i < len {
        let c = chars[i];
        if let Some((doc, next)) = read_here_doc(&chars, i) {
            tok.flush(&mut segment);
            docs.push(doc);
            i = next;
            continue;
        }
        match c {
            '#' if !tok.started && (i == 0 || " \t\r\n;&|()".contains(chars[i - 1])) => {
                i += chars[i..].iter().position(|c| *c == '\n').unwrap_or(len - i);
            }
            ' ' | '\t' | '\r' => {
                tok.flush(&mut segment);
                i += 1;
            }
            '\n' | ';' | '(' | ')' | '{' | '}' => {
                let cut = tok.started && matches!(c, '{' | '}');
                tok.flush(&mut segment);
                if let Some(last) = segment.last_mut() {
                    last.cut = cut;
                }
                place.end_command(&mut segment, &mut segments);
                place.separator(c, &mut segments);
                if c == '\n' {
                    let docs = std::mem::take(&mut docs);
                    let texts = read_texts(&chars, i, &docs);
                    let runs = segments[line_start..].iter().any(|s| runs_its_input(&s.tokens))
                        || texts.as_ref().is_some_and(|t| {
                            !docs.is_empty() && runs_around(&segments, &chars[..i], &chars[t.end..])
                        });
                    if runs {
                        run.append(&mut tok.texts);
                    }
                    tok.texts.clear();
                    if runs && !docs.is_empty() {
                        segments.push(Segment { tokens: Vec::new(), top: false, starts: false });
                    } else if let Some(texts) = texts {
                        i = texts.end;
                        run.extend(texts.run);
                    }
                    line_start = segments.len();
                }
                i += 1;
            }
            '&' | '|' => {
                tok.flush(&mut segment);
                place.end_command(&mut segment, &mut segments);
                let double = chars.get(i + 1) == Some(&c);
                // `2>&1` and `&>file` are no operators.
                let redirects = c == '&'
                    && (chars.get(i + 1) == Some(&'>') || (i > 0 && "<>".contains(chars[i - 1])));
                if double {
                    place.after = After::Link;
                } else if !redirects {
                    place.separator(c, &mut segments);
                }
                i += 1 + usize::from(double);
            }
            '\'' => i = tok.read_single_quoted(&chars, i),
            '"' => i = tok.read_double_quoted(&chars, i),
            '\\' => {
                tok.started = true;
                tok.quoted = true;
                if i + 1 < len {
                    tok.text.push(chars[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' => {
                tok.started = true;
                i = tok.push_expansion(&chars, i);
            }
            _ => {
                tok.started = true;
                tok.glob |= matches!(c, '*' | '?' | '[');
                tok.text.push(c);
                i += 1;
            }
        }
    }
    tok.flush(&mut segment);
    place.end_command(&mut segment, &mut segments);
    if segments[line_start..].iter().any(|s| runs_its_input(&s.tokens)) {
        run.append(&mut tok.texts);
    }
    run.append(&mut tok.run);
    (segments, run)
}

/// Read the expansion starting at `chars[at]` (`'$'`). Returns its literal
/// text, its kind, and how many characters were consumed.
fn read_expansion(chars: &[char], at: usize, texts: &mut Vec<Texts>) -> (String, Expansion, usize) {
    let len = chars.len();
    if at + 1 >= len {
        return ("$".to_string(), Expansion::None, 1);
    }
    match chars[at + 1] {
        '{' => {
            let mut j = at + 2;
            while j < len && chars[j] != '}' {
                j += 1;
            }
            let inner: String = chars[at + 2..j.min(len)].iter().collect();
            let end = if j < len { j + 1 } else { len };
            let literal: String = chars[at..end].iter().collect();
            let kind =
                if inner.contains(":?") { Expansion::Protected } else { Expansion::Unprotected };
            (literal, kind, end - at)
        }
        '(' => {
            let mut depth = 0;
            let mut docs: Vec<HereDoc> = Vec::new();
            let mut j = at + 1;
            while j < len {
                if let Some((doc, next)) = read_here_doc(chars, j) {
                    docs.push(doc);
                    j = next;
                    continue;
                }
                match chars[j] {
                    '\n' => {
                        if let Some(read) = read_texts(chars, j, &std::mem::take(&mut docs)) {
                            j = read.end;
                            texts.push(read);
                        }
                    }
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            let literal: String = chars[at..j.min(len)].iter().collect();
            (literal, Expansion::Unprotected, j.min(len) - at)
        }
        c if c.is_ascii_alphanumeric() || c == '_' => {
            let mut j = at + 1;
            while j < len && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let literal: String = chars[at..j].iter().collect();
            (literal, Expansion::Unprotected, j - at)
        }
        c => (format!("${c}"), Expansion::Unprotected, 2),
    }
}

#[cfg(test)]
mod tests;
