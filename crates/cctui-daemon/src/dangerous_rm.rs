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
    let mut changes_dir = false;
    for segment in lex(command) {
        let head = command_start(&segment);
        let Some(first) = segment.get(head) else { continue };
        match basename(&first.text) {
            "cd" | "pushd" => {
                changes_dir = true;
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
            if token.text.is_empty() {
                continue;
            }
            if let Some(risk) = classify(token, changes_dir, cwd) {
                return Some(DangerousRm { target: token.text.clone(), risk });
            }
        }
    }
    None
}

/// Where the command itself begins, after assignments, wrappers with their
/// flags, and the shell keywords a command can follow.
fn command_start(segment: &[Token]) -> usize {
    let mut wrapped = false;
    let own = segment.iter().position(|token| {
        let word = basename(&token.text);
        if matches!(word, "sudo" | "env" | "command" | "nohup" | "time" | "exec") {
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
        if matches!(c, '\'' | '"' | '\\') {
            quoted = true;
        } else {
            end.push(c);
        }
        i += 1;
    }
    (!end.is_empty()).then_some((HereDoc { end, indented, quoted }, i))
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
    let shell = |t: &Token| {
        matches!(basename(&t.text), "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ssh")
    };
    let runner = |t: &Token| {
        matches!(basename(&t.text), "eval" | "source" | "." | "su" | "xargs" | "parallel")
    };
    segment.iter().any(shell) || segment.get(command_start(segment)).is_some_and(runner)
}

fn lex(command: &str) -> Vec<Vec<Token>> {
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
            '#' if !tok.started => {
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
                    let runs = segments[line_start..].iter().any(|s| runs_its_input(s));
                    if runs {
                        run.append(&mut tok.texts);
                    }
                    tok.texts.clear();
                    let docs = std::mem::take(&mut docs);
                    if !runs && let Some(texts) = read_texts(&chars, i, &docs) {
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
    segments.extend(run.iter().flat_map(|text| lex(text)));
    segments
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
