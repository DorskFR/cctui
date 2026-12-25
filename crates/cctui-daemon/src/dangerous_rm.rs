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
            let made = |name: &str, bare: bool| {
                let holds = |file: &&NewFile| file.set_at < at && file.name == name;
                *top && new_files.iter().find(holds).is_some_and(|file| bare || file.sure)
            };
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
fn is_new_file(token: &Token, made: impl Fn(&str, bool) -> bool, cwd: Option<&str>) -> bool {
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
    made(name, rest.is_empty()) && (rest.is_empty() || plain_path())
}

const fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// A variable that `mktemp` set.
struct NewFile<'a> {
    name: &'a str,
    /// Of the command that sets it.
    set_at: usize,
    /// That command runs for certain: if not, only the variable alone is harmless.
    sure: bool,
}

/// The variables that hold what `mktemp` made in every command after the one they are listed with,
/// or nothing: set there and nowhere else, by a command in this shell. Nothing is listed when the
/// command holds anything that may set a variable without naming it.
fn new_files<'a>(command: &'a str, segments: &'a [Segment]) -> Vec<NewFile<'a>> {
    let names =
        |name| words(command, name).any(|(before, _)| name != "PATH" || !before.ends_with('$'));
    if segments.iter().any(|s| may_set_any(&s.tokens))
        || ["IFS", "TMPDIR", "PATH"].into_iter().any(names)
    {
        return Vec::new();
    }
    let sets = |s: &&Segment| s.top && !s.piped && s.tokens.iter().all(|t| is_assignment(&t.text));
    let set = segments.iter().enumerate().filter(|(_, s)| sets(s));
    set.flat_map(|(at, s)| {
        s.tokens.iter().filter_map(made_by_mktemp).map(move |n| (at, s.after, n))
    })
    .filter(|(_, after, name)| match after {
        After::End => !may_be_inherited(name),
        // Skipped, it leaves what the environment holds. No list knows all those names, but
        // none has one letter.
        After::And => name.len() == 1 && *name != "_",
        After::Link | After::Word | After::Other => false,
    })
    .filter(|(.., name)| set_once(command, name))
    .map(|(set_at, after, name)| NewFile { name, set_at, sure: after == After::End })
    .collect()
}

/// The variable `token` sets to what `mktemp` alone prints: one path without a blank in it.
fn made_by_mktemp(token: &Token) -> Option<&str> {
    let (name, value) = token.text.split_once('=')?;
    let mut made = value.strip_prefix("$(")?.strip_suffix(')')?.split([' ', '\t']);
    let by_mktemp = matches!(made.next()?, "mktemp" | "/usr/bin/mktemp" | "/bin/mktemp");
    let plain = |word: &str| {
        !word.starts_with("--h")
            && !word.starts_with("--v")
            && word.chars().all(|c| in_name(c) || "./=-".contains(c))
    };
    (by_mktemp && made.all(plain)).then_some(name)
}

/// Whether the shell or its environment may give `name` a value of its own.
fn may_be_inherited(name: &str) -> bool {
    const NAMES: [&str; 30] = [
        "_",
        "CDPATH",
        "COLUMNS",
        "COPROC",
        "DIRSTACK",
        "EUID",
        "FUNCNAME",
        "GROUPS",
        "HOME",
        "IFS",
        "LANG",
        "LINENO",
        "LINES",
        "MAPFILE",
        "OLDPWD",
        "OPTARG",
        "OPTIND",
        "PATH",
        "PIPESTATUS",
        "PPID",
        "PWD",
        "RANDOM",
        "REPLY",
        "SECONDS",
        "SHELL",
        "SHLVL",
        "SRANDOM",
        "TMPDIR",
        "UID",
        "USER",
    ];
    let prefixes = ["BASH", "EPOCH", "LC_", "XDG_", "CLAUDE_", "CCTUI_", "ANTHROPIC_"];
    NAMES.contains(&name) || prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// Whether `segment` may set a variable whose name does not stand in the command, or make `mktemp`
/// mean something else.
fn may_set_any(segment: &[Token]) -> bool {
    const SETS: [&str; 11] = [
        "eval",
        "source",
        "read",
        "mapfile",
        "readarray",
        "builtin",
        "trap",
        "alias",
        "shopt",
        "enable",
        "hash",
    ];
    const DECLARES: [&str; 7] =
        ["declare", "typeset", "local", "export", "readonly", "let", "unset"];
    // An empty command stands for a here-document that a shell reads.
    if segment.is_empty() {
        return true;
    }
    // Lines joined between two words.
    let joined = segment.iter().take_while(|t| t.text == "\n").count();
    let segment = &segment[joined..];
    let any = |names: &[&str]| segment.iter().any(|t| names.contains(&t.text.as_str()));
    let hides = |head: &Token| {
        let word = head.text.trim_start_matches(|c: char| c.is_ascii_digit());
        matches!(word, "." | "\n")
            || word.starts_with(['<', '>'])
            || head.expansion != Expansion::None
            || head.text.contains('`')
            || (head.glob && !matches!(word, "[" | "[["))
    };
    let plain = |t: &Token| {
        let name = t.text.split('=').next().unwrap_or_default();
        let odd = t.quoted || t.cut || t.glob || t.expansion != Expansion::None;
        !(odd || name.is_empty() || t.text.contains('`')) && name.chars().all(in_name)
    };
    let declared = segment.iter().skip_while(|t| !DECLARES.contains(&t.text.as_str())).skip(1);
    let is_set = |t: &Token| t.text.contains('=');
    any(&SETS)
        || segment.get(command_start(segment)).is_some_and(hides)
        || segment.iter().any(|t| t.text.starts_with("mktemp") || t.joined)
        || (any(&["printf"]) && segment.iter().any(|t| t.text.starts_with("-v")))
        || !declared.into_iter().all(plain)
        || segment.iter().take_while(|t| is_set(t)).any(|t| t.odd_name)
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
        } else if !(before.ends_with('$')
            || is_part_of_a_word(before, after) && !after.starts_with('='))
        {
            let starts = before.is_empty() || before.ends_with([' ', '\t', '\n', ';']);
            if !starts || !(after.starts_with("=$(") || after.starts_with("=\"$(")) {
                return false;
            }
            sets += 1;
        }
    }
    sets == 1
}

/// Whether what stands between is an option letter, a file name, a format, or a part of a long
/// option: `-d`, `/d`, `%d`, `--d-x`.
fn is_part_of_a_word(before: &str, after: &str) -> bool {
    before.ends_with(['/', '%'])
        || (before.ends_with('-') && !before.ends_with("--"))
        || (before.ends_with(" --") && after.starts_with('-'))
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
#[allow(clippy::struct_excessive_bools)]
struct Token {
    text: String,
    expansion: Expansion,
    glob: bool,
    /// Holds a quote or a backslash, so it is no keyword.
    quoted: bool,
    /// A brace follows without a blank: the word goes on there.
    cut: bool,
    /// Two lines are joined inside it.
    joined: bool,
    /// What stands before the first `=` is not written in plain letters.
    odd_name: bool,
}

/// A command, and what is sure about it.
struct Segment {
    tokens: Vec<Token>,
    /// Outside of every block, function and subshell, and not in the background.
    top: bool,
    piped: bool,
    after: After,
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
    And,
    /// `||`, `|`.
    Link,
    /// `{a,b}`: the command goes on.
    Word,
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

    /// Ends the command `tokens` at the brace `c`, which has `next` behind it. It is a block only as
    /// a word of its own where a command starts.
    fn brace(
        &mut self,
        c: char,
        next: Option<char>,
        tokens: &mut Vec<Token>,
        to: &mut Vec<Segment>,
    ) {
        const BEFORE: [&str; 9] =
            ["then", "do", "else", "elif", "if", "while", "until", "!", "time"];
        let alone = next.is_none_or(|c| c.is_whitespace() || ";&|()<>".contains(c));
        let keyword = |t: &Token| !t.quoted && !t.cut && BEFORE.contains(&t.text.as_str());
        let is_block = alone && tokens.iter().all(|t| c == '{' && keyword(t));
        // Of `{source,x}` and `ev{al,x}` the shell makes a command word.
        let joined = tokens.iter().take_while(|t| t.text == "\n").count();
        let words = &tokens[joined..];
        let in_command_word = self.after != After::Word
            && words.get(command_start(words)).is_none_or(|head| head.cut);
        self.end_command(tokens, to);
        if c == '{' && !alone {
            // `{a,b}`: what it holds is taken for a block, to be on the safe side.
            self.lost |= in_command_word;
            self.open.push("{}");
            self.after = After::Word;
        } else if c == '}' && self.open.last() == Some(&"{}") {
            self.close("{}");
            self.after = After::Word;
        } else {
            self.lost |= !is_block;
            if c == '{' {
                self.open.push("}");
            } else {
                self.close("}");
            }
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
        let after = std::mem::replace(&mut self.after, After::Other);
        let tokens = std::mem::take(tokens);
        segments.push(Segment { tokens, top: self.is_top(), piped: false, after });
    }

    /// Ends the last command. Where a block is still open, nothing is sure.
    fn end(&mut self, tokens: &mut Vec<Token>, segments: &mut Vec<Segment>) {
        self.end_command(tokens, segments);
        let paired = self.is_top();
        for segment in segments {
            segment.top &= paired;
        }
    }

    /// Takes the operator at `chars[at]`, a `&` or `|`, and returns its length.
    fn operator(&mut self, chars: &[char], at: usize, segments: &mut [Segment]) -> usize {
        let next = chars.get(at + 1);
        match (chars[at], next) {
            ('&', Some('&')) => self.after = After::And,
            ('|', Some('|')) => self.after = After::Link,
            // `2>&1` and `&>file` are no operators.
            ('&', _) if next == Some(&'>') || (at > 0 && "<>".contains(chars[at - 1])) => {}
            (c, _) => self.separator(c, segments),
        }
        1 + usize::from(next == Some(&chars[at]) || (chars[at] == '|' && next == Some(&'&')))
    }

    /// Takes the bracket or operator that follows `segments`.
    fn separator(&mut self, c: char, segments: &mut [Segment]) {
        match c {
            '(' => self.open.push(")"),
            ')' => self.close(")"),
            '|' => {
                if let Some(last) = segments.last_mut() {
                    last.piped = true;
                }
                self.after = After::Link;
            }
            // A line may end after `&&`.
            '\n' if matches!(self.after, After::And | After::Link) => {}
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

#[allow(clippy::struct_excessive_bools)]
struct Builder {
    text: String,
    expansion: Expansion,
    glob: bool,
    quoted: bool,
    joined: bool,
    odd_name: bool,
    cut: bool,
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
            joined: false,
            odd_name: false,
            cut: false,
            started: false,
            run: Vec::new(),
            texts: Vec::new(),
        }
    }

    /// Notes that what comes next is not a plain letter.
    fn quote(&mut self) {
        self.started = true;
        self.quoted = true;
        self.odd_name |= !self.text.contains('=');
    }

    /// Returns the next index.
    fn push_expansion(&mut self, chars: &[char], at: usize) -> usize {
        self.odd_name |= !self.text.contains('=');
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
        self.quote();
        let mut i = at + 1;
        while i < chars.len() && chars[i] != '\'' {
            self.text.push(chars[i]);
            i += 1;
        }
        i + usize::from(i < chars.len())
    }

    /// Returns the next index. Expansions inside double quotes still count.
    fn read_double_quoted(&mut self, chars: &[char], at: usize) -> usize {
        self.quote();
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
                text: self.text.clone(),
                expansion: self.expansion,
                glob: self.glob,
                quoted: self.quoted,
                cut: self.cut,
                // Alone it stands between two words.
                joined: self.joined && self.text != "\n",
                odd_name: self.odd_name,
            });
            self.text.clear();
            (self.quoted, self.joined, self.odd_name, self.cut) = (false, false, false, false);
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
            '{' | '}' => {
                tok.cut = tok.started;
                tok.flush(&mut segment);
                i += 1;
                place.brace(c, chars.get(i).copied(), &mut segment, &mut segments);
            }
            '\n' | ';' | '(' | ')' => {
                tok.flush(&mut segment);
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
                        segments.push(Segment {
                            tokens: Vec::new(),
                            top: false,
                            piped: false,
                            after: After::Other,
                        });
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
                i += place.operator(&chars, i, &mut segments);
            }
            '\'' => i = tok.read_single_quoted(&chars, i),
            '"' => i = tok.read_double_quoted(&chars, i),
            '\\' => {
                tok.quote();
                tok.joined |= chars.get(i + 1) == Some(&'\n');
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
    place.end(&mut segment, &mut segments);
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
