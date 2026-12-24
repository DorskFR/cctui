//! What the shell-command shims share: the payload they read, the exit-code
//! contract and the word tests. Their lexers differ on purpose.

use std::io::Read as _;

use serde_json::Value;

pub use super::shim::BLOCK;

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

/// The index of the first word from `i` on that is not an option of a wrapper
/// such as `sudo` or `timeout`; `takes_arg` lists its flags with a value.
pub(super) fn skip_wrapper_options(
    words: &[impl AsRef<str>],
    mut i: usize,
    takes_arg: &[&str],
) -> usize {
    while let Some(text) = words.get(i).map(AsRef::as_ref) {
        if text == "--" {
            return i + 1;
        }
        if text.starts_with('-') {
            i += if takes_arg.contains(&text) { 2 } else { 1 };
        } else if is_assignment(text) || is_duration(text) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

pub(super) fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else { return false };
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// A number, or one with a `sleep`-style unit.
fn is_duration(word: &str) -> bool {
    let digits = word.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
}
