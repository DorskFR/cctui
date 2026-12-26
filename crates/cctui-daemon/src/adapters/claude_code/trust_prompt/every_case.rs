use super::*;

const QUESTION: &str = "Is this a project you created or one you trust? ";
const YES: &str = "Yes, I trust this folder ";
const NO: &str = "No, exit ";

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Drawn {
    /// The dialog, with `Yes` or `No` as its first option, which is the marked one.
    Dialog(bool),
    /// So many visible characters, with blanks and escape sequences between.
    Text(usize),
    /// An arrow key moved the cursor: only the options are drawn again.
    Moved,
    /// The first dialog and so many characters after it, all in one chunk.
    Both(usize),
}

fn bytes(drawn: Drawn) -> Vec<u8> {
    match drawn {
        Drawn::Dialog(true) => format!("{QUESTION}\u{276f} {YES}{NO}").into_bytes(),
        Drawn::Dialog(false) => format!("{QUESTION}\u{276f} {NO}{YES}").into_bytes(),
        Drawn::Text(n) => format!("\x1b[2;3H \t{}\r\n\x1b[?25h", "x".repeat(n)).into_bytes(),
        Drawn::Moved => {
            "\x1b[18;3HNo, exit\x1b[19;1H\u{276f} Yes, I trust this folder".as_bytes().to_vec()
        }
        Drawn::Both(n) => [bytes(Drawn::Dialog(true)), bytes(Drawn::Text(n))].concat(),
    }
}

/// The dialog is up from the moment it is drawn until 256 visible characters came after it, also
/// in the same chunk; a move of its cursor draws it anew. It is known to be absent after 8192
/// characters without one. Either change is told once, and after "gone" nothing is told any more.
/// The keys fit the dialog drawn last. Bound: every history of four chunks out of two layouts of
/// the dialog, a move, a dialog with 256 characters after it, and texts of 0, 1 and 255; then
/// texts around 8192, and ten moves.
#[test]
fn the_dialog_is_up_until_output_moves_past_it() {
    let events = [
        Drawn::Dialog(true),
        Drawn::Dialog(false),
        Drawn::Moved,
        Drawn::Both(256),
        Drawn::Text(0),
        Drawn::Text(1),
        Drawn::Text(255),
    ];
    let mut histories: Vec<Vec<Drawn>> = (0..events.len().pow(4))
        .map(|code| (0..4).map(|at| events[code / events.len().pow(at) % events.len()]).collect())
        .collect();
    for last in [Drawn::Text(0), Drawn::Text(1), Drawn::Dialog(true)] {
        histories.push(vec![Drawn::Text(8_191), last, Drawn::Text(1), Drawn::Dialog(true)]);
        histories.push(vec![Drawn::Text(8_192), last]);
    }
    histories.push([vec![Drawn::Dialog(false)], vec![Drawn::Moved; 10]].concat());
    histories.push(vec![Drawn::Both(255), Drawn::Text(0), Drawn::Text(1)]);
    for history in &histories {
        let mut detector = TrustPromptDetector::default();
        let mut told = vec![];
        let mut want: Vec<Option<bool>> = vec![];
        for (at, drawn) in history.iter().enumerate() {
            told.push(detector.feed(&bytes(*drawn)));
            let past = &history[..=at];
            let dialog = |d: &Drawn| matches!(d, Drawn::Dialog(_) | Drawn::Both(_));
            let up = past.iter().any(dialog);
            let drawn_at = past.iter().rposition(|d| dialog(d) || up && *d == Drawn::Moved);
            // A move before any dialog is thirty characters like others.
            let count = |d: &Drawn| match d {
                Drawn::Text(n) | Drawn::Both(n) => *n,
                Drawn::Moved if !up => 30,
                _ => 0,
            };
            let after: usize = past[drawn_at.unwrap_or(0)..].iter().map(count).sum();
            let state = match (up, after) {
                (true, ..=255) => Some(true),
                (false, ..=8_191) => None,
                _ => Some(false),
            };
            let before = want.iter().rev().find_map(|w| *w);
            let spent = before == Some(false);
            want.push(state.filter(|s| !spent && Some(*s) != before));
        }
        assert_eq!(told, want, "{history:?}");
        let seen = told.iter().position(|t| *t == Some(false)).map_or(history.len(), |at| at + 1);
        let keys = history[..seen].iter().rev().find_map(|d| match d {
            Drawn::Dialog(true) | Drawn::Both(_) => Some(ACCEPT_SELECTED),
            Drawn::Dialog(false) => Some(ACCEPT_BELOW),
            Drawn::Text(_) | Drawn::Moved => None,
        });
        assert_eq!(detector.accept_keys(), keys.unwrap_or(DEFAULT_ACCEPT), "{history:?}");
    }
    searched(histories.len());
}

/// No escape sequence and no cut between two chunks hides the dialog. Bound: each kind of
/// sequence at every place of the dialog, and a cut at every byte of the sequence and around it.
#[test]
fn escape_sequences_and_cuts_do_not_hide_the_dialog() {
    let sequences: [&[u8]; 9] = [
        b"\x1b[1;31m",
        b"\x1b[?25l",
        b"\x1b]0;No, exit\x07",
        b"\x1b]8;;http://x\x1b\\",
        b"\x1bPq#a\x1b[b\x1b\\",
        b"\x1b(B",
        b"\x1b7",
        b"\x1b\x1b[H",
        b"\x7f \t\r\n",
    ];
    let dialog = bytes(Drawn::Dialog(false));
    let plain = {
        let mut d = TrustPromptDetector::default();
        d.normalize(&dialog);
        d.window
    };
    let mut cases = 0;
    for sequence in sequences {
        for place in 0..=dialog.len() {
            let drawn = [&dialog[..place], sequence, &dialog[place..]].concat();
            for cut in place..=place + sequence.len() {
                cases += 1;
                let mut d = TrustPromptDetector::default();
                let added = d.normalize(&drawn[..cut]) + d.normalize(&drawn[cut..]);
                assert_eq!((&d.window, added), (&plain, plain.len()), "{sequence:?} at {place}");
            }
        }
    }
    searched(cases);
}

/// The keys move the cursor from the marked option onto "Yes" and confirm; with no mark the first
/// option counts as marked. The screen check also wants the question on top and nothing below the
/// options but the key hint of at most 64 characters. Bound: every order of question and options,
/// each mark, every wording, options numbered or not, and every ending; each piece missing once.
#[test]
fn the_keys_reach_yes_from_the_marked_option() {
    let mut cases = 0;
    let footer = |n: usize| format!("Enter to{}", "x".repeat(n - 7));
    let endings = [
        (String::new(), true),
        ("Enter to confirm".into(), true),
        (footer(64), true),
        (footer(65), false),
        ("x".into(), false),
    ];
    let words = [
        (QUESTION, "Yes, I trust this folder "),
        ("Do you trust the files in this folder? ", "Yes, proceed "),
        ("Trust this folder? ", "Yes, I trust this folder "),
        ("Trust this repository? ", "Yes, I trust this repository "),
        (
            "Trust this repository and your home folder? ",
            "Yes, I trust this repository and my home folder ",
        ),
        (
            "Trust every worktree listed in this folder, now or later? ",
            "Yes, trust every listed worktree ",
        ),
    ];
    for (question, accept) in words {
        for (yes_first, marked, numbered) in [true, false]
            .into_iter()
            .flat_map(|y| [None, Some(true), Some(false)].map(|m| (y, m)))
            .flat_map(|(y, m)| [true, false].map(|n| (y, m, n)))
        {
            let option = |yes: bool| {
                let mark = if marked == Some(yes) { "\u{276f} " } else { "  " };
                let number = match (numbered, yes == yes_first) {
                    (false, _) => "",
                    (_, true) => "1. ",
                    (_, false) => "2. ",
                };
                format!("{mark}{number}{}", if yes { accept } else { NO })
            };
            let keys = match (yes_first, marked) {
                (_, Some(true)) | (true, None) => ACCEPT_SELECTED,
                (false, _) => ACCEPT_BELOW,
                (true, Some(false)) => ACCEPT_ABOVE,
            };
            let (first, second) = (option(yes_first), option(!yes_first));
            for (place, (ending, clean)) in (0..3).flat_map(|p| endings.iter().map(move |e| (p, e)))
            {
                cases += 1;
                let mut parts = vec![first.as_str(), second.as_str()];
                parts.insert(place, question);
                let frame = parts.concat() + ending;
                let mut d = TrustPromptDetector::default();
                assert_eq!(d.feed(frame.as_bytes()), Some(true), "{frame}");
                assert_eq!(d.accept_keys(), keys, "{frame}");
                let on_screen = accept_keys_on_screen(frame.as_bytes());
                assert_eq!(on_screen, (place == 0 && *clean).then_some(keys), "{frame}");
            }
            for missing in 0..3 {
                cases += 1;
                let mut parts = vec![question, first.as_str(), second.as_str()];
                parts.remove(missing);
                assert_eq!(accept_keys_on_screen(parts.concat().as_bytes()), None);
            }
        }
    }
    searched(cases);
}
