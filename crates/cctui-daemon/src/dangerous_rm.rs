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
    let mut known: Vec<(&str, String)> = Vec::new();
    for segment in &segments {
        if segment.is_empty() {
            // The text of a here-document may run in another shell.
            known.clear();
        }
        known.extend(assignments(segment).filter(|(name, _)| !set_otherwise(&segments, name)));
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
            if token.text.is_empty() || known_to_be_harmless(token, &known, cwd) {
                continue;
            }
            if let Some(risk) = classify(token, *changes_dir, cwd) {
                return Some(DangerousRm { target: token.text.clone(), risk });
            }
        }
    }
    run.iter().find_map(|text| scan(text, cwd, changes_dir))
}

/// Whether `token` starts with a variable the same command set, and is no risk with its value nor
/// without it: the assignment may have failed or been skipped. With a glob behind it Claude Code
/// asks whatever the value is.
fn known_to_be_harmless(token: &Token, known: &[(&str, String)], cwd: Option<&str>) -> bool {
    if token.glob || token.expansion != Expansion::Unprotected {
        return false;
    }
    let Some(target) = token.text.strip_prefix('$') else { return false };
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let braced = target.strip_prefix('{').and_then(|t| t.split_once('}'));
    let (name, rest) = braced
        .unwrap_or_else(|| target.split_at(target.find(|c| !is_name(c)).unwrap_or(target.len())));
    let harmless = |text: String| {
        let plain = Token { text, expansion: Expansion::None, glob: false };
        classify(&plain, false, cwd).is_none()
    };
    let mut values = known.iter().filter(|(of, _)| *of == name).map(|(_, value)| value).peekable();
    values.peek().is_some()
        && !rest.contains(['$', '`'])
        && values.all(|value| harmless(format!("{value}{rest}")))
        && (rest.is_empty() || harmless(rest.to_owned()))
}

/// The variable `token` sets and its value, where that can be told: a fixed path, one in the home
/// directory, or what `mktemp` alone makes.
fn assigned(token: &Token) -> Option<(&str, String)> {
    let (name, value) = token.text.split_once('=').filter(|_| is_assignment(&token.text))?;
    let expands = token.expansion == Expansion::Unprotected;
    let made = value.strip_prefix("$(").and_then(|v| v.strip_suffix(')')).filter(|_| expands);
    if let Some(made) = made {
        let alone = !made.contains([';', '|', '&', '(', ')', '`', '\n']);
        let by_mktemp = made.split_whitespace().next().is_some_and(|w| basename(w) == "mktemp");
        return (alone && by_mktemp).then(|| (name, "/tmp/new/file".to_owned()));
    }
    let home = ["$HOME", "${HOME}"].iter().find_map(|home| value.strip_prefix(home));
    let value = home
        .filter(|rest| expands && (rest.is_empty() || rest.starts_with('/')))
        .map_or_else(|| value.to_owned(), |rest| format!("~{rest}"))
        .replace("$$", "1");
    let splits = |c: char| c.is_whitespace() || "$`*?[".contains(c);
    (!value.is_empty() && !value.contains(splits)).then_some((name, value))
}

/// What `segment` leaves set for the commands after it.
fn assignments(segment: &[Token]) -> impl Iterator<Item = (&str, String)> {
    let declares = |t: &Token| {
        matches!(t.text.as_str(), "export" | "local" | "declare" | "readonly" | "typeset")
    };
    let sets = command_start(segment) == segment.len() || segment.first().is_some_and(declares);
    segment.iter().filter(move |_| sets).filter_map(assigned)
}

/// Whether anything in the command may set or unset `name` in another way: `M=$X`, `read M`.
fn set_otherwise(segments: &[Vec<Token>], name: &str) -> bool {
    segments.iter().flatten().any(|token| {
        let rest = token.text.strip_prefix(name);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['=', '+', '[']))
            && assigned(token).is_none()
    })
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
}

struct Builder {
    text: String,
    expansion: Expansion,
    glob: bool,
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
            });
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
    if any(&["sh", "bash", "zsh", "dash", "ksh", "ash", "fish", "ssh", "su"])
        || (any(&["sudo", "doas"]) && segment.iter().any(asks_for_a_shell))
    {
        return true;
    }
    let Some(head) = segment.get(command_start(segment)) else { return false };
    let runner = [
        "eval",
        "source",
        ".",
        "xargs",
        "parallel",
        "at",
        "batch",
        "chroot",
        "nsenter",
        "unshare",
        "machinectl",
    ];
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
    let runs = |line: &str| lex(line).0.iter().any(|s| runs_its_input(s));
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
fn runs_around(earlier: &[Vec<Token>], before: &[char], after: &[char]) -> bool {
    let start = before.iter().rposition(|c| *c == '\n').map_or(0, |at| at + 1);
    let line: String = before[start..].iter().collect();
    (closes(&line) && earlier.iter().any(|s| runs_its_input(s))) || runs_later(&line, after)
}

/// The commands of `command`, and the texts in it that run too. An empty command stands before the
/// text of a here-document that is read as commands.
fn lex(command: &str) -> (Vec<Vec<Token>>, Vec<String>) {
    let chars: Vec<char> = command.chars().collect();
    let len = chars.len();
    let mut segments: Vec<Vec<Token>> = Vec::new();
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
                tok.flush(&mut segment);
                if !segment.is_empty() {
                    segments.push(std::mem::take(&mut segment));
                }
                if c == '\n' {
                    let docs = std::mem::take(&mut docs);
                    let texts = read_texts(&chars, i, &docs);
                    let runs = segments[line_start..].iter().any(|s| runs_its_input(s))
                        || texts.as_ref().is_some_and(|t| {
                            !docs.is_empty() && runs_around(&segments, &chars[..i], &chars[t.end..])
                        });
                    if runs {
                        run.append(&mut tok.texts);
                    }
                    tok.texts.clear();
                    if runs && !docs.is_empty() {
                        segments.push(Vec::new());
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
                if !segment.is_empty() {
                    segments.push(std::mem::take(&mut segment));
                }
                i += 1;
                if i < len && chars[i] == c {
                    i += 1;
                }
            }
            '\'' => i = tok.read_single_quoted(&chars, i),
            '"' => i = tok.read_double_quoted(&chars, i),
            '\\' => {
                tok.started = true;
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
            '*' | '?' | '[' => {
                tok.started = true;
                tok.glob = true;
                tok.text.push(c);
                i += 1;
            }
            _ => {
                tok.started = true;
                tok.text.push(c);
                i += 1;
            }
        }
    }
    tok.flush(&mut segment);
    if !segment.is_empty() {
        segments.push(segment);
    }
    if segments[line_start..].iter().any(|s| runs_its_input(s)) {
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
        // The number of the shell is never empty.
        '$' => ("$$".to_owned(), Expansion::None, 2),
        c => (format!("${c}"), Expansion::Unprotected, 2),
    }
}

#[cfg(test)]
mod tests;
