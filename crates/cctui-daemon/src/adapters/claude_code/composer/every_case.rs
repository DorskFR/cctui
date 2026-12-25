//! Every small screen around a composer row, and every short run of terminal sequences.

use super::*;

/// What a terminal is sent, and what a reader of the screen sees of it.
const BLOCKS: &[(&str, &str)] = &[
    ("a", "a"),
    ("é", "é"),
    ("日本", "日本"),
    ("🙂", "🙂"),
    (" ", " "),
    ("\n", "\n"),
    ("\u{1b}[0m", ""),
    ("\u{1b}[38;5;240m", ""),
    ("\u{1b}[?25l", ""),
    ("\u{1b}[1@", ""),
    ("\u{1b}[2J", "\n"),
    ("\u{1b}[3;1H", "\n"),
    ("\u{1b}]0;title\u{7}", ""),
    ("\u{1b}]0;title\u{1b}\\", ""),
    ("\u{1b}7", ""),
    ("\u{1b}[1C", " "),
    ("\u{1b}[4G", " "),
    ("\u{1b}(B", ""),
    ("\u{1b}P>|x\u{1b}\\", ""),
];
const UNFINISHED: &[&str] = &["", "\u{1b}", "\u{1b}[", "\u{1b}[38;5", "\u{1b}]0;tit"];

/// A draft and whether it is one: claude's own hint is not.
const DRAFTS: &[(&str, bool)] = &[
    ("", false),
    ("Try \"edit <filepath> to…\"", false),
    ("fix it", true),
    ("é", true),
    ("日本語", true),
    ("🙂", true),
    ("[Image #6]", true),
    ("[Pasted text #7 +3 lines]", true),
    ("> quoted", true),
    ("a | b", true),
    ("1. first of a list", true),
    ("Try", true),
    ("Try again with the other file", true),
];
const ABOVE: &[&str] = &["", "· Pollinating… (2m 53s)", "> [Image #1] sent before"];
const BELOW: &[&str] = &["", "? for shortcuts"];
const SECOND_ROWS: &[&str] = &["", "[Image #2]", "[Pasted text #2 +9 lines]", "2. [Image #3]"];
/// What stands left and right of a row of the box.
const BORDERS: &[(&str, &str)] = &[("", ""), ("│ ", "  │"), ("┃ ", "█ ┃")];

fn sequences(blocks: usize, max: usize) -> Vec<Vec<usize>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..max {
        let to = all.len();
        for i in from..to {
            for block in 0..blocks {
                let mut next = all[i].clone();
                next.push(block);
                all.push(next);
            }
        }
        from = to;
    }
    all
}

fn report(cases: usize, wrong: &[String]) {
    let shown = &wrong[..wrong.len().min(10)];
    assert!(wrong.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Only what is seen is left, a cursor move to another row starts a row, and an unfinished
/// sequence at the end adds nothing: every run of up to 3 of 19 blocks, with 5 endings.
#[test]
fn only_what_is_seen_is_left() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for sequence in sequences(BLOCKS.len(), 3) {
        let sent: String = sequence.iter().map(|&i| BLOCKS[i].0).collect();
        let seen: String = sequence.iter().map(|&i| BLOCKS[i].1).collect();
        for end in UNFINISHED {
            cases += 1;
            let got = strip_ansi(format!("{sent}{end}").as_bytes());
            if got != seen {
                wrong.push(format!("{sent:?} + {end:?}: {got:?}, not {seen:?}"));
            }
        }
    }
    for last in ('@'..='~').filter(|c| !matches!(c, 'C' | 'G' | 'd')) {
        cases += 1;
        let got = strip_ansi(format!("x\u{1b}[2{last}y").as_bytes());
        let row = matches!(last, 'H' | 'f' | 'J' | 'A' | 'B' | 'E' | 'F');
        let seen = if row { "x\ny" } else { "xy" };
        if got != seen {
            wrong.push(format!("final {last:?}: {got:?}"));
        }
    }
    report(cases, &wrong);
}

/// The rows as text, with carriage returns, placed row by row, and placed with blanks skipped in
/// the two ways claude does it.
fn drawn(rows: &[String]) -> [String; 5] {
    let placed: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| format!("\u{1b}[{};1H\u{1b}[36m{row}\u{1b}[0m", i + 1))
        .collect();
    let placed = format!("\u{1b}]0;claude\u{7}\u{1b}[2J{}", placed.concat());
    let skipped = [placed.replace(' ', "\u{1b}[1C"), placed.replace(' ', "\u{1b}[9G")];
    let [forward, column] = skipped;
    [rows.join("\n"), rows.join("\r\n"), placed, forward, column]
}

/// A draft in the last prompt row, or an attachment in the row below it, is held; an empty row
/// and claude's hint are empty: 13 drafts in every box, among other rows, drawn in 5 ways, with
/// the prompt sign of either kind and a no-break space behind it too.
#[test]
fn a_draft_is_held_until_it_is_gone() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for above in ABOVE {
        for (left, right) in BORDERS {
            for (draft, is_draft) in DRAFTS {
                for (second, below) in
                    SECOND_ROWS.iter().flat_map(|second| BELOW.iter().map(move |b| (second, b)))
                {
                    for glyph in ["> ", "❯ ", "❯\u{a0}"] {
                        let rows = [
                            (*above).to_owned(),
                            "╭──────╮".to_owned(),
                            format!("{left}{glyph}{draft}{right}"),
                            format!("{left}  {second}{right}"),
                            "╰──────╯".to_owned(),
                            (*below).to_owned(),
                        ];
                        let held = *is_draft || !second.is_empty();
                        let want = if held { ComposerState::Holding } else { ComposerState::Empty };
                        for screen in drawn(&rows) {
                            cases += 1;
                            let got = composer_state(&strip_ansi(screen.as_bytes()));
                            if got != want {
                                wrong.push(format!("{got:?}, not {want:?}: {screen:?}"));
                            }
                        }
                    }
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Without a prompt row nothing is concluded: every run of up to 4 of 8 other rows.
#[test]
fn a_screen_without_a_prompt_row_is_unknown() {
    let rows =
        ["", "· Pollinating…", "->", "a > b", "│  │", ">quoted", "❯x", "[Image #1][Pasted text #2"];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for sequence in sequences(rows.len(), 4) {
        cases += 1;
        let screen = sequence.iter().map(|&i| rows[i]).collect::<Vec<_>>().join("\n");
        if composer_state(&screen) != ComposerState::Unknown {
            wrong.push(screen);
        }
    }
    report(cases, &wrong);
}

/// A menu waiting for a choice is never taken for a draft and never gets an Enter, which would
/// choose: 3 menus with the cursor on each option, drawn in 5 ways, and claude's own trust dialog.
#[test]
fn a_menu_gets_no_enter() {
    let menus: [&[&str]; 3] = [
        &["Yes", "Yes, and don't ask again for echo commands", "No, and tell Claude (esc)"],
        &["Yes", "No"],
        &["Delete the branch", "Keep it", "Type something."],
    ];
    let mut cases = 1;
    let mut wrong = Vec::new();
    let recorded = strip_ansi(include_bytes!("../fixtures/trust_dialog_2.1.345.bin"));
    if next_submit_step(composer_state(&recorded), 1, 0, 6, 2) != SubmitStep::GiveUp {
        wrong.push(format!("the recorded dialog: {recorded}"));
    }
    for options in menus {
        for chosen in 0..options.len() {
            let mut rows = vec![" Do you want to proceed?".to_owned()];
            rows.extend(options.iter().enumerate().map(|(i, option)| {
                let mark = if i == chosen { '❯' } else { ' ' };
                format!(" {mark} {}. {option}", i + 1)
            }));
            for screen in drawn(&rows) {
                cases += 1;
                let state = composer_state(&strip_ansi(screen.as_bytes()));
                let unread = u32::from(state == ComposerState::Unknown);
                let step = next_submit_step(state, 1, unread, 6, 2);
                if step != SubmitStep::GiveUp {
                    wrong.push(format!("{state:?}, {step:?}: {screen:?}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// Enter is pressed at most `most` times, never after an empty composer and never after
/// `unreadable` unreadable frames in a row: every answer of up to 7 probes, under 5 x 3 limits.
#[test]
fn enters_stop_in_time() {
    let states = [ComposerState::Empty, ComposerState::Holding, ComposerState::Unknown];
    let runs: Vec<Vec<usize>> =
        sequences(states.len(), 7).into_iter().filter(|run| run.len() == 7).collect();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for most in 1..=5_usize {
        for unreadable in 1..=3_usize {
            for run in &runs {
                cases += 1;
                let empty = run.iter().position(|&s| s == 0).map(|i| i + 1);
                let blind = run
                    .windows(unreadable)
                    .position(|w| w.iter().all(|&s| s == 2))
                    .map(|i| i + unreadable);
                let last = [Some(most), empty, blind].into_iter().flatten().min().unwrap_or(most);
                let landed = empty == Some(last);
                let mut unknown = 0;
                let mut ended = None;
                for (i, &s) in run.iter().enumerate() {
                    unknown = if s == 2 { unknown + 1 } else { 0 };
                    let (attempt, limit) = (i as u32 + 1, unreadable as u32);
                    let step = next_submit_step(states[s], attempt, unknown, most as u32, limit);
                    if step != SubmitStep::Press {
                        ended = Some((i + 1, step == SubmitStep::Done));
                        break;
                    }
                }
                if ended != Some((last, landed)) {
                    wrong.push(format!("{run:?}, {most}, {unreadable}: {ended:?}"));
                }
            }
        }
    }
    report(cases, &wrong);
}
