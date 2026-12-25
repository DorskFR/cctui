//! Every async function of the server crates carries an `#[instrument]` span or
//! is named in `functions_without_span.txt`, and no span records an argument
//! that is not named here.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{crates_dir, is_test_path, production_lines, rust_sources};

const LIST: &str = include_str!("functions_without_span.txt");
const TEST_SUPPORT: &str = "#[cfg(any(test, feature = \"test-support\"))]";

/// Ids, counts, names of things and states. Never what somebody wrote or said,
/// a file, a token or a key.
const FIELDS: &[&str] = &[
    "account",
    "account_id",
    "accounts",
    "action_id",
    "adapter",
    "after_secs",
    "allowed",
    "approve",
    "attempts",
    "audio_bytes",
    "bus.route.op",
    "caller",
    "caller_session_id",
    "ceiling",
    "channel",
    "child",
    "child_id",
    "child_key",
    "code.function.name",
    "command_id",
    "count",
    "cursor",
    "death_only",
    "delivery_id",
    "dispatch_id",
    "dispatcher",
    "dispatcher_id",
    "enabled",
    "end_reason",
    "endpoint_id",
    "entity_id",
    "event_id",
    "family",
    "grantee_id",
    "handle",
    "hash",
    "holds",
    "host",
    "id",
    "installed_by",
    "interval",
    "issuer",
    "key_id",
    "kid",
    "kind",
    "link_count",
    "link_id",
    "machine",
    "machine_id",
    "machines",
    "message_id",
    "new_session_id",
    "notification_id",
    "outcome",
    "owned_only",
    "owner",
    "package",
    "page",
    "parent",
    "parent_id",
    "parent_session_id",
    "passkey_id",
    "plugin_id",
    "pod",
    "pool_id",
    "port",
    "preview_id",
    "probe_id",
    "provider",
    "provider_id",
    "providers",
    "queued",
    "redirect_id",
    "request_id",
    "requested_by",
    "resource_id",
    "resource_type",
    "room_id",
    "root",
    "route",
    "row",
    "rule",
    "session_id",
    "sessions",
    "skill",
    "step",
    "target",
    "target_session",
    "target_session_id",
    "target_user_id",
    "token_id",
    "ttl_secs",
    "use_id",
    "user_id",
    "viewer",
    "webhook_id",
    "window_key",
];

/// Names per file, each as often as it occurs.
type Names = BTreeMap<String, Vec<String>>;

struct Function {
    name: String,
    spanned: bool,
}

fn declared_name(line: &str) -> Option<&str> {
    let mut rest = line.trim_start();
    if let Some(public) = rest.strip_prefix("pub") {
        rest = match public.strip_prefix('(') {
            Some(scope) => scope.split_once(") ")?.1,
            None => public.strip_prefix(' ')?,
        };
    }
    let name = rest.strip_prefix("async fn ")?;
    name.split(['(', '<']).next()
}

/// The attributes and comments right above line `at`.
fn head(lines: &[String], at: usize) -> String {
    let above = lines[..at].iter().rev().take_while(|line| {
        let line = line.trim();
        line.starts_with("//") || !(line.is_empty() || line.ends_with(['{', '}', ';']))
    });
    above.map(String::as_str).collect::<Vec<_>>().join("\n")
}

/// The async functions of formatted source. Left out are declarations without a
/// body and functions of one line, which only pass a call on.
fn functions(source: &str) -> Vec<Function> {
    let lines = production_lines(&source.replace(TEST_SUPPORT, "#[cfg(test)]"));
    let mut out = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some(name) = declared_name(line) else { continue };
        let indent = &line[..line.len() - line.trim_start().len()];
        let own = |l: &str| l.strip_prefix(indent).is_some_and(|l| !l.starts_with([' ', '\t']));
        let ends = |l: &&String| own(l) && l.trim_end().ends_with(['{', '}', ';']);
        let Some(opens) = lines[at..].iter().position(|l| ends(&l)) else { continue };
        let opens = at + opens;
        if !lines[opens].ends_with('{') {
            continue;
        }
        let body = lines[opens + 1..].iter().position(|l| own(l) && l.trim() == "}");
        if body.is_some_and(|body| body > 1) {
            let spanned = head(&lines, at).contains("instrument");
            out.push(Function { name: name.to_owned(), spanned });
        }
    }
    out
}

/// The arguments of every `#[instrument(…)]`, on one line each.
fn spans(source: &str) -> Vec<String> {
    let source = production_lines(source).join(" ");
    let starts = source.match_indices("instrument(").map(|(at, found)| at + found.len());
    starts
        .filter(|at| source[..*at].trim_end_matches("instrument(").ends_with(['[', ':']))
        .filter_map(|at| source[at..].split_once(")]").map(|(args, _)| args))
        .map(|args| args.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

/// Splits at the commas outside of brackets and strings.
fn parts(list: &str) -> Vec<&str> {
    let (mut depth, mut quoted, mut from) = (0_i32, false, 0);
    let mut out = Vec::new();
    for (at, c) in list.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '(' | '[' | '{' if !quoted => depth += 1,
            ')' | ']' | '}' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                out.push(list[from..at].trim());
                from = at + 1;
            }
            _ => {}
        }
    }
    out.push(list[from..].trim());
    out.retain(|part| !part.is_empty());
    out
}

/// What a span with these arguments records without leave.
fn leaks(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let args = parts(args);
    if !args.contains(&"skip_all") {
        out.push("every argument, without `skip_all`".to_owned());
    }
    for arg in args {
        if let Some(fields) = arg.strip_prefix("fields(").and_then(|f| f.strip_suffix(')')) {
            let names = parts(fields).into_iter().map(|f| f.split('=').next().unwrap_or(f).trim());
            out.extend(names.filter(|name| !FIELDS.contains(name)).map(str::to_owned));
        } else if ["err", "ret"].contains(&arg.split('(').next().unwrap_or(arg)) {
            out.push(arg.to_owned());
        }
    }
    out
}

fn listed(list: &str) -> Names {
    let mut out = Names::new();
    for line in list.lines().filter(|l| !l.is_empty() && !l.starts_with(['#', '['])) {
        let (file, names) = line.split_once(": ").unwrap_or_else(|| panic!("no file: {line}"));
        let names = names.split(' ').map(str::to_owned);
        out.entry(file.to_owned()).or_default().extend(names);
    }
    for names in out.values_mut() {
        names.sort();
    }
    out
}

/// The names of `a` that `b` has not, or not as often.
fn missing(a: &Names, b: &Names) -> Vec<String> {
    let mut out = Vec::new();
    for (file, names) in a {
        let mut other = b.get(file).cloned().unwrap_or_default();
        for name in names {
            match other.iter().position(|n| n == name) {
                Some(at) => {
                    other.swap_remove(at);
                }
                None => out.push(format!("{file}: {name}")),
            }
        }
    }
    out
}

fn server_sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates_dir()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("cctui-server") {
            rust_sources(&path.join("src"), &mut files);
        }
    }
    let helper = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("test_"));
    files.retain(|path| !is_test_path(path) && !helper(path));
    let relative = |p: &Path| p.strip_prefix(crates_dir()).unwrap().to_string_lossy().into_owned();
    files.iter().map(|p| (relative(p), std::fs::read_to_string(p).unwrap())).collect()
}

#[test]
fn every_function_carries_a_span_or_is_listed() {
    let mut without = Names::new();
    let mut all = 0;
    for (file, source) in server_sources() {
        let functions = functions(&source);
        all += functions.len();
        let names = functions.into_iter().filter(|f| !f.spanned).map(|f| f.name);
        without.entry(file).or_default().extend(names);
    }
    assert!(all > 2000, "the scan found only {all} functions");
    let listed = listed(LIST);
    let new = missing(&without, &listed);
    assert!(
        new.is_empty(),
        "add #[tracing::instrument(target = \"otel\", skip_all)], or, if it runs per row, frame or \
         chunk or as long as a connection, a line in functions_without_span.txt:\n{}",
        new.join("\n")
    );
    let gone = missing(&listed, &without);
    assert!(
        gone.is_empty(),
        "these have a span or are gone, take them off functions_without_span.txt:\n{}",
        gone.join("\n")
    );
}

#[test]
fn a_span_records_only_what_is_allowed() {
    let mut found = Vec::new();
    for (file, source) in server_sources() {
        for args in spans(&source) {
            found.extend(leaks(&args).into_iter().map(|leak| format!("{file}: {leak}")));
        }
    }
    assert!(
        found.is_empty(),
        "a span may record ids, counts and states, never text, prompts, keys or audio:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_scan_reads_functions_and_their_spans() {
    let source = r#"
trait Store {
    async fn declared(&self) -> u8;
}

impl Store for Pg {
    /// Ends in a brace: {}
    #[allow(dead_code)]
    #[tracing::instrument(
        target = "otel",
        skip_all,
        fields(session_id = %id, text = %text),
    )]
    pub(crate) async fn spanned(&self) {
        one();
        two();
    }

    async fn passes_on(&self) {
        self.other().await
    }

    pub async fn bare<T>(
        &self,
        value: T,
    ) -> Result<(), Error>
    where
        T: Send,
    {
        if value {
            one();
        }
    }
}

#[cfg(test)]
mod tests {
    async fn helper() {
        one();
        two();
    }
}
"#;
    let found: Vec<_> = functions(source).into_iter().map(|f| (f.name, f.spanned)).collect();
    assert_eq!(found, [("spanned".to_owned(), true), ("bare".to_owned(), false)]);
    let spans = spans(source);
    assert_eq!(spans.len(), 1);
    assert_eq!(leaks(&spans[0]), ["text"]);
}

#[test]
fn a_span_without_skip_all_or_with_its_result_is_refused() {
    assert!(leaks("target = \"otel\", skip_all, fields(user_id = %f(a, b), count = n)").is_empty());
    assert_eq!(leaks("skip_all, err"), ["err"]);
    assert_eq!(leaks("skip_all, ret(Debug)"), ["ret(Debug)"]);
    assert_eq!(leaks("skip(audio)").len(), 1);
}

#[test]
fn a_name_is_listed_once_per_function() {
    let names = |list: &str| listed(list);
    let two = names("# why\n[open]\na.rs: get get put\n");
    assert_eq!(missing(&two, &names("a.rs: get put\n")), ["a.rs: get"]);
    assert!(missing(&names("a.rs: put\n"), &two).is_empty());
}
