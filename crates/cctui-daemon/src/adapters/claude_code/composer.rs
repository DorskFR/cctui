//! Reading the worker's TUI composer out of a raw PTY frame.
//!
//! Mid-turn a submit has no transcript signal (a queued message is only written
//! once the turn picks it up) and a repaint proves nothing (a busy claude
//! repaints its spinner several times a second). The composer itself is
//! observable: a fresh attach repaints the full screen, and a landed submit
//! leaves the prompt row empty.

/// What a screen frame says about the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerState {
    /// The prompt row is empty (or shows only the placeholder hint): our draft
    /// left the composer, i.e. the submit landed.
    Empty,
    /// The prompt row still holds a draft.
    Holding,
    /// The marked row is an option of a menu (a permission prompt, a question):
    /// an Enter would choose it.
    Menu,
    /// No prompt row in the frame — nothing can be concluded.
    Unknown,
}

/// What to do after probing the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SubmitStep {
    /// The submit landed; stop.
    Done,
    /// The draft is still there; press Enter again.
    Press,
    /// Out of attempts, the screen stopped being readable, or a menu is open:
    /// stop without pressing, so a landed submit can never be doubled and no
    /// option is ever chosen.
    GiveUp,
}

/// Decide the next step of the probe loop. `attempt` is how many Enters have
/// been sent so far (1 after the first), `unknown` how many consecutive
/// unreadable frames we have seen.
pub(super) const fn next_submit_step(
    state: ComposerState,
    attempt: u32,
    unknown: u32,
    max_attempts: u32,
    max_unknown: u32,
) -> SubmitStep {
    match state {
        ComposerState::Empty => SubmitStep::Done,
        ComposerState::Menu => SubmitStep::GiveUp,
        ComposerState::Unknown if unknown >= max_unknown => SubmitStep::GiveUp,
        ComposerState::Unknown | ComposerState::Holding => {
            if attempt >= max_attempts {
                SubmitStep::GiveUp
            } else {
                SubmitStep::Press
            }
        }
    }
}

/// Dim text right behind the prompt sign: what claude writes into its empty input, `Press up to edit
/// queued messages` say, or a next message it suggests. The cursor shows its first letter plain.
/// The rest of something a person began to type is dim too, but does not begin there.
fn without_hints(text: &str) -> String {
    const CURSOR: &str = "\u{1b}[7m";
    const DIM: &str = "\u{1b}[2m";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['❯', '>']) {
        let sign = at + rest[at..].chars().next().map_or(0, char::len_utf8);
        out.push_str(&rest[..sign]);
        rest = &rest[sign..];
        // Blanks and colours may stand between the sign and the hint.
        let mut hint = rest;
        while !hint.starts_with(CURSOR) && !hint.starts_with(DIM) {
            let Some(next) = hint.chars().next() else { break };
            let skip = if next == '\u{1b}' {
                let sequence = hint
                    .strip_prefix("\u{1b}[")
                    .map(|s| s.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';'));
                // A colour, or a move along the row, which claude uses for blanks.
                sequence
                    .filter(|s| s.starts_with(['m', 'C', 'G']))
                    .map(|s| hint.len() - s.len() + 1)
            } else {
                is_blank(next).then(|| next.len_utf8())
            };
            let Some(skip) = skip else { break };
            hint = &hint[skip..];
        }
        let under_cursor = hint.strip_prefix(CURSOR).and_then(|h| {
            let letter = h.chars().next().filter(|c| !c.is_whitespace())?;
            h[letter.len_utf8()..].strip_prefix("\u{1b}[27m")
        });
        let Some(dim) = under_cursor.unwrap_or(hint).strip_prefix(DIM) else { continue };
        let end = [dim.find("\u{1b}[22m"), dim.find("\u{1b}[0m"), dim.find(['\r', '\n'])];
        rest = &dim[end.into_iter().flatten().min().unwrap_or(dim.len())..];
    }
    out + rest
}

const fn is_blank(c: char) -> bool {
    c.is_whitespace() && c != '\r' && c != '\n'
}

/// Whether `frame` ends on a whole picture: claude draws one between the marks of
/// a synchronized update, after clearing the screen. A claude that sends no marks
/// never answers `true`, nor does a picture that is still being drawn.
pub(super) fn is_whole_picture(frame: &[u8]) -> bool {
    const BEGIN: &[u8] = b"\x1b[?2026h";
    const END: &[u8] = b"\x1b[?2026l";
    const CLEAR: &[u8] = b"\x1b[2J";
    let last = |mark: &[u8], within: &[u8]| within.windows(mark.len()).rposition(|w| w == mark);
    let Some(clear) = last(CLEAR, frame) else { return false };
    let cleared_within = last(BEGIN, &frame[..clear]) > last(END, &frame[..clear]);
    cleared_within && last(END, frame) > last(BEGIN, frame) && last(END, frame) > Some(clear)
}

/// Drop ANSI escape sequences so a frame can be matched as text. A repaint may
/// place every row with a cursor-position sequence instead of a newline, so
/// cursor-move and erase-display sequences become newlines — without that the
/// whole screen collapses onto one unsplittable line. A move along the row
/// becomes a blank: claude skips blanks instead of printing them.
pub(super) fn strip_ansi(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = without_hints(&text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        match c {
                            'H' | 'f' | 'J' | 'A' | 'B' | 'E' | 'F' => out.push('\n'),
                            'C' | 'G' => out.push(' '),
                            _ => {}
                        }
                        break;
                    }
                }
            }
            // A charset choice is one character longer.
            Some('(' | ')' | '*' | '+') => {
                chars.next();
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Markers claude substitutes for a large paste or an attached image. They can
/// only be in the composer or in an already-submitted message, so finding one
/// on a continuation row of the prompt box means the draft is still pending.
const ATTACHMENT_MARKERS: [&str; 2] = ["[Pasted text #", "[Image #"];

/// Strip box drawing, trailing padding and the block cursor from a frame row.
fn row_content(line: &str) -> &str {
    line.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '│' | '┃' | '|' | '█' | '▌' | '\u{0}')
    })
}

/// The composer's own row: `> ` or `❯ ` once the box border is gone. The blank
/// may be a no-break space.
fn prompt_row(content: &str) -> Option<&str> {
    let rest = content.strip_prefix('>').or_else(|| content.strip_prefix('❯'))?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) { Some(rest.trim()) } else { None }
}

/// Claude's empty-composer placeholder, rendered inside the prompt row. The
/// quote sets it apart from a message that starts with "Try", and nothing
/// follows it.
fn is_placeholder(draft: &str) -> bool {
    draft.strip_prefix("Try \"").is_some_and(|hint| {
        hint.split_once('"').is_none_or(|(_, after)| after.trim_matches('█').trim().is_empty())
    })
}

/// Key hints claude draws under a menu, in lower case.
const MENU_HINTS: [&str; 3] = ["enter to confirm", "enter to select", "esc to cancel"];

/// The number of a menu row like `2. No`.
fn option_number(row: &str) -> Option<u32> {
    row.split_once(". ")?.0.parse().ok()
}

/// A line above or below the input, `───` or `╭──╮`; it may hold a name.
fn is_border(row: &str) -> bool {
    row.starts_with(['─', '━', '╭', '┌', '╰', '└', '╌'])
        && row.ends_with(['─', '━', '╮', '┐', '╯', '┘', '╌'])
}

/// The rows of the input, first and one past the last: what stands between the last border that a
/// prompt row follows directly and the next one. `None` without the lower border: the frame ends
/// there, or it is no input.
fn input_rows(rows: &[&str]) -> Option<(usize, usize)> {
    let first =
        (1..rows.len()).rev().find(|&i| prompt_row(rows[i]).is_some() && is_border(rows[i - 1]))?;
    let below = rows[first + 1..].iter().position(|row| is_border(row))?;
    Some((first, first + 1 + below))
}

/// Whether an option of a menu is marked: the option before or after it, or a menu's key hint, is
/// on the screen.
fn is_menu(rows: &[&str]) -> bool {
    let Some(idx) = rows.iter().rposition(|row| prompt_row(row).is_some()) else { return false };
    let Some(marked) = prompt_row(rows[idx]).filter(|draft| !draft.is_empty()) else {
        return false;
    };
    let number = option_number(marked);
    let neighbour = |row: &&str| {
        number.zip(option_number(row)).is_some_and(|(marked, other)| marked.abs_diff(other) == 1)
    };
    let mut below = rows[idx + 1..].iter().map(|row| row.to_lowercase());
    rows.iter().any(neighbour) || below.any(|row| MENU_HINTS.iter().any(|hint| row.contains(hint)))
}

fn content_rows(screen: &str) -> Vec<String> {
    let rows = screen.replace('\r', "\n");
    rows.lines().map(row_content).filter(|row| !row.is_empty()).map(str::to_owned).collect()
}

/// The rows of an open menu, its question included.
pub(super) fn menu_text(screen: &str) -> Option<String> {
    let owned = content_rows(screen);
    let rows: Vec<&str> = owned.iter().map(String::as_str).collect();
    let rows = &rows[input_rows(&rows).map_or(0, |(_, end)| end)..];
    let text = || rows.iter().filter(|row| !is_border(row)).copied().collect::<Vec<_>>();
    is_menu(rows).then(|| text().join("\n"))
}

/// Read the composer out of one screen frame. An open question or permission prompt replaces the
/// input and its borders, so a menu is looked for only behind the last input drawn: the frame may
/// hold several repaints, and an answer or a draft may hold numbered lines.
pub(super) fn composer_state(screen: &str) -> ComposerState {
    let owned = content_rows(screen);
    let rows: Vec<&str> = owned.iter().map(String::as_str).collect();
    let input = input_rows(&rows);
    if is_menu(&rows[input.map_or(0, |(_, end)| end)..]) {
        return ComposerState::Menu;
    }
    let (first, held) = match input {
        Some((first, end)) => (first, first + 1 < end),
        None => match rows.iter().rposition(|row| prompt_row(row).is_some()) {
            Some(first) => (first, attachment_below(&rows, first)),
            None => return ComposerState::Unknown,
        },
    };
    let draft = prompt_row(rows[first]).unwrap_or("");
    if held || !(draft.is_empty() || is_placeholder(draft)) {
        return ComposerState::Holding;
    }
    ComposerState::Empty
}

/// A draft whose first line is blank puts its content on the rows below; without a border only an
/// attachment there is surely part of it.
fn attachment_below(rows: &[&str], first: usize) -> bool {
    rows[first + 1..].iter().any(|row| ATTACHMENT_MARKERS.iter().any(|marker| row.contains(marker)))
}

/// The whole of a held draft, to tell it from one that somebody has changed since: a person types
/// at its end. Only its first row where no border shows the end.
pub(super) fn held_draft(screen: &str) -> Option<String> {
    if composer_state(screen) != ComposerState::Holding {
        return None;
    }
    let owned = content_rows(screen);
    let rows: Vec<&str> = owned.iter().map(String::as_str).collect();
    let (first, end) = input_rows(&rows).or_else(|| {
        let first = rows.iter().rposition(|row| prompt_row(row).is_some())?;
        Some((first, first + 1))
    })?;
    Some(rows[first..end].join("\n"))
}

/// Whether `draft` holds words that are neither in `message` nor in the draft seen `first`.
/// Claude swaps pasted text and picture paths for markers, and wraps the rest anew.
pub(super) fn written_in(draft: &str, first: Option<&str>, message: &str) -> bool {
    let dense = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    let part_of = |whole: &str| {
        let mut rest = whole.chars();
        dense(&without_markers(draft)).chars().all(|c| rest.any(|other| other == c))
    };
    let message = dense(message);
    !message.is_empty()
        && !part_of(&message)
        && first.is_none_or(|first| !part_of(&dense(&without_markers(first))))
}

fn without_markers(draft: &str) -> String {
    let mut left = draft.to_owned();
    while let Some(at) = ATTACHMENT_MARKERS.iter().filter_map(|marker| left.find(marker)).min() {
        let end = left[at..].find(']').map_or(left.len(), |len| at + len + 1);
        left.replace_range(at..end, " ");
    }
    left
}

/// Whether a held draft can be `message`: one of its lines begins there, or claude shows a marker
/// for it. What a person types and claude's own suggestions are not.
pub(super) fn is_of(draft: &str, message: &str) -> bool {
    const HEAD: usize = 16;
    let dense = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    if ATTACHMENT_MARKERS.iter().any(|marker| draft.contains(marker)) {
        return true;
    }
    let shown = dense(draft);
    let mut heads = message
        .lines()
        .map(|line| dense(line).chars().take(HEAD).collect::<String>())
        .filter(|head| !head.is_empty())
        .peekable();
    heads.peek().is_none() || heads.any(|head| shown.contains(&head))
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_whole_once_its_last_mark_is_there() {
        let (begin, clear, end) = ("\x1b[?2026h", "\x1b[2J\x1b[H", "\x1b[?2026l");
        let modes = "\x1b[?2004h\x1b[?1000h";
        for whole in [
            [begin, clear, "row", end].concat(),
            [modes, begin, clear, "row", end].concat(),
            [begin, clear, "row", end, modes].concat(),
            [begin, clear, "row", end, begin, "a later line", end].concat(),
        ] {
            assert!(is_whole_picture(whole.as_bytes()), "{whole:?}");
            let cut = whole.rfind(end).unwrap() + end.len() - 1;
            assert!(!is_whole_picture(&whole.as_bytes()[..cut]), "cut: {whole:?}");
        }
        for not in [
            String::new(),
            [clear, "row"].concat(),
            [begin, "one line", end].concat(),
            [begin, "one line", end, clear, "row"].concat(),
            [begin, "one line", end, clear, "row", end].concat(),
            [begin, clear, "row", end, begin].concat(),
            [begin, clear, "row", end, begin, clear, "new row"].concat(),
        ] {
            assert!(!is_whole_picture(not.as_bytes()), "{not:?}");
        }
    }

    #[test]
    fn strip_ansi_removes_csi_and_osc() {
        let raw = b"\x1b[38;5;240mhello\x1b[0m\x1b]0;title\x07 world";
        assert_eq!(strip_ansi(raw), "hello world");
    }

    #[test]
    fn strip_ansi_turns_cursor_placement_into_rows() {
        let raw = b"\x1b[2J\x1b[1;1Hfirst\x1b[2;1Hsecond";
        assert_eq!(
            strip_ansi(raw).lines().filter(|l| !l.is_empty()).collect::<Vec<_>>(),
            ["first", "second"]
        );
    }

    #[test]
    fn a_cursor_placed_repaint_still_finds_the_composer() {
        let raw = b"\x1b[2J\x1b[1;1H\xc2\xb7 Pollinating\xe2\x80\xa6 (2m 53s)\
            \x1b[3;1H\xe2\x94\x82 \xe2\x9d\xaf [Pasted text #7 +3 lines] \xe2\x94\x82";
        assert_eq!(composer_state(&strip_ansi(raw)), ComposerState::Holding);
    }

    #[test]
    fn composer_holding_the_reported_draft() {
        // The frame the owner screenshotted: the paste and image are sitting in
        // the prompt box while the turn spins.
        let screen = "· Pollinating… (2m 53s)\n\
             ╭────────────────────────────────╮\n\
             │ ❯ [Image #6][Pasted text #7 +3 lines]█ │\n\
             ╰────────────────────────────────╯\n";
        assert_eq!(composer_state(screen), ComposerState::Holding);
    }

    #[test]
    fn composer_empty_after_the_submit_queues_the_message() {
        let screen = "· Pollinating… (2m 55s)\n\
             > [Image #6][Pasted text #7 +3 lines]\n\
             ╭────────────────────────────────╮\n\
             │ >                              │\n\
             ╰────────────────────────────────╯\n\
             ? for shortcuts\n";
        assert_eq!(composer_state(screen), ComposerState::Empty);
    }

    #[test]
    fn composer_placeholder_row_is_empty() {
        let screen = "│ > Try \"edit <filepath> to…\" │\n";
        assert_eq!(composer_state(screen), ComposerState::Empty);
    }

    /// Screens recorded from Claude Code 2.1.358 in a terminal of 120 by 40.
    #[test]
    fn recorded_screens_read_as_what_they_are() {
        let read = |raw: &[u8]| composer_state(&strip_ansi(raw));
        assert_eq!(
            read(include_bytes!("fixtures/input_empty_busy_2.1.358.bin")),
            ComposerState::Empty
        );
        for menu in [
            &include_bytes!("fixtures/menu_permission_2.1.358.bin")[..],
            include_bytes!("fixtures/menu_question_2.1.358.bin"),
        ] {
            assert_eq!(read(menu), ComposerState::Menu);
        }
        let draft = |raw: &[u8]| held_draft(&strip_ansi(raw));
        assert_eq!(
            draft(include_bytes!("fixtures/input_draft_2.1.358.bin")).as_deref(),
            Some("❯\u{a0}a draft on top")
        );
        assert_eq!(
            draft(include_bytes!("fixtures/input_draft_quotes_a_list_2.1.358.bin")).as_deref(),
            Some("❯\u{a0}About this:\n> 2. Postgres\nyes, that one")
        );
    }

    /// Recorded with a message queued behind a running answer: the line is empty. Read as a draft,
    /// the message that was just queued looked like one that nobody took.
    #[test]
    fn the_hint_of_a_queue_is_no_draft() {
        let screen = strip_ansi(include_bytes!("fixtures/input_queue_hint_2.1.358.bin"));
        assert_eq!(composer_state(&screen), ComposerState::Empty, "{screen}");
        let line = |typed: &str| strip_ansi(format!("────\n❯\u{a0}{typed}\n────\n").as_bytes());
        for hint in [
            "\u{1b}[7mP\u{1b}[27m\u{1b}[2mress up\u{1b}[22m",
            "\u{1b}[2m\u{1b}[39mPress up\u{1b}[0m",
        ] {
            assert_eq!(composer_state(&line(hint)), ComposerState::Empty, "{hint:?}");
        }
        for typed in
            ["P\u{1b}[7m \u{1b}[27m", "ru\u{1b}[7mn\u{1b}[27m\u{1b}[2m the tests\u{1b}[22m"]
        {
            assert_eq!(composer_state(&line(typed)), ComposerState::Holding, "{typed:?}");
        }
    }

    /// Recorded too: a choice of the agent's quoted, a numbered draft, a long paste.
    #[test]
    fn recorded_drafts_are_no_menus() {
        for raw in [
            &include_bytes!("fixtures/input_quotes_choice_2.1.358.bin")[..],
            include_bytes!("fixtures/input_numbered_2.1.358.bin"),
            include_bytes!("fixtures/input_long_paste_2.1.358.bin"),
        ] {
            assert_eq!(composer_state(&strip_ansi(raw)), ComposerState::Holding);
        }
    }

    /// The agent listed choices, the user quotes one of them.
    #[test]
    fn a_quoted_choice_is_a_draft() {
        let screen = "● 1. SQLite\n  2. Postgres\n  3. Redis\n────\n❯ About this:\n  > 2. Postgres\n  \
             yes, that one\n────\n  ? for shortcuts\n";
        assert_eq!(composer_state(screen), ComposerState::Holding);
        assert!(held_draft(screen).unwrap().ends_with("yes, that one"));
    }

    #[test]
    fn a_message_that_quotes_a_command_after_try_is_a_draft() {
        let screen = "╭───╮\n│ > Try \"npm ci\" first │\n│ then the tests │\n╰───╯\n";
        assert_eq!(composer_state(screen), ComposerState::Holding);
    }

    /// The agent asked two things, the user answers them by number.
    #[test]
    fn numbered_answers_below_a_numbered_list_are_a_draft() {
        let screen = "● Two questions:\n  1. Which colour?\n  2. Which size?\n\n\
             ──────────\n❯ 1. blue\n  2. large\n──────────\n  ? for shortcuts\n";
        assert_eq!(composer_state(screen), ComposerState::Holding);
    }

    #[test]
    fn a_held_draft_changes_with_every_row_of_it() {
        let box_of = |last: &str| format!("────\n❯ line one\n  {last}\n────\n  12% context\n");
        assert_eq!(held_draft(&box_of("line two")).as_deref(), Some("❯ line one\nline two"));
        assert_ne!(held_draft(&box_of("line two")), held_draft(&box_of("line two and I")));
        assert_eq!(held_draft("> line one\n  12% context\n").as_deref(), Some("> line one"));
    }

    #[test]
    fn words_somebody_added_are_told_from_claudes_own_changes() {
        let message = "Look at the failing test\n\nAttached file(s):\n- /tmp/a-long-name.png";
        let first =
            "\u{276f} Look at the failing test\nAttached file(s):\n- /tmp/a-long-\nname.png";
        for (draft, by_hand) in [
            (first, false),
            ("\u{276f} Look at the\nfailing test\nAttached file(s):\n- [Image #6]\u{2588}", false),
            ("\u{276f} [Pasted text #7 +3 lines]", false),
            ("\u{276f} [Pasted text #7 +3 lines] and then", true),
            ("\u{276f} Look at the failing test\nAttached file(s):\n- [Image #6] but wait", true),
            ("\u{276f} No, Look at the failing test", true),
        ] {
            assert_eq!(written_in(draft, Some(first), message), by_hand, "{draft:?}");
        }
        let hinted = "\u{276f} Look at the failing test (ctrl+g)";
        assert!(!written_in(hinted, Some(hinted), message), "it was there from the start");
    }

    #[test]
    fn only_the_message_itself_is_taken_for_it() {
        let message = "Look at the | failing test\n\nAttached file(s):\n- /tmp/a.png";
        assert!(is_of("❯ Look at the\nfailing test", message));
        assert!(is_of("❯ [Pasted text #7 +3 lines]", message));
        assert!(is_of("❯ so far Look at the | failing test", message));
        assert!(!is_of("❯ run the tests", message));
        assert!(!is_of("❯ Press up to edit queued messages", message));
    }

    #[test]
    fn composer_holding_a_draft_whose_first_line_is_blank() {
        let screen = "╭──────╮\n│ >              │\n│ [Pasted text #2 +9 lines] │\n╰──────╯\n";
        assert_eq!(composer_state(screen), ComposerState::Holding);
    }

    #[test]
    fn composer_unknown_without_a_prompt_row() {
        assert_eq!(
            composer_state("· Pollinating… (2m 53s)\n  Read(foo.rs)\n"),
            ComposerState::Unknown
        );
    }

    #[test]
    fn a_frame_of_raw_bytes_is_readable_after_stripping() {
        let raw = b"\x1b[2J\x1b[38;5;240m\xe2\x95\xad\xe2\x94\x80\xe2\x95\xae\x1b[0m\n\
            \x1b[7m\xe2\x94\x82\x1b[0m \xe2\x9d\xaf [Image #6]\x1b[0m \xe2\x94\x82\n";
        assert_eq!(composer_state(&strip_ansi(raw)), ComposerState::Holding);
    }

    #[test]
    fn next_step_stops_on_an_empty_composer() {
        assert_eq!(next_submit_step(ComposerState::Empty, 1, 0, 6, 2), SubmitStep::Done);
        // Even out of attempts, Empty is success, never a give-up.
        assert_eq!(next_submit_step(ComposerState::Empty, 9, 9, 6, 2), SubmitStep::Done);
    }

    #[test]
    fn next_step_re_presses_while_the_draft_is_held() {
        assert_eq!(next_submit_step(ComposerState::Holding, 1, 0, 6, 2), SubmitStep::Press);
        assert_eq!(next_submit_step(ComposerState::Holding, 5, 0, 6, 2), SubmitStep::Press);
        assert_eq!(next_submit_step(ComposerState::Holding, 6, 0, 6, 2), SubmitStep::GiveUp);
    }

    #[test]
    fn next_step_gives_up_on_repeatedly_unreadable_frames() {
        assert_eq!(next_submit_step(ComposerState::Unknown, 1, 1, 6, 2), SubmitStep::Press);
        assert_eq!(next_submit_step(ComposerState::Unknown, 1, 2, 6, 2), SubmitStep::GiveUp);
    }
}
