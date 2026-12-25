use super::*;
use serde_json::json;

const NUMBER: &str = "s3cretA";
const LETTERS: &str = "日本☂pw";
const TAGGED: &str = "<redacted>k9</redacted>";
const OLD: &str = "[REDACTED:user]";

/// A piece of a line: before, after, and the category its value was masked under.
type Piece = (&'static str, &'static str, Option<&'static str>);

const A: Piece = (NUMBER, "[REDACTED:x:9f2a]", Some("x"));
const B: Piece = (LETTERS, "[REDACTED:y]", Some("y"));
const U: Piece = (TAGGED, OLD, Some("user"));
const MASKED: Piece = (OLD, OLD, Some("user"));

const fn plain(text: &'static str) -> Piece {
    (text, text, None)
}

type Found = Vec<(String, String)>;

/// Every sequence of up to `max` pieces.
fn lines(pieces: &[Piece], max: u32) -> impl Iterator<Item = Vec<Piece>> {
    let n = pieces.len();
    (0..=max).flat_map(move |len| {
        (0..n.pow(len))
            .map(move |line| (0..len).map(|i| pieces[line / n.pow(i) % n]).collect::<Vec<_>>())
    })
}

/// Each group of adjacent masked pieces is one value under its first category, unless all of it
/// was masked before.
fn wanted(line: &[Piece]) -> Found {
    line.chunk_by(|a, b| a.2.is_some() && b.2.is_some())
        .filter(|group| group.iter().any(|(before, after, _)| before != after))
        .map(|group| {
            let category = group[0].2.unwrap_or_default().to_owned();
            (category, group.iter().map(|p| p.0).collect())
        })
        .collect()
}

fn found(before: &str, after: &str) -> Found {
    let mut out = Vec::new();
    masked_spans(before, after, &mut out);
    out
}

fn check(line: &[Piece], wrong: &mut Vec<String>) {
    let before: String = line.iter().map(|p| p.0).collect();
    let after: String = line.iter().map(|p| p.1).collect();
    let got = found(&before, &after);
    if got != wanted(line) {
        wrong.push(format!("{before} | {after}: {got:?}"));
    }
}

fn old_pair(line: &[Piece]) -> bool {
    line.chunk_by(|a, b| a.2.is_some() && b.2.is_some())
        .any(|group| group.len() > 1 && group.iter().all(|p| p.0 == p.1))
}

fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The masked values of a line are found again, whole and once each. Every line of up to five of
/// seven pieces. Assumed: no value holds the plain text that follows it.
#[test]
fn every_masked_value_is_found() {
    let pieces = [plain("a "), plain("é"), plain(" b="), A, B, U, MASKED];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for line in lines(&pieces, 5).filter(|line| !old_pair(line)) {
        cases += 1;
        check(&line, &mut wrong);
    }
    settle(cases, &wrong);
}

/// What was masked before is no new value, beside another such mark or a bracket. Every line of up
/// to five pieces in which no value touches an old mark.
#[test]
fn an_old_mark_is_not_found() {
    let pieces = [plain("a "), plain("]"), plain("[RED"), A, MASKED];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for line in lines(&pieces, 5) {
        if line.windows(2).any(|w| w.contains(&A) && w.contains(&MASKED)) {
            continue;
        }
        cases += 1;
        check(&line, &mut wrong);
    }
    settle(cases, &wrong);
}

/// The unfinished start of a mark is plain text: the category after it is still a category. Every
/// line of up to five pieces.
#[test]
fn an_unfinished_mark_is_plain_text() {
    let pieces = [plain("a "), plain("[REDACTED:"), A, B];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for line in lines(&pieces, 5) {
        cases += 1;
        check(&line, &mut wrong);
    }
    settle(cases, &wrong);
}

/// The last value of a line reaches to the text that ends the line, also when it holds that text
/// itself.
#[test]
fn the_last_value_is_whole() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for end in [" y", "y", "é", "\n", "</"] {
        for value in [format!("x{end}"), format!("{end}x"), format!("x{end}{end}z")] {
            for front in ["", "a "] {
                cases += 1;
                let secret = format!("<redacted>{value}</redacted>");
                let got = found(&format!("{front}{secret}{end}"), &format!("{front}{OLD}{end}"));
                if got != [("user".to_owned(), secret.clone())] {
                    wrong.push(format!("{front}{secret}{end}: {got:?}"));
                }
            }
        }
    }
    settle(cases, &wrong);
}

const TIMES: [Option<&str>; 3] = [None, Some("1"), Some("2")];

/// A value is counted per session with its first and last time and the first folder known, never
/// with its text. Every sequence of up to three lines: three times, a folder named by the line, by
/// its payload or not at all, two values.
#[test]
fn findings_add_up() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 1..=3_u32 {
        for run in 0..18_usize.pow(len) {
            cases += 1;
            let (mut audit, mut ctx) = (Audit::default(), FileCtx::detached());
            let mut cwd = None;
            let mut want: BTreeMap<&str, Finding> = BTreeMap::new();
            for n in (0..len).map(|i| run / 18_usize.pow(i) % 18) {
                let ts = TIMES[n % 3].map(str::to_owned);
                let (value, mark, category, print) = [
                    (NUMBER, "[REDACTED:x:9f2a]", "x", "1c2667a4"),
                    (LETTERS, "[REDACTED:y]", "y", "d4569461"),
                ][n / 9];
                let line = |text: &str| {
                    let mut line = json!({"m": [{"t": format!("é {text}.")}, "same", 7]});
                    if let Some(ts) = &ts {
                        line["timestamp"] = json!(ts);
                    }
                    match n / 3 % 3 {
                        1 => line["cwd"] = json!("/top"),
                        2 => line["payload"] = json!({"cwd": "/payload"}),
                        _ => {}
                    }
                    line
                };
                cwd =
                    [cwd, Some("/top".to_owned()), Some("/payload".to_owned())][n / 3 % 3].clone();
                ctx.observe(&line(value));
                audit.record(&line(value), &line(mark), &ctx);
                let entry = want.entry(category).or_insert_with(|| Finding {
                    category: category.to_owned(),
                    fingerprint: print.to_owned(),
                    harness: Harness::ClaudeCode,
                    session: String::new(),
                    cwd: None,
                    first_seen: None,
                    last_seen: None,
                    occurrences: 0,
                });
                entry.occurrences += 1;
                entry.cwd = entry.cwd.take().or_else(|| cwd.clone());
                let first = entry.first_seen.take();
                entry.first_seen = first.into_iter().chain(ts.clone()).min();
                entry.last_seen = entry.last_seen.take().max(ts);
            }
            let mut report = Report::default();
            audit.into_report(&mut report);
            let want: Vec<Finding> = want.into_values().collect();
            if report.findings != want || report.findings_truncated {
                wrong.push(format!("{:?}, not {want:?}", report.findings));
            }
        }
    }
    settle(cases, &wrong);
}

/// The list stops at a thousand values and says so; a value already on it still counts.
#[test]
fn a_full_list_says_so() {
    let (mut audit, ctx) = (Audit::default(), FileCtx::detached());
    let note = |audit: &mut Audit, i: usize| {
        audit.record(&json!(format!("v{i}")), &json!("[REDACTED:x]"), &ctx);
    };
    for i in 0..1000 {
        note(&mut audit, i);
    }
    note(&mut audit, 0);
    assert_eq!((audit.findings.len(), audit.truncated), (1000, false));
    assert_eq!(audit.findings.values().map(|f| f.occurrences).sum::<usize>(), 1001);
    note(&mut audit, 1000);
    assert_eq!((audit.findings.len(), audit.truncated), (1000, true));
    println!("akashi: {{\"cases\": 1002, \"complete\": true}}");
}
