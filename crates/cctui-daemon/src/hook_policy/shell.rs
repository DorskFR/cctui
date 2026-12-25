//! What the shell-command shims share: the payload they read, the exit-code
//! contract, and one reader of commands: redirects, substitutions, wrappers.

use std::io::Read as _;

use serde_json::Value;

pub use super::shim::BLOCK;

pub(super) const MAX_DEPTH: usize = 8;
pub(super) const SHELLS: &[&str] =
    &["sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "fish", "csh", "tcsh", "pwsh"];
const KEYWORDS: &[&str] =
    &["if", "then", "else", "elif", "do", "while", "until", "!", "{", "coproc"];

/// The command does not lex, or nests deeper than the shim follows.
#[derive(Debug, PartialEq, Eq)]
pub struct Unparseable;

/// Decide on the hook payload on stdin; returns the exit code.
pub(super) fn run(decide: fn(&str) -> (i32, Option<String>)) -> i32 {
    let mut stdin = String::new();
    let (code, message) = match std::io::stdin().read_to_string(&mut stdin) {
        Ok(_) => decide(&stdin),
        Err(err) => (BLOCK, Some(format!("cctui: cannot read the hook payload: {err}"))),
    };
    if let Some(message) = message {
        eprintln!("{message}");
    }
    code
}

pub(super) fn shell_command(payload: &Value) -> Option<String> {
    let input = payload.get("tool_input")?;
    ["command", "cmd"].iter().find_map(|key| match input.get(key)? {
        Value::String(command) => Some(command.clone()),
        Value::Array(argv) => {
            let words: Option<Vec<String>> =
                argv.iter().map(|w| w.as_str().map(super::shell_quote)).collect();
            words.map(|w| w.join(" "))
        }
        _ => None,
    })
}

/// A wrapper's flags that take a value; `None` is no wrapper.
fn wrapper(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "sudo" | "doas" => &[
            "-u",
            "-g",
            "-C",
            "-D",
            "-h",
            "-p",
            "-r",
            "-t",
            "-U",
            "-R",
            "-T",
            "--user",
            "--group",
            "--chdir",
            "--chroot",
            "--host",
            "--prompt",
            "--role",
            "--type",
            "--other-user",
        ],
        "env" => &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
        "exec" => &["-a"],
        "nice" => &["-n", "--adjustment"],
        "ionice" => &["-n", "-c", "--class", "--classdata"],
        "time" => &["-f", "-o", "--format", "--output"],
        "timeout" => &["-k", "-s", "--kill-after", "--signal"],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "taskset" => &["-c", "--cpu-list"],
        "xargs" => &[
            "-I",
            "-n",
            "-P",
            "-L",
            "-s",
            "-d",
            "-E",
            "-a",
            "--max-args",
            "--max-procs",
            "--max-chars",
            "--delimiter",
            "--arg-file",
        ],
        "command" | "builtin" | "nohup" | "setsid" | "unbuffer" | "busybox" | "chrt" => &[],
        _ => return None,
    })
}

/// The options that start `words`, up to the program or operand after them.
pub(super) struct Options<'a> {
    pub next: usize,
    flags: Vec<(String, &'a str)>,
}

impl<'a> Options<'a> {
    pub(super) fn value(&self, names: &[&str]) -> Option<&'a str> {
        self.flags.iter().find(|(flag, _)| names.contains(&flag.as_str())).map(|(_, v)| *v)
    }
}

/// Reads options, joined short ones too (`-nu bob`), with the values `valued`
/// names, and the assignments and numbers a wrapper takes among them.
pub(super) fn options<'a>(words: &'a [Word], valued: &[&str]) -> Options<'a> {
    let mut out = Options { next: 0, flags: Vec::new() };
    while let Some(word) = words.get(out.next) {
        let text = word.text.as_str();
        let option = text.starts_with('-');
        if !option && !is_assignment(text) && !is_number(text) {
            break;
        }
        out.next += 1;
        if text == "--" {
            break;
        }
        let mut found = Vec::new();
        if let Some(long) = text.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            found.push((format!("--{name}"), value));
        } else if option {
            for (i, c) in text.char_indices().skip(1) {
                let flag = format!("-{c}");
                let rest = &text[i + c.len_utf8()..];
                let takes = valued.contains(&flag.as_str());
                found.push((flag, Some(rest).filter(|r| takes && !r.is_empty())));
                if takes {
                    break;
                }
            }
        }
        for (flag, mut value) in found {
            if value.is_none() && valued.contains(&flag.as_str()) {
                value = words.get(out.next).map(|w| w.text.as_str());
                out.next += 1;
            }
            out.flags.push((flag, value.unwrap_or_default()));
        }
    }
    out.next = out.next.min(words.len());
    out
}

/// What a simple command runs, its keywords, assignments and wrappers aside.
pub(super) enum Runs<'a> {
    Nothing,
    Program(&'a Word, &'a [Word]),
    /// `env -S 'command'`.
    Script(String),
    /// `sudo -s`, `sudo -i`.
    Shell,
}

pub(super) fn runs(words: &[Word]) -> Runs<'_> {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        i += 1;
        if is_assignment(&word.text) || KEYWORDS.contains(&word.text.as_str()) {
            continue;
        }
        let name = basename(&word.text);
        let Some(valued) = wrapper(name).filter(|_| word.inner.is_empty()) else {
            return Runs::Program(word, &words[i..]);
        };
        let opts = options(&words[i..], valued);
        i += opts.next;
        match name {
            "command" if opts.value(&["-v", "-V"]).is_some() => return Runs::Nothing,
            "sudo" | "doas"
                if i == words.len()
                    && opts.value(&["-i", "-s", "--login", "--shell"]).is_some() =>
            {
                return Runs::Shell;
            }
            "env" => {
                if let Some(script) = opts.value(&["-S", "--split-string"]) {
                    return Runs::Script(format!("{script} {}", joined(&words[i..])));
                }
            }
            _ => {}
        }
    }
    Runs::Nothing
}

pub(super) fn joined(words: &[Word]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// Where a shell called with some arguments takes its commands from.
pub(super) enum Source<'a> {
    Script(&'a str),
    File,
    Stdin,
}

/// The source, and whether `-i` asks for a session.
pub(super) fn shell_source(args: &[Word]) -> (Source<'_>, bool) {
    let mut it = args.iter().map(|w| w.text.as_str());
    let (mut stdin, mut session) = (false, false);
    while let Some(text) = it.next() {
        match text {
            "--" if stdin || it.next().is_none() => break,
            "--" => return (Source::File, session),
            "--interactive" => session = true,
            "--rcfile" | "--init-file" => {
                it.next();
            }
            "-" => stdin = true,
            _ if text.starts_with("--") => {}
            _ if text.starts_with(['-', '+']) => {
                let flags = &text[1..];
                // `-euo pipefail`: the value of `-o` is the next word.
                if flags.ends_with(['o', 'O']) {
                    it.next();
                }
                if flags.contains('c') {
                    return (it.next().map_or(Source::File, Source::Script), session);
                }
                session |= text.starts_with('-') && flags.contains('i');
                stdin |= flags.contains('s');
            }
            _ if stdin => break,
            _ => return (Source::File, session),
        }
    }
    (Source::Stdin, session)
}

/// Whether the command hands its own stdin on: `cat` without a file, `tee`.
pub(super) fn passes_stdin(cmd: &Simple) -> bool {
    let Runs::Program(program, args) = runs(&cmd.words) else { return false };
    match basename(&program.text) {
        "cat" => args.iter().all(|a| a.text.starts_with('-')),
        "tee" => true,
        _ => false,
    }
}

pub(super) fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else { return false };
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `name=` right before a `(`.
fn is_array(word: &str) -> bool {
    word.ends_with('=') && is_assignment(word)
}

/// A number, one with a `sleep`-style unit, or a `0x` mask.
fn is_number(word: &str) -> bool {
    if let Some(mask) = word.strip_prefix("0x") {
        return !mask.is_empty() && mask.chars().all(|c| c.is_ascii_hexdigit());
    }
    let digits = word.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}

#[derive(Debug, Default)]
pub(super) struct Word {
    pub text: String,
    /// The commands of the substitutions in it.
    pub inner: Vec<Simple>,
}

#[derive(Debug, Default)]
pub(super) enum Stdin {
    #[default]
    Terminal,
    /// What the command before prints.
    Pipe,
    File,
    /// A heredoc or a here-string.
    Text(String),
}

#[derive(Debug, Default)]
pub(super) struct Simple {
    pub words: Vec<Word>,
    /// Redirect targets, kept for the substitutions in them.
    targets: Vec<Word>,
    pub stdin: Stdin,
}

impl Simple {
    /// The commands of its substitutions, a list for each word.
    pub(super) fn inner(&self) -> impl Iterator<Item = &[Self]> {
        self.words.iter().chain(&self.targets).map(|w| w.inner.as_slice())
    }
}

/// What the next word is.
#[derive(Default)]
enum Next {
    #[default]
    Word,
    /// The target of a redirect that leaves stdin alone.
    Target,
    Input,
    InputText,
}

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
    /// The command it is the stdin of.
    owner: Option<usize>,
}

struct Lexer<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
    parens: usize,
    /// Open `${`.
    braces: usize,
    /// The `parens` outside the `((` being read: `<<` is a shift in there.
    arithmetic: Option<usize>,
    /// Reading the patterns of a `case` arm.
    pattern: bool,
    commands: Vec<Simple>,
    current: Simple,
    word: Option<Word>,
    next: Next,
    heredocs: Vec<Heredoc>,
}

/// The simple commands of `script`, those of substitutions inside their words.
pub(super) fn parse(script: &str, depth: usize) -> Result<Vec<Simple>, Unparseable> {
    if depth > MAX_DEPTH {
        return Err(Unparseable);
    }
    let chars: Vec<char> = script.chars().collect();
    let mut lexer = Lexer::at(&chars, 0, depth);
    lexer.lex(None)?;
    Ok(lexer.commands)
}

impl<'a> Lexer<'a> {
    fn at(chars: &'a [char], pos: usize, depth: usize) -> Self {
        Self {
            chars,
            pos,
            depth,
            parens: 0,
            braces: 0,
            arithmetic: None,
            pattern: false,
            commands: Vec::new(),
            current: Simple::default(),
            word: None,
            next: Next::Word,
            heredocs: Vec::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    /// Consumes `c` if it comes next.
    fn eat(&mut self, c: char) -> bool {
        let found = self.peek() == Some(c);
        self.pos += usize::from(found);
        found
    }

    fn word(&mut self) -> &mut Word {
        self.word.get_or_insert_with(Word::default)
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        match std::mem::take(&mut self.next) {
            Next::Word => {
                self.current.words.push(word);
                if self.opens_case() {
                    self.end_command(Stdin::Terminal);
                    self.pattern = true;
                }
                return;
            }
            Next::Target => {}
            Next::Input => match word.text.as_str() {
                "/dev/tty" => self.current.stdin = Stdin::Terminal,
                "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0" => {}
                _ => self.current.stdin = Stdin::File,
            },
            Next::InputText => self.current.stdin = Stdin::Text(word.text.clone()),
        }
        self.current.targets.push(word);
    }

    fn end_command(&mut self, stdin_of_next: Stdin) {
        self.end_word();
        self.next = Next::Word;
        let next = Simple { stdin: stdin_of_next, ..Simple::default() };
        let done = std::mem::replace(&mut self.current, next);
        let heredoc = matches!(done.stdin, Stdin::Text(_));
        if heredoc || !done.words.is_empty() || !done.targets.is_empty() {
            self.commands.push(done);
        }
    }

    /// The words of the current command from its program on.
    fn command_words(&self) -> impl Iterator<Item = &str> {
        let words = self.current.words.iter().map(|w| w.text.as_str());
        words.skip_while(|w| KEYWORDS.contains(w))
    }

    fn opens_case(&self) -> bool {
        let mut words = self.command_words();
        words.next() == Some("case") && words.nth(1) == Some("in")
    }

    /// Between `[[` and `]]`, where operators start no command.
    fn in_test(&self) -> bool {
        let last = self.word.as_ref().or_else(|| self.current.words.last());
        self.command_words().next() == Some("[[") && last.is_none_or(|w| w.text != "]]")
    }

    fn at_esac(&self) -> bool {
        self.word.as_ref().is_some_and(|w| w.text == "esac")
    }

    /// Lex up to `close` (consumed) or the end of input.
    fn lex(&mut self, close: Option<char>) -> Result<(), Unparseable> {
        while let Some(c) = self.peek() {
            let arm = self.pattern && !self.at_esac();
            if Some(c) == close && (c != ')' || self.parens == 0 && !arm) {
                self.pos += 1;
                self.end_command(Stdin::Terminal);
                return Ok(());
            }
            if self.pattern && " \t\n()|;&".contains(c) {
                self.pattern_ends(c);
            } else {
                self.step(c)?;
            }
        }
        self.end_command(Stdin::Terminal);
        if close.is_some() { Err(Unparseable) } else { Ok(()) }
    }

    /// A pattern is no program: only the substitutions in it are kept.
    fn pattern_ends(&mut self, c: char) {
        if self.at_esac() {
            self.pattern = false;
            self.next = Next::Word;
            self.end_word();
            return;
        }
        self.pos += 1;
        self.next = Next::Target;
        self.end_word();
        self.next = Next::Word;
        match c {
            ')' => self.pattern = false,
            '\n' => self.read_heredocs(),
            _ => {}
        }
    }

    fn paren(&mut self, c: char) {
        if c == '(' {
            if self.peek() == Some('(') && self.arithmetic.is_none() {
                self.arithmetic = Some(self.parens);
            }
            self.parens += 1;
        } else {
            self.parens = self.parens.saturating_sub(1);
            self.arithmetic = self.arithmetic.filter(|&outside| outside < self.parens);
        }
    }

    fn step(&mut self, c: char) -> Result<(), Unparseable> {
        match (c, self.peek_at(1)) {
            (' ' | '\t', _) => {
                self.pos += 1;
                self.end_word();
            }
            ('\n', _) => {
                self.pos += 1;
                self.end_word();
                // A line may end after `|`.
                if !(self.current.words.is_empty() && matches!(self.current.stdin, Stdin::Pipe)) {
                    self.end_command(Stdin::Terminal);
                }
                self.read_heredocs();
            }
            ('&', Some('>')) => {
                self.pos += 1;
                self.output_redirect();
            }
            ('(', _) if self.word.as_ref().is_some_and(|w| is_array(&w.text)) => {
                self.pos += 1;
                self.array()?;
            }
            ('(' | ')' | '&' | '|', _) if self.in_test() => {
                self.pos += 1;
                if matches!(c, '(' | ')') {
                    self.paren(c);
                }
                self.word().text.push(c);
            }
            ('<' | '>', next) if next != Some('(') && self.in_test() => {
                self.pos += 1;
                self.word().text.push(c);
            }
            ('<', Some('<')) if self.arithmetic.is_some() => {
                self.pos += 2;
                self.word().text.push_str("<<");
            }
            (';', Some(';' | '&')) if self.arithmetic.is_none() => {
                self.pos += 2;
                self.eat('&');
                self.end_command(Stdin::Terminal);
                self.pattern = true;
            }
            (';' | '(' | ')' | '&', _) => {
                self.pos += 1;
                if matches!(c, '(' | ')') {
                    self.paren(c);
                }
                self.end_command(Stdin::Terminal);
            }
            ('|', _) => {
                self.pos += 1;
                let or = self.eat('|');
                if !or {
                    self.eat('&');
                }
                self.end_command(if or { Stdin::Terminal } else { Stdin::Pipe });
            }
            ('$' | '<' | '>', Some('(')) => {
                self.pos += 2;
                self.substitution(')')?;
            }
            ('$', Some('{')) if self.expands() => self.expansion(false)?,
            ('<', _) => self.input_redirect()?,
            ('>', _) => self.output_redirect(),
            ('#', _) if self.word.is_none() => {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.pos += 1;
                }
            }
            ('$', Some('\'')) => {
                self.pos += 1;
                self.single_quoted(true)?;
            }
            ('$', Some('"')) => {
                self.pos += 1;
                self.double_quoted()?;
            }
            ('\'', _) => self.single_quoted(false)?,
            ('"', _) => self.double_quoted()?,
            ('\\', _) => self.escaped(),
            ('`', _) => {
                self.pos += 1;
                self.substitution('`')?;
            }
            _ => {
                self.pos += 1;
                self.word().text.push(c);
            }
        }
        Ok(())
    }

    /// Whether the redirect here is of `default`: a number right before it is
    /// its file descriptor, not a word.
    fn redirects(&mut self, default: &str) -> bool {
        let digits = |w: &mut Word| {
            !w.text.is_empty() && w.inner.is_empty() && w.text.bytes().all(|b| b.is_ascii_digit())
        };
        let fd = self.word.take_if(digits);
        self.end_word();
        fd.is_none_or(|w| w.text == default)
    }

    /// The descriptor after `<&` or `>&`.
    fn duplicated(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '-') {
            self.pos += 1;
        }
        self.chars[start..self.pos].iter().collect()
    }

    fn output_redirect(&mut self) {
        self.redirects("1");
        self.pos += 1;
        while self.eat('>') || self.eat('|') {}
        if !self.eat('&') || self.duplicated().is_empty() {
            self.next = Next::Target;
        }
    }

    fn input_redirect(&mut self) -> Result<(), Unparseable> {
        let stdin = self.redirects("0");
        self.pos += 1;
        self.next = if stdin { Next::Input } else { Next::Target };
        if self.eat('<') {
            if self.eat('<') {
                self.next = if stdin { Next::InputText } else { Next::Target };
                return Ok(());
            }
            self.next = Next::Word;
            return self.heredoc(stdin);
        }
        if self.eat('&') {
            let from = self.duplicated();
            if !from.is_empty() {
                self.next = Next::Word;
                if stdin && from != "0" {
                    self.current.stdin = Stdin::File;
                }
            }
        } else {
            self.eat('>');
        }
        Ok(())
    }

    fn heredoc(&mut self, stdin: bool) -> Result<(), Unparseable> {
        let strip_tabs = self.eat('-');
        while self.eat(' ') || self.eat('\t') {}
        let start = self.pos;
        let mut delimiter = String::new();
        while let Some(c) = self.peek() {
            if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
                break;
            }
            self.pos += 1;
            if !matches!(c, '\'' | '"' | '\\') {
                delimiter.push(c);
            }
        }
        if self.pos == start {
            return Err(Unparseable);
        }
        if stdin {
            self.current.stdin = Stdin::Text(String::new());
        }
        let owner = stdin.then_some(self.commands.len());
        self.heredocs.push(Heredoc { delimiter, strip_tabs, owner });
        Ok(())
    }

    fn read_heredocs(&mut self) {
        for doc in std::mem::take(&mut self.heredocs) {
            let mut body = String::new();
            while self.pos < self.chars.len() {
                let rest = &self.chars[self.pos..];
                let length = rest.iter().position(|&c| c == '\n').unwrap_or(rest.len());
                let line: String = rest[..length].iter().collect();
                self.pos = (self.pos + length + 1).min(self.chars.len());
                let line = if doc.strip_tabs { line.trim_start_matches('\t') } else { &line };
                if line == doc.delimiter {
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            if let Some(owner) = doc.owner.and_then(|i| self.commands.get_mut(i)) {
                owner.stdin = Stdin::Text(body);
            }
        }
    }

    fn escaped(&mut self) {
        self.pos += 1;
        if let Some(c) = self.peek() {
            self.pos += 1;
            if c != '\n' {
                self.word().text.push(c);
            }
        }
    }

    /// `'…'`, or `$'…'` with its escapes.
    fn single_quoted(&mut self, escapes: bool) -> Result<(), Unparseable> {
        self.pos += 1;
        self.word();
        while let Some(mut c) = self.peek() {
            self.pos += 1;
            if c == '\'' {
                return Ok(());
            }
            if escapes && c == '\\' {
                c = match self.peek().ok_or(Unparseable)? {
                    'n' => '\n',
                    't' => '\t',
                    c => c,
                };
                self.pos += 1;
            }
            self.word().text.push(c);
        }
        Err(Unparseable)
    }

    fn double_quoted(&mut self) -> Result<(), Unparseable> {
        self.pos += 1;
        self.word();
        while let Some(c) = self.peek() {
            self.pos += 1;
            match (c, self.peek()) {
                ('"', _) => return Ok(()),
                ('\\', Some(next)) => {
                    self.pos += 1;
                    if !matches!(next, '"' | '\\' | '$' | '`' | '\n') {
                        self.word().text.push('\\');
                    }
                    if next != '\n' {
                        self.word().text.push(next);
                    }
                }
                ('$', Some('(')) => {
                    self.pos += 1;
                    self.substitution(')')?;
                }
                ('$', Some('{')) => {
                    self.pos -= 1;
                    if self.expands() {
                        self.expansion(true)?;
                    } else {
                        self.pos += 1;
                        self.word().text.push(c);
                    }
                }
                ('`', _) => self.substitution('`')?,
                _ => self.word().text.push(c),
            }
        }
        Err(Unparseable)
    }

    /// Whether the `${` here holds a parameter, not the commands of `${ …; }`.
    fn expands(&self) -> bool {
        !self.peek_at(2).is_some_and(|c| c.is_whitespace() || c == '|')
    }

    /// `${…}`, where only quotes and substitutions mean something.
    fn expansion(&mut self, quoted: bool) -> Result<(), Unparseable> {
        if self.braces >= MAX_DEPTH {
            return Err(Unparseable);
        }
        self.braces += 1;
        self.pos += 2;
        self.word().text.push_str("${");
        while let Some(c) = self.peek() {
            match (c, self.peek_at(1)) {
                ('}', _) => {
                    self.pos += 1;
                    self.word().text.push('}');
                    self.braces -= 1;
                    return Ok(());
                }
                ('$', Some('{')) => self.expansion(quoted)?,
                ('$', Some('(')) => {
                    self.pos += 2;
                    self.substitution(')')?;
                }
                ('`', _) => {
                    self.pos += 1;
                    self.substitution('`')?;
                }
                ('"', _) => self.double_quoted()?,
                ('\'', _) if !quoted => self.single_quoted(false)?,
                ('\\', _) => self.escaped(),
                _ => {
                    self.pos += 1;
                    self.word().text.push(c);
                }
            }
        }
        Err(Unparseable)
    }

    /// The elements of `name=(…)`, of which only the substitutions are kept.
    fn array(&mut self) -> Result<(), Unparseable> {
        let elements = self.nested(')', None)?;
        let words = elements.into_iter().flat_map(|c| c.words.into_iter().chain(c.targets));
        self.word().inner.extend(words.flat_map(|w| w.inner));
        Ok(())
    }

    fn substitution(&mut self, close: char) -> Result<(), Unparseable> {
        // `$((` reads a sum.
        let sum = close == ')' && self.chars[self.pos - 2] == '$' && self.peek() == Some('(');
        let mut commands = self.nested(close, sum.then_some(0))?;
        self.word().inner.append(&mut commands);
        Ok(())
    }

    fn nested(
        &mut self,
        close: char,
        arithmetic: Option<usize>,
    ) -> Result<Vec<Simple>, Unparseable> {
        if self.depth >= MAX_DEPTH {
            return Err(Unparseable);
        }
        let mut inner = Self { arithmetic, ..Self::at(self.chars, self.pos, self.depth + 1) };
        inner.lex(Some(close))?;
        self.pos = inner.pos;
        Ok(inner.commands)
    }
}

#[cfg(test)]
mod every_case;
