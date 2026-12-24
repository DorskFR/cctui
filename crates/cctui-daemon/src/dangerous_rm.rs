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
}

impl Builder {
    const fn new() -> Self {
        Self { text: String::new(), expansion: Expansion::None, glob: false, started: false }
    }

    /// Returns the next index.
    fn push_expansion(&mut self, chars: &[char], at: usize) -> usize {
        let (literal, kind, consumed) = read_expansion(chars, at);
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

fn lex(command: &str) -> Vec<Vec<Token>> {
    let chars: Vec<char> = command.chars().collect();
    let len = chars.len();
    let mut segments: Vec<Vec<Token>> = Vec::new();
    let mut segment: Vec<Token> = Vec::new();
    let mut tok = Builder::new();
    let mut i = 0;
    while i < len {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\r' => {
                tok.flush(&mut segment);
                i += 1;
            }
            '\n' | ';' | '(' | ')' | '{' | '}' => {
                tok.flush(&mut segment);
                if !segment.is_empty() {
                    segments.push(std::mem::take(&mut segment));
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
    segments
}

/// Read the expansion starting at `chars[at]` (`'$'`). Returns its literal
/// text, its kind, and how many characters were consumed.
fn read_expansion(chars: &[char], at: usize) -> (String, Expansion, usize) {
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
            let mut j = at + 1;
            while j < len {
                match chars[j] {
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
