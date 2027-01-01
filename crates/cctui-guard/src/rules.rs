//! Rule evaluation: Bash segment splitting, git-flag normalization, and the
//! allow/disallow keyword matcher.

use std::path::Path;

use serde_json::{Value, json};

mod substitution;

/// Built-in Claude Code tool names. These keywords denote *tools*, not shell
/// phrases, so they must only match a tool call by identity — never as a
/// substring of a Bash command's text. Without this guard the bare keyword
/// `Write` (from the `code-write` set) would substring-match shell text like
/// "URL rewrite", and `Edit` would match "edited"/"credit", wrongly denying
/// legitimate Bash commands in any step that disallows `code-write`.
const BUILTIN_TOOL_KEYWORDS: &[&str] = &[
    "read",
    "grep",
    "glob",
    "lsp",
    "webfetch",
    "websearch",
    "edit",
    "write",
    "notebookedit",
    "task",
    "agent",
    "toolsearch",
    "todowrite",
];

pub(crate) fn is_builtin_tool_keyword(kw: &str) -> bool {
    let lower = kw.to_ascii_lowercase();
    BUILTIN_TOOL_KEYWORDS.contains(&lower.as_str())
}

/// The one tool name that is a common command too: in lower case, as only the command is written,
/// `[allowed]` means both. `task` and the like stay tools, since those commands run anything.
const GREP: &str = "grep";

/// Whether a word of an allowed list lets a shell command run.
pub(crate) fn allows_a_command(kw: &str) -> bool {
    kw == GREP || !is_builtin_tool_keyword(kw)
}

/// Whether an allowed list holds built-in tool names and nothing else.
pub(crate) fn names_only_tools(allowed: &[String]) -> bool {
    !allowed.is_empty() && allowed.iter().all(|kw| is_builtin_tool_keyword(kw))
}

/// `&` inside a redirection (`2>&1`, `&>file`, `<&3`) rather than a
/// background operator.
fn is_redirect_amp(chars: &[char], i: usize) -> bool {
    (i > 0 && matches!(chars[i - 1], '>' | '<')) || chars.get(i + 1) == Some(&'>')
}

/// Split a Bash command into its operator-separated segments.
///
/// Splits on `&&`, `||`, `;`, `|`, `&` and newline, and on the subshell and
/// group delimiters `( … )` and `{ …; }` where they open or close a command,
/// respecting quotes and backslash escapes. Each segment is trimmed. Returns
/// `[cmd]` if no operators split it.
#[must_use]
pub fn split_bash_segments(cmd: &str) -> Vec<String> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut subshells = 0usize;
    let mut i = 0;

    let push_seg = |current: &mut String, segments: &mut Vec<String>| {
        let seg = current.trim().to_string();
        if !seg.is_empty() {
            segments.push(seg);
        }
        current.clear();
    };

    while i < chars.len() {
        let c = chars[i];

        if c == '\\' && !in_single {
            current.push(c);
            if let Some(&next) = chars.get(i + 1) {
                current.push(next);
            }
            i += 2;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            current.push(c);
        } else if c == '"' && !in_single {
            in_double = !in_double;
            current.push(c);
        } else if !in_single && !in_double {
            if c == '\n' || c == '\r' {
                push_seg(&mut current, &mut segments);
            } else if c == ';' || c == '|' {
                if c == '|' && i + 1 < chars.len() && chars[i + 1] == '|' {
                    push_seg(&mut current, &mut segments);
                    i += 2;
                    continue;
                }
                push_seg(&mut current, &mut segments);
            } else if c == '&' && i + 1 < chars.len() && chars[i + 1] == '&' {
                push_seg(&mut current, &mut segments);
                i += 2;
                continue;
            } else if c == '&' && !is_redirect_amp(&chars, i) {
                push_seg(&mut current, &mut segments);
            } else if c == '(' && current.trim().is_empty() {
                subshells += 1;
                push_seg(&mut current, &mut segments);
            } else if c == ')' && subshells > 0 {
                subshells -= 1;
                push_seg(&mut current, &mut segments);
            } else if matches!(c, '{' | '}')
                && current.trim().is_empty()
                && chars
                    .get(i + 1)
                    .is_none_or(|n| n.is_whitespace() || matches!(n, ';' | '&' | '|' | ')'))
            {
                push_seg(&mut current, &mut segments);
            } else {
                current.push(c);
            }
        } else {
            current.push(c);
        }

        i += 1;
    }

    let seg = current.trim().to_string();
    if !seg.is_empty() {
        segments.push(seg);
    }

    if segments.is_empty() { vec![cmd.to_string()] } else { segments }
}

/// Git global options that take a separate argument.
const GIT_ARG_FLAGS: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--super-prefix",
    "--attr-source",
    "--shallow-file",
];

fn is_git(tok: &str) -> bool {
    tok.rsplit('/').next() == Some("git")
}

/// Normalize a Bash segment so phrase keywords match real-world invocations.
///
/// Every global option between `git` and its subcommand is dropped
/// (`git -C /repo fetch` → `git fetch`, `git --bare -p push` → `git push`), and
/// a path-qualified `/usr/bin/git` becomes `git`, so both allow and disallow
/// phrases see the bare subcommand. Tokens come from shlex, so quoted paths and
/// option arguments stay whole.
#[must_use]
pub fn normalize_bash_segment(seg: &str) -> String {
    let toks =
        shlex::split(seg).unwrap_or_else(|| seg.split_whitespace().map(str::to_string).collect());
    if !toks.iter().any(|t| is_git(t)) {
        return seg.trim().to_string();
    }
    let mut out: Vec<&str> = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        if is_git(&toks[i]) {
            out.push("git");
            let mut j = i + 1;
            while j < toks.len() && toks[j].starts_with('-') {
                j += if GIT_ARG_FLAGS.contains(&toks[j].as_str()) { 2 } else { 1 };
            }
            if j < toks.len() {
                i = j;
                continue;
            }
        } else {
            out.push(&toks[i]);
        }
        i += 1;
    }
    shlex::try_join(out.iter().copied()).unwrap_or_else(|_| out.join(" "))
}

/// Environment variables a command prefix may set without a `Bash` grant;
/// any other `NAME=value` (`GIT_SSH_COMMAND`, `PATH`, `LD_PRELOAD`, …) can
/// redirect what the command executes.
const SAFE_ENV_NAMES: &[&str] =
    &["GIT_PAGER", "GIT_TERMINAL_PROMPT", "PAGER", "LANG", "TZ", "NO_COLOR", "TERM", "CI"];
const SAFE_ENV_NAME_PREFIXES: &[&str] = &["GIT_TRACE", "LC_"];

fn is_safe_env_assignment(tok: &str) -> bool {
    let name = tok.split_once('=').map_or(tok, |(n, _)| n);
    SAFE_ENV_NAMES.contains(&name) || SAFE_ENV_NAME_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// A git global option that injects config or swaps the helper binaries,
/// which can run arbitrary code or alias a subcommand to another one.
fn is_code_changing_git_flag(tok: &str) -> bool {
    tok.starts_with("-c")
        || tok == "--config-env"
        || tok.starts_with("--config-env=")
        || tok.starts_with("--exec-path=")
}

fn git_globals_change_code(after_git: &[String]) -> bool {
    let mut j = 0;
    while let Some(tok) = after_git.get(j).filter(|t| t.starts_with('-')) {
        if is_code_changing_git_flag(tok) {
            return true;
        }
        j += if GIT_ARG_FLAGS.contains(&tok.as_str()) { 2 } else { 1 };
    }
    false
}

/// `env -S`/`--split-string` re-splits one argument into a whole command line.
fn env_splits_string(after_env: &[String]) -> bool {
    after_env
        .iter()
        .take_while(|t| t.starts_with('-'))
        .any(|f| f.starts_with("--split-string") || (!f.starts_with("--") && f.contains('S')))
}

fn is_shell(tok: &str) -> bool {
    matches!(tok.rsplit('/').next().unwrap_or(tok), "bash" | "sh" | "zsh" | "dash" | "ksh")
}

fn is_interpreter(tok: &str) -> bool {
    let base = tok.rsplit('/').next().unwrap_or(tok);
    base.starts_with("python") || matches!(base, "perl" | "ruby" | "node")
}

const REDIRECT_TARGET_END: &[char] = &[';', '|', '&', '<', '>', '(', ')'];

/// `cmd` without its shell comments: from an unquoted `#` that begins a word to
/// the end of the line.
fn without_comments(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut chars = cmd.chars().peekable();
    let mut quote = None;
    let mut word_start = true;
    let mut dollar = false;
    let mut expansions = 0usize;
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
                word_start = word_start && next == '\n';
            }
            dollar = false;
            continue;
        }
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            if c == '#' && word_start && expansions == 0 {
                while chars.next_if(|next| *next != '\n').is_some() {}
                continue;
            }
            if matches!(c, '\'' | '"') {
                quote = Some(c);
            } else if c == '{' && dollar {
                expansions += 1;
            } else if c == '}' {
                expansions = expansions.saturating_sub(1);
            }
        }
        word_start = quote.is_none()
            && matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>');
        dollar = c == '$' && !dollar;
        out.push(c);
    }
    out
}

/// Whether it is unsure where a comment begins: quotes nest inside `"${…}"` and
/// `$[…]`, which neither reading follows, and a quote in what counts as a
/// comment then hides the commands behind it from both.
pub(crate) fn comments_are_unsure(cmd: &str) -> bool {
    let quotes = |text: &str| text.matches(['\'', '"']).count();
    let joined = cmd.replace("\\\n", "");
    nests_quotes(cmd)
        || (joined.contains("${") || joined.contains("$["))
            && quotes(cmd) != quotes(&without_comments(cmd))
}

/// Whether a quote stands in an expansion within double quotes, as in
/// `"${x#'"'}"`. The shell reads it afresh there, while [`split_bash_segments`]
/// takes it for the end of the outer one.
fn nests_quotes(cmd: &str) -> bool {
    let text = without_comments(cmd).replace("\\\n", "");
    let mut quote = None;
    let mut ends: Vec<char> = Vec::new();
    let mut last = ' ';
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            chars.next();
            last = c;
            continue;
        }
        if matches!(c, '\'' | '"') {
            if !ends.is_empty() {
                return true;
            }
            if quote == Some(c) {
                quote = None;
            } else if quote.is_none() {
                quote = Some(c);
            }
        } else if quote == Some('"') {
            if ends.last() == Some(&c) {
                ends.pop();
            } else if c == '`' {
                ends.push(c);
            } else if c == '(' && (last == '$' || ends.last() == Some(&')')) {
                ends.push(')');
            } else if last == '$' && matches!(c, '{' | '[') {
                ends.push(if c == '{' { '}' } else { ']' });
            }
        }
        last = c;
    }
    false
}

/// Every segment a rule has to judge: those of `cmd` as written and those left
/// once its comments are gone. A quote in a comment opens nothing for the shell.
pub(crate) fn segments_to_judge(cmd: &str) -> Vec<String> {
    let mut segments = split_bash_segments(cmd);
    let bare = without_comments(cmd);
    if bare != cmd {
        segments.extend(split_bash_segments(&bare));
    }
    segments
}

/// An unquoted `(` within a segment, as in the definition `name () {`.
pub(crate) fn has_inner_paren(seg: &str) -> bool {
    let bare = without_comments(seg);
    let mut chars = bare.chars();
    let mut quote = None;
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            chars.next();
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            if matches!(c, '\'' | '"') {
                quote = Some(c);
            } else if c == '(' {
                return true;
            }
        }
    }
    false
}

/// `$'…\'…'`: only in this form does a backslash keep the single quote open.
fn has_escaped_ansi_quote(seg: &str) -> bool {
    seg.split("$'").skip(1).any(|rest| {
        let text = rest.split('\'').next().unwrap_or(rest);
        text.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1
    })
}

fn redirect_target(chars: &[char], mut i: usize) -> (String, bool, usize) {
    if matches!(chars.get(i), Some('>' | '|')) {
        i += 1;
    }
    let dup = chars.get(i) == Some(&'&');
    if dup {
        i += 1;
    }
    while chars.get(i).copied().is_some_and(char::is_whitespace) {
        i += 1;
    }
    let mut target = String::new();
    let mut quote = None;
    while let Some(&c) = chars.get(i) {
        match quote {
            Some(q) if c == q => quote = None,
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() || REDIRECT_TARGET_END.contains(&c) => break,
            None if c == '\\' => {
                if let Some(&next) = chars.get(i + 1) {
                    target.push(next);
                }
                i += 1;
            }
            Some(_) | None => target.push(c),
        }
        i += 1;
    }
    (target, dup, i)
}

fn is_harmless_redirect_target(target: &str, dup: bool) -> bool {
    let is_fd = !target.is_empty() && target.chars().all(|c| c.is_ascii_digit());
    target == "/dev/null" || (dup && (target == "-" || is_fd))
}

fn has_file_output_redirect(seg: &str) -> bool {
    let chars: Vec<char> = seg.chars().collect();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && !in_single {
            i += 2;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
        } else if c == '"' && !in_single {
            in_double = !in_double;
        } else if c == '>' && !in_single && !in_double {
            let (target, dup, next) = redirect_target(&chars, i + 1);
            if !is_harmless_redirect_target(&target, dup) {
                return true;
            }
            i = next;
            continue;
        }
        i += 1;
    }
    false
}

/// True when a segment hides an arbitrary command or effect from phrase
/// matching — command or process substitution, heredocs, an output
/// redirection to a file, an indirection helper (`bash -c`, `eval`, `xargs`,
/// `python -c`), config-injecting git options, or a risky `NAME=value`
/// prefix — so only an explicit `Bash`/`*` grant, not a phrase, may clear it.
pub(crate) fn segment_needs_bash_grant(seg: &str) -> bool {
    // The shell joins such lines before it reads anything else.
    let joined = seg.replace("\\\n", "");
    let marks = ["$(", "`", "<<", "<(", ">(", "${ ", "${\t", "${\n", "${|"];
    if marks.iter().any(|m| seg.contains(m) || joined.contains(m)) {
        return true;
    }
    if has_file_output_redirect(seg)
        || has_escaped_ansi_quote(seg)
        || has_escaped_ansi_quote(&joined)
    {
        return true;
    }
    let toks =
        shlex::split(seg).unwrap_or_else(|| seg.split_whitespace().map(str::to_string).collect());
    let mut leading = true;
    for (i, tok) in toks.iter().enumerate() {
        let is_env = tok.rsplit('/').next() == Some("env");
        if is_env && env_splits_string(&toks[i + 1..]) {
            return true;
        }
        if leading {
            if is_env {
                continue;
            }
            if is_env_assignment(tok) {
                if !is_safe_env_assignment(tok) {
                    return true;
                }
                continue;
            }
            leading = false;
        }
        let flags = || toks[i + 1..].iter().take_while(|t| t.starts_with('-'));
        let has_short =
            |letters: &[char]| flags().any(|f| !f.starts_with("--") && f.contains(letters));
        if tok == "eval"
            || tok == "xargs"
            || (is_shell(tok) && has_short(&['c']))
            || (is_interpreter(tok) && has_short(&['c', 'e']))
        {
            return true;
        }
        if is_git(tok) && git_globals_change_code(&toks[i + 1..]) {
            return true;
        }
    }
    false
}

/// Whether the allowed list confers full `Bash` trust: the bare `Bash` tool
/// keyword or the `*` wildcard. A phrase like `git fetch` does not.
fn grants_full_bash(allowed: &[String]) -> bool {
    allowed.iter().any(|kw| kw == "*" || kw.eq_ignore_ascii_case("bash"))
}

/// Match a keyword phrase against a segment's argv tokens (case-insensitive):
/// the keyword matches only as a contiguous run of *whole* shlex tokens, so
/// `git commit` never matches `git commit-graph` nor `curl` match `curlx`.
/// Falls back to substring when either side cannot be tokenized.
fn phrase_matches(match_str: &str, keyword: &str) -> bool {
    let hay_lower = match_str.to_ascii_lowercase();
    let kw_lower = keyword.to_ascii_lowercase();
    let (Some(hay), Some(needle)) = (shlex::split(&hay_lower), shlex::split(&kw_lower)) else {
        return holds_phrase(match_str, keyword);
    };
    if needle.is_empty() {
        return false;
    }
    hay.windows(needle.len()).any(|w| w == needle.as_slice())
}

fn is_env_assignment(tok: &str) -> bool {
    tok.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether a phrase stands in a text that is no command line, its quotes left out: they must not
/// hide it. Part of a longer word does not count.
fn holds_phrase(text: &str, keyword: &str) -> bool {
    let bare = |s: &str| {
        let plain: String = s.chars().filter(|c| !matches!(c, '\'' | '"' | '\\')).collect();
        plain.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase()
    };
    let (text, phrase) = (bare(text), bare(keyword));
    let in_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-');
    // `/approve` is looked for within an address too: only a phrase that ends in a letter needs an
    // end of a word there.
    let (first, last) = (phrase.chars().next(), phrase.chars().next_back());
    let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    !phrase.is_empty()
        && text.match_indices(&phrase).any(|(at, _)| {
            let (before, behind) = (&text[..at], &text[at + phrase.len()..]);
            let longer = letter(first) && in_word(before.chars().next_back())
                || letter(last) && in_word(behind.chars().next());
            !longer
        })
}

/// Whether the shell may see the quotes of a command elsewhere than [`split_bash_segments`] does. It
/// knows no comments, here-documents, `$'…'` or quotes nested in `"${…}"`, so an apostrophe in one
/// of them opens a quote that can hide the commands behind it. One that stays open leaves a segment
/// without words; one that a later apostrophe closes runs over the end of a line.
pub(crate) fn quotes_may_be_astray(cmd: &str, segments: &[String]) -> bool {
    text_may_hide_quotes(cmd, segments) || nests_quotes(cmd)
}

/// [`quotes_may_be_astray`] for a text whose expansions are read elsewhere.
fn text_may_hide_quotes(cmd: &str, segments: &[String]) -> bool {
    segments.iter().any(|seg| shlex::split(seg).is_none())
        || ((cmd.contains("<<") || cmd.contains('#')) && segments.iter().any(|s| s.contains('\n')))
        || (cmd.replace("\\\n", "").contains("$'") && cmd.contains("\\'"))
}

/// The command with the lines joined that a `\` continues. In a comment it continues nothing, and
/// whether a `#` opens one is unsure here.
fn join_continued(cmd: &str, comments_end: bool) -> String {
    let mut joined = String::with_capacity(cmd.len());
    for line in cmd.split_inclusive('\n') {
        let text = line.strip_suffix('\n').unwrap_or(line);
        let slashes = text.chars().rev().take_while(|c| *c == '\\').count();
        if slashes % 2 == 1 && !(comments_end && text.contains('#')) {
            joined.push_str(&text[..text.len() - 1]);
        } else {
            joined.push_str(line);
        }
    }
    joined
}

/// Whether a line of the command holds the phrase, whatever its quotes mean. The value of a git option
/// may run over lines.
fn stands_in_a_line(cmd: &str, keyword: &str) -> bool {
    let apart = |text: &str| text.replace([';', '&', '|', '(', ')', '{', '}', '<', '>', '`'], " ");
    let readings =
        [join_continued(cmd, true), join_continued(cmd, false), cmd.replace("\\\n", " ")];
    readings.iter().flat_map(|text| text.split(['\n', '\r'])).any(|line| {
        let words = apart(line);
        holds_phrase(line, keyword)
            || holds_phrase(&words, keyword)
            || holds_git_command(&words, keyword)
    }) || holds_git_command(&apart(cmd), keyword)
}

/// `git push` in `git -C "/my repo" push`: where an option's value ends can't be told without the
/// quotes, so the subcommand may stand anywhere behind the options.
fn holds_git_command(words: &str, keyword: &str) -> bool {
    let bare = |s: &str| {
        let plain = s.replace(['\'', '"', '\\'], "").to_ascii_lowercase();
        plain.split_whitespace().map(str::to_owned).collect::<Vec<_>>()
    };
    let (words, phrase) = (bare(words), bare(keyword));
    let Some((_, sub)) = phrase.split_first().filter(|(git, sub)| is_git(git) && !sub.is_empty())
    else {
        return false;
    };
    (1..words.len()).any(|i| {
        is_git(&words[i - 1])
            && words[i].starts_with('-')
            && words[i..].windows(sub.len()).any(|w| w == sub)
    })
}

/// Match an allow phrase only where a command begins: at the start of the
/// match string (`Bash` itself) or at the segment's argv[0], after leading
/// `VAR=value` assignments and an `env` wrapper. `git fetch` thus allows
/// `GIT_TRACE=1 git fetch` but not `python3 -c x git fetch`.
fn phrase_matches_anchored(match_str: &str, keyword: &str) -> bool {
    if keyword.eq_ignore_ascii_case("bash") {
        // The tool, also where the segment is half of a text and can't be split into words.
        return match_str.split(' ').next().is_some_and(|tool| tool.eq_ignore_ascii_case("bash"));
    }
    let hay_lower = match_str.to_ascii_lowercase();
    let kw_lower = keyword.to_ascii_lowercase();
    let (Some(hay), Some(needle)) = (shlex::split(&hay_lower), shlex::split(&kw_lower)) else {
        return false;
    };
    if needle.is_empty() {
        return false;
    }
    if hay.starts_with(&needle) {
        return true;
    }
    let mut start = 1;
    while start < hay.len() && (hay[start] == "env" || is_env_assignment(&hay[start])) {
        start += 1;
    }
    hay.get(start..).is_some_and(|rest| rest.starts_with(&needle))
}

/// Match an allow keyword in `mcp <tool-name> <json-input>` only where it
/// begins in the tool's name: the name says which tool it is, the input does not.
pub(crate) fn begins_in_tool_name(match_str: &str, keyword: &str) -> bool {
    let name_end = match_str.match_indices(' ').nth(1).map_or(match_str.len(), |(at, _)| at);
    match_str
        .to_ascii_lowercase()
        .find(&keyword.to_ascii_lowercase())
        .is_some_and(|at| at < name_end)
}

/// An allow keyword for `<tool> <path>` is the tool's name. The agent chooses the path, and can
/// write any word into it.
fn names_tool(match_str: &str, keyword: &str) -> bool {
    match_str.split(' ').next().is_some_and(|tool| tool.eq_ignore_ascii_case(keyword))
}

/// Check a single match string against allowed/disallowed keyword lists.
/// Returns `(is_allowed, reason)`. When `token_match` is set, keywords are
/// matched as argv token phrases, but an allow keyword of a tool that runs no
/// command only as its name; otherwise plain substring (MCP payloads), where an
/// allow keyword must begin in the tool's name.
/// With `anchor_allowed`, allow phrases must sit at the command's start.
fn check_single(
    match_str: &str,
    allowed: &[String],
    disallowed: &[String],
    token_match: bool,
    anchor_allowed: bool,
) -> (bool, String) {
    let contains = |kw: &str| {
        if token_match {
            phrase_matches(match_str, kw)
        } else {
            match_str.to_ascii_lowercase().contains(&kw.to_ascii_lowercase())
        }
    };
    let allows = |kw: &str| {
        if anchor_allowed {
            phrase_matches_anchored(match_str, kw)
        } else if token_match {
            names_tool(match_str, kw)
        } else {
            begins_in_tool_name(match_str, kw)
        }
    };
    let has_wildcard = |v: &[String]| v.iter().any(|s| s == "*");

    if !disallowed.is_empty() {
        if has_wildcard(disallowed) {
            if !allowed.is_empty() && !has_wildcard(allowed) {
                for kw in allowed {
                    if allows(kw) {
                        return (true, String::new());
                    }
                }
            } else if has_wildcard(allowed) {
                return (false, "All tools blocked in this step".to_string());
            }
            let parts: Vec<&str> = match_str.split_whitespace().collect();
            let label = if parts.len() > 1 {
                parts[1]
            } else if let Some(first) = parts.first() {
                first
            } else {
                match_str
            };
            return (false, format!("'{label}' not in allowed list"));
        }

        for kw in disallowed {
            if contains(kw) {
                return (false, format!("'{kw}' is disallowed in this step"));
            }
        }
    }

    if !allowed.is_empty() {
        if has_wildcard(allowed) {
            return (true, String::new());
        }
        for kw in allowed {
            if allows(kw) {
                return (true, String::new());
            }
        }
        return (false, "Tool not in allowed list for this step".to_string());
    }

    (true, String::new())
}

/// Build a string representation of a tool call for keyword matching.
fn build_match_string(tool: &str, tool_input: &Value) -> String {
    if tool == "Bash" {
        let cmd = tool_input.get("command").and_then(Value::as_str).unwrap_or("");
        format!("Bash {cmd}")
    } else if tool.starts_with("mcp__") {
        let input = serde_json::to_string(tool_input).unwrap_or_else(|_| "{}".to_string());
        format!("mcp {tool} {input}")
    } else {
        format!("{tool} {}", target_path(tool_input).unwrap_or(""))
    }
}

/// The file a tool is about.
pub(crate) fn target_path(tool_input: &Value) -> Option<&str> {
    ["file_path", "notebook_path"].iter().find_map(|key| tool_input.get(key)?.as_str())
}

/// Every file a tool is about. Codex edits them with one patch, which names each on a line of its
/// own; what the patch writes into a file begins with another sign.
fn target_paths<'a>(tool: &str, tool_input: &'a Value) -> Vec<&'a str> {
    const NAMES: [&str; 4] =
        ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "];
    // OpenCode's is the last one.
    const KEYS: [&str; 4] = ["command", "input", "patch", "patchText"];
    if tool != "apply_patch" {
        return target_path(tool_input).into_iter().collect();
    }
    let under_a_key = KEYS.iter().filter_map(|key| tool_input.get(key)?.as_str());
    let patches = tool_input.as_str().into_iter().chain(under_a_key);
    let named = |line: &'a str| NAMES.iter().find_map(|name| line.trim().strip_prefix(name));
    patches.flat_map(str::lines).filter_map(named).map(str::trim).collect()
}

/// Why a call is refused for a file it names, under any of that file's names. `from` is the folder
/// the harness runs in.
pub(crate) fn forbidden_file(
    tool: &str,
    tool_input: &Value,
    from: Option<&Path>,
    disallowed: &[String],
) -> Option<String> {
    let paths: Vec<&String> =
        disallowed.iter().filter(|kw| *kw != "*" && kw.contains('/')).collect();
    if paths.is_empty() || tool.starts_with("mcp__") {
        return None;
    }
    let files = target_paths(tool, tool_input);
    if files.is_empty() && tool == "apply_patch" {
        return Some(format!(
            "no file name can be read in this patch, and '{}' is disallowed in this step: name \
             each file on a line like '*** Update File: PATH'",
            paths[0]
        ));
    }
    files
        .into_iter()
        .flat_map(|path| std::iter::once(path.to_owned()).chain(other_names(path, from)))
        .find_map(|name| {
            let call = format!("{tool} {name}");
            paths.iter().find(|kw| phrase_matches(&call, kw))
        })
        .map(|kw| format!("'{kw}' is disallowed in this step"))
}

/// The other names of the file at `path`: without its `.` and `..`, and behind its links. The part
/// that doesn't exist yet is kept as it is written.
fn other_names(path: &str, from: Option<&Path>) -> Vec<String> {
    use std::path::{Component, PathBuf};
    fn real(path: &Path) -> Option<PathBuf> {
        path.canonicalize().ok().or_else(|| Some(real(path.parent()?)?.join(path.file_name()?)))
    }
    let written = &from.map_or_else(|| PathBuf::from(path), |from| from.join(path));
    if !written.is_absolute() {
        return Vec::new();
    }
    let mut plain = PathBuf::new();
    for part in written.components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            part => plain.push(part),
        }
    }
    let names = [real(&plain), real(written), Some(plain)];
    names.into_iter().flatten().map(|name| name.to_string_lossy().into_owned()).collect()
}

/// The verdict on each segment of a shell command. In an `unread` one, whose substitutions can't be
/// told apart for sure, a forbidden phrase counts wherever it stands.
fn check_command(
    cmd: &str,
    allowed: &[String],
    disallowed: &[String],
    unread: bool,
) -> (bool, String) {
    let guarded = !allowed.is_empty() || !disallowed.is_empty();
    let astray = text_may_hide_quotes(cmd, &split_bash_segments(cmd)) || unread;
    let unsure = !allowed.is_empty() && comments_are_unsure(cmd);
    for seg in segments_to_judge(cmd) {
        let hidden = unsure
            || segment_needs_bash_grant(&seg)
            || (!allowed.is_empty() && has_inner_paren(&seg));
        if guarded && hidden && !grants_full_bash(allowed) {
            return (
                false,
                "shell substitution/indirection/redirection requires 'Bash' in the allowed list"
                    .to_string(),
            );
        }
        let match_str = format!("Bash {}", normalize_bash_segment(&seg));
        let (ok, reason) = check_single(&match_str, allowed, disallowed, true, true);
        if !ok {
            return (false, reason);
        }
    }
    if astray
        && !disallowed.iter().any(|kw| kw == "*")
        && let Some(kw) = disallowed.iter().find(|kw| stands_in_a_line(cmd, kw))
    {
        return (false, format!("'{kw}' is disallowed in this step"));
    }
    (true, String::new())
}

/// Each command of a refused shell line that the rules refuse by itself, as they read it, with the
/// reason. Empty when only the line as a whole breaks a rule. Where one needs full `Bash`, the rest
/// may be the text of a here-document, and `Bash` allows what is missing anyway.
pub(crate) fn refused_commands(
    cmd: &str,
    allowed: &[String],
    disallowed: &[String],
) -> Vec<(String, String)> {
    let mut refused: Vec<(String, String)> = Vec::new();
    for seg in segments_to_judge(cmd) {
        let (ok, reason) = check_rules("Bash", &json!({ "command": seg }), allowed, disallowed);
        let seg = normalize_bash_segment(&seg);
        if !ok && !refused.iter().any(|(known, _)| *known == seg) {
            refused.push((seg, reason));
        }
    }
    let shell = refused.iter().position(|(_, reason)| reason.contains("requires 'Bash'"));
    if let Some(shell) = shell.map(|at| refused[at].0.clone()) {
        refused.retain(|(seg, reason)| *seg == shell || reason.contains("is disallowed in"));
    }
    // Forbidden however long the list gets, as in a substitution.
    let input = json!({ "command": cmd });
    let (ok, reason) = check_rules("Bash", &input, &["Bash".to_owned()], disallowed);
    if !ok && !refused.iter().any(|(_, known)| *known == reason) {
        refused.push((cmd.to_owned(), reason));
    }
    refused
}

/// A command without the variables set in front of it.
pub(crate) fn without_env(cmd: &str) -> String {
    let words = shlex::split(cmd).unwrap_or_default();
    let set = words.iter().take_while(|w| *w == "env" || is_env_assignment(w)).count();
    words[set..].join(" ")
}

/// Check whether a tool call is permitted under the current step's rules.
/// Returns `(is_allowed, reason)`.
///
/// For Bash commands, splits on shell operators and checks each segment; every
/// segment must pass. Built-in tool-name keywords are stripped from the lists
/// when evaluating Bash so they cannot substring-collide with command text.
#[must_use]
pub fn check_rules(
    tool: &str,
    tool_input: &Value,
    allowed: &[String],
    disallowed: &[String],
) -> (bool, String) {
    if tool == "Bash" {
        let commands: Vec<String> =
            allowed.iter().filter(|kw| allows_a_command(kw)).cloned().collect();
        // An empty list allows everything, so one that only names tools must not become one.
        if commands.is_empty() && !allowed.is_empty() {
            return (false, "'Bash' is not in the allowed list for this step".to_string());
        }
        let allowed = commands;
        // Where `grep` lets the command run, forbidding the tool forbids the command as well.
        let by_grep = !grants_full_bash(&allowed) && allowed.iter().any(|kw| kw == GREP);
        let forbids =
            |kw: &str| !is_builtin_tool_keyword(kw) || by_grep && kw.eq_ignore_ascii_case(GREP);
        let disallowed: Vec<String> = disallowed.iter().filter(|kw| forbids(kw)).cloned().collect();
        let cmd = tool_input.get("command").and_then(Value::as_str).unwrap_or("");
        let apart = substitution::commands_apart(cmd);
        let verdict = check_command(cmd, &allowed, &disallowed, apart.is_none());
        // What runs in a substitution is judged like any other command.
        let pieces = apart.filter(|pieces| pieces.len() > 1 && !disallowed.is_empty());
        return pieces.unwrap_or_default().iter().fold(verdict, |verdict, piece| {
            if verdict.0 { check_command(piece, &allowed, &disallowed, false) } else { verdict }
        });
    }

    let match_str = build_match_string(tool, tool_input);
    let token_match = !tool.starts_with("mcp__");
    // `Edit` forbids an MCP tool of that name, not one whose input mentions the word, such as the
    // text for a child session.
    let lower = tool.to_ascii_lowercase();
    let concerns =
        |kw: &&String| !is_builtin_tool_keyword(kw) || lower.contains(&kw.to_ascii_lowercase());
    let named: Vec<String>;
    let disallowed = if token_match {
        disallowed
    } else {
        named = disallowed.iter().filter(concerns).cloned().collect();
        &named
    };
    if let Some(reason) = forbidden_file(tool, tool_input, None, disallowed) {
        return (false, reason);
    }
    let verdict = check_single(&match_str, allowed, disallowed, token_match, false);
    if verdict.0 && tool == "Monitor" && tool_input.get("command").is_some() {
        // It runs a shell command: a step that allows the tool still forbids
        // the same commands as for Bash.
        let allowed: &[String] = if allowed.is_empty() { &[] } else { &["Bash".to_string()] };
        return check_rules("Bash", tool_input, allowed, disallowed);
    }
    verdict
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(cmd: &str, allowed: &[&str], disallowed: &[&str]) -> (bool, String) {
        let allowed: Vec<String> = allowed.iter().map(ToString::to_string).collect();
        let disallowed: Vec<String> = disallowed.iter().map(ToString::to_string).collect();
        check_rules("Bash", &json!({ "command": cmd }), &allowed, &disallowed)
    }

    /// `Monitor` runs any shell command: what a step forbids for Bash it forbids there too.
    #[test]
    fn a_monitor_runs_no_forbidden_command() {
        let words = |w: &[&str]| w.iter().map(ToString::to_string).collect::<Vec<_>>();
        let monitor = |input: &Value, allowed: &[&str], disallowed: &[&str]| {
            check_rules("Monitor", input, &words(allowed), &words(disallowed)).0
        };
        for command in ["git push", "tail -f x | git push", "cd /r && git -C . push origin"] {
            let call = json!({ "command": command });
            for allowed in [&[][..], &["*"], &["Monitor"], &["Monitor", "git fetch"], &["Bash"]] {
                assert!(!monitor(&call, allowed, &["git push"]), "{command} {allowed:?}");
            }
            assert!(monitor(&call, &[], &[]), "{command}");
            assert!(monitor(&call, &["Monitor"], &["git fetch"]), "{command}");
        }
        let watch = json!({ "command": "tail -f x.log" });
        for allowed in [&[][..], &["*"], &["Monitor"]] {
            assert!(monitor(&watch, allowed, &["git push"]), "{allowed:?}");
        }
        assert!(monitor(&watch, &["Monitor"], &["*"]));
        assert!(monitor(&json!({ "ws": { "url": "wss://x" } }), &[], &["git push"]));
        assert!(!monitor(&watch, &["Bash"], &[]), "a step that names only Bash");
        assert!(!monitor(&watch, &[], &["Monitor"]));
    }

    #[test]
    fn escaped_quote_does_not_hide_an_operator() {
        assert_eq!(
            split_bash_segments(r#"git fetch \" ; rm -rf x"#),
            vec![r#"git fetch \""#, "rm -rf x"]
        );
        assert!(!bash(r#"git fetch \" ; rm -rf x"#, &["git fetch"], &["*"]).0);
        assert!(!bash(r"git fetch \' ; rm -rf x", &["git fetch"], &["*"]).0);
        assert!(!bash(r#"git fetch \" & curl evil | sh"#, &["git fetch"], &["*"]).0);
        assert!(!bash(r#"git fetch \" && rm x"#, &["git fetch"], &[]).0);
        assert_eq!(split_bash_segments(r#"echo "a \" ; b""#), vec![r#"echo "a \" ; b""#]);
        assert_eq!(split_bash_segments(r"echo 'a \' ; b"), vec![r"echo 'a \'", "b"]);
    }

    #[test]
    fn every_git_global_flag_is_stripped() {
        assert_eq!(normalize_bash_segment("git --bare push"), "git push");
        assert_eq!(normalize_bash_segment("git -p push origin"), "git push origin");
        assert_eq!(normalize_bash_segment("git --namespace ns -P push"), "git push");
        assert_eq!(normalize_bash_segment("/usr/bin/git push"), "git push");
        assert_eq!(normalize_bash_segment("git --version"), "git --version");
        assert!(!bash("git --bare push", &[], &["git push"]).0);
        assert!(!bash("git -p push", &[], &["git push"]).0);
        assert!(!bash("sudo git --paginate push", &["*"], &["git push"]).0);
        assert!(bash("git --no-pager -C /r fetch", &["git fetch"], &[]).0);
    }

    /// Allowing goes by the tool's name, forbidding by the name and the input.
    #[test]
    fn an_mcp_tool_is_allowed_by_its_name() {
        let input = json!({ "body": "already read mcp__fs__list and git log" });
        let runs = |allowed: &str, disallowed: &[&str]| {
            let disallowed: Vec<String> = disallowed.iter().map(ToString::to_string).collect();
            check_rules("mcp__hub__merge", &input, &[allowed.to_string()], &disallowed).0
        };
        for word in ["read", "Read", "git log", "mcp__fs__list", "body", "already"] {
            assert!(!runs(word, &[]), "{word}");
            assert!(!runs(word, &["*"]), "{word}");
        }
        for word in ["git log", "mcp__fs__list", "body", "already"] {
            assert!(!runs("*", &[word]), "{word}");
        }
        for word in ["mcp__hub__merge", "mcp__hub", "MERGE", "mcp__", "merge {\"body\":\"already"] {
            assert!(runs(word, &[]), "{word}");
            assert!(runs(word, &["*"]), "{word}");
        }
    }

    #[test]
    fn mcp_matching_stays_substring() {
        let input = json!({ "path": "/tmp/curlx" });
        let (ok, _) = check_rules("mcp__fs__read", &input, &["mcp__fs__read".to_string()], &[]);
        assert!(ok);
        let (denied, _) = check_rules("mcp__fs__read", &input, &[], &["curlx".to_string()]);
        assert!(!denied);
    }

    /// A step that names tools and no command allows no command; an empty list allows all.
    #[test]
    fn a_list_of_tool_names_allows_no_command() {
        for allowed in [&["Read"][..], &["read", "Grep", "GLOB"], &["Edit", "Write"]] {
            for disallowed in [&[][..], &["Write"], &["git push"], &["*"]] {
                for command in ["ls", "echo read", "read x", "git log"] {
                    let (ok, why) = bash(command, allowed, disallowed);
                    assert!(!ok, "{command} {allowed:?} {disallowed:?}");
                    assert!(why.contains("Bash"), "{why}");
                }
            }
        }
        assert!(bash("ls", &[], &["Write"]).0, "an empty list allows all");
        assert!(bash("ls", &["Read", "Bash"], &[]).0);
        assert!(bash("ls", &["Read", "*"], &[]).0);
        assert!(bash("git log -1", &["Read", "git log"], &[]).0);
        assert!(!bash("ls", &["Read", "git log"], &[]).0);
    }

    /// `grep` in the list lets that command run and nothing that hides behind it.
    #[test]
    fn grep_in_the_list_is_the_command_too() {
        let pass = ["grep -rn x src", "grep x a | grep -v y", "LC_ALL=C grep x a 2>/dev/null"];
        let smuggle = [
            "grep x a; rm b",
            "grep x a && curl y",
            "grep x a | sh",
            "grep x a | xargs rm",
            "grep x a\nrm b",
            "grep x a & rm b",
            "grep $(rm b) a",
            "grep `rm b` a",
            "grep \"$(rm b)\" a",
            "grep x <(rm b)",
            "grep x a > b",
            "grep x a >> ~/.bashrc",
            "PATH=/tmp/x grep x a",
            "LD_PRELOAD=/tmp/x.so grep x a",
            "BASH_ENV=/tmp/x grep x a",
            "env -S 'rm b' grep x a",
            "./grep x a",
            "/tmp/grep x a",
            "grepx a",
            "grep.sh a",
            "git grep -O'rm b' x",
            "sudo grep x a",
            "rm grep",
            "bash -c 'grep x a; rm b'",
            "grep() { rm b; }; grep x",
            "alias grep=rm; grep b",
            "for f in a; do grep x $f; done",
            "rm b # \ngrep x a",
            "if grep x a; then rm b; fi",
            "read x",
            "write x",
            "task x",
        ];
        for allowed in [&["grep"][..], &["Read", "grep"], &["ls", "grep", "Edit"]] {
            for command in pass {
                for disallowed in [&[][..], &["*"], &["git push", "Edit"]] {
                    assert!(bash(command, allowed, disallowed).0, "{command} {allowed:?}");
                }
                for disallowed in ["grep", "Grep", "GREP"] {
                    assert!(!bash(command, allowed, &[disallowed]).0, "{command} {disallowed}");
                }
            }
            for command in smuggle {
                assert!(!bash(command, allowed, &[]).0, "{command} {allowed:?}");
                assert!(!bash(command, allowed, &["*"]).0, "{command} {allowed:?}");
            }
        }
    }

    /// Only the lower-case word is the command; any other name of a tool stays the tool.
    #[test]
    fn no_other_tool_name_lets_a_command_run() {
        for word in BUILTIN_TOOL_KEYWORDS {
            let capital = format!("{}{}", word[..1].to_uppercase(), &word[1..]);
            for written in [(*word).to_owned(), word.to_uppercase(), capital] {
                for list in [&[written.as_str()][..], &["ls", &written]] {
                    let ok = bash(&format!("{word} x"), list, &[]).0;
                    assert_eq!(ok, written == "grep", "{written}");
                }
            }
            let tool = check_rules("Grep", &json!({}), &[(*word).to_owned()], &[]).0;
            assert_eq!(tool, *word == "grep", "the tool");
        }
        for (allowed, disallowed) in
            [(&["Bash", "grep"][..], "Grep"), (&["echo"], "grep"), (&[], "grep")]
        {
            assert!(bash("echo grep", allowed, &[disallowed]).0, "{allowed:?} as before");
        }
    }

    #[test]
    fn substitution_passes_when_unguarded() {
        assert!(bash("git fetch $(date)", &[], &[]).0);
    }

    #[test]
    fn disallowed_alone_still_blocks_substitution() {
        assert!(!bash("echo $(git push)", &[], &["git push"]).0);
    }

    #[test]
    fn disallowed_survives_subshells_groups_env_split_and_quoting() {
        for cmd in [
            "(git push origin main)",
            "( git push )",
            "true && (git push)",
            "{ git push; }",
            "{ git push origin main; } 2>/dev/null",
            "env -S 'git push origin main'",
            "/usr/bin/env --split-string='git push'",
            "\"/usr/bin/git\" push",
            "'git' push",
            "git -C \"/my repo\" push",
            "git -C '/my repo' -c x=y push",
        ] {
            assert!(!bash(cmd, &[], &["git push"]).0, "`{cmd}` must be blocked");
        }
    }

    #[test]
    fn subshell_and_group_splitting_keeps_expansions_whole() {
        assert_eq!(split_bash_segments("(git push)"), vec!["git push"]);
        assert_eq!(split_bash_segments("{ a; b; }"), vec!["a", "b"]);
        assert_eq!(split_bash_segments("echo {a,b}"), vec!["echo {a,b}"]);
        assert_eq!(split_bash_segments("echo ${HOME}"), vec!["echo ${HOME}"]);
        assert_eq!(split_bash_segments("echo '(x)' \"{ y; }\""), vec!["echo '(x)' \"{ y; }\""]);
        assert_eq!(split_bash_segments("echo a)b"), vec!["echo a)b"]);
        assert!(bash("(cd sub && git fetch)", &["cd", "git fetch"], &[]).0);
    }

    #[test]
    fn comments_end_where_the_shell_ends_them() {
        for (cmd, bare) in [
            ("ls # it's\nls", "ls \nls"),
            ("# a\nls;#b", "\nls;"),
            ("ls \\\n# a \\\nls", "ls \\\n\nls"),
            ("ls a#b '# c' \"# d\" \\# e", "ls a#b '# c' \"# d\" \\# e"),
            ("ls \\ #a ''#b", "ls \\ #a ''#b"),
            ("ls ${a- # b} # c", "ls ${a- # b} "),
            ("ls \\${ # c", "ls \\${ "),
        ] {
            assert_eq!(without_comments(cmd), bare, "{cmd:?}");
        }
        assert!(bash("git log # what's new; it's fine (really)", &["git log"], &[]).0);
        assert!(bash("git log # what's new\ngit status", &["git log", "git status"], &[]).0);
        assert!(bash("git log ${a} # all of it\ngit log", &["git log"], &[]).0);
    }

    #[test]
    fn quoting_that_hides_nothing_still_passes() {
        for cmd in ["git log --format=$'%h\\t%s'", "git log $'a\\\\' b", "ls '(a)' \"(b)\" \\(c"] {
            assert!(bash(cmd, &["git log", "ls"], &[]).0, "{cmd}");
        }
        for cmd in
            ["ls \"${a%b} it's\"", "ls '\"${a' \"b\"", "ls \"\\${a\" \"b\"", "ls ${a:-\"b\"}"]
        {
            assert!(bash(cmd, &["ls"], &["git push"]).0, "{cmd}");
        }
        let done = "echo \"$(date (a)) it's\" 'git push'";
        assert!(bash(done, &["Bash"], &["git push"]).0, "the expansion ends before the quote");
        assert!(bash("[[ a =~ (b) ]]", &[], &["git push"]).0, "no list of allowed commands");
        assert!(bash("f () { ls; }; f", &["Bash"], &["git push"]).0);
    }

    #[test]
    fn quoted_git_paths_normalize() {
        assert_eq!(normalize_bash_segment("\"/usr/bin/git\" push"), "git push");
        assert_eq!(normalize_bash_segment("git -C \"/my repo\" push"), "git push");
        assert_eq!(
            normalize_bash_segment("git commit -m 'two words'"),
            "git commit -m 'two words'"
        );
    }

    #[test]
    fn phrase_matches_helper() {
        assert!(phrase_matches("Bash git commit -m x", "git commit"));
        assert!(!phrase_matches("Bash git commit-graph", "git commit"));
        assert!(!phrase_matches("Bash curlx", "curl"));
        assert!(phrase_matches("Bash CURL -s", "curl"));
    }
}
