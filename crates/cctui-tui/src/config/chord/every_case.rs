//! Every key a terminal can report, written and read back, and every way of writing one.

use super::*;
use std::collections::HashMap;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn keys() -> Vec<KeyCode> {
    let mut all: Vec<KeyCode> = (' '..='~').chain(['é', '語']).map(KeyCode::Char).collect();
    all.extend((1..=12).map(KeyCode::F));
    all.extend([
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
    ]);
    all
}

/// What `tui.toml` calls a pressed key names that key again, alone and in a list, and no two keys
/// share a name or a label. Every key above with every mix of ctrl, alt and shift.
#[test]
fn every_pressed_key_has_a_name_that_reads_back() {
    let mut cases = 0;
    let (mut names, mut labels) = (HashMap::new(), HashMap::new());
    for code in keys() {
        for mods in 0..8 {
            cases += 1;
            let mods = KeyModifiers::from_bits_truncate(mods);
            let pressed = Chord::from_event(KeyEvent::new(code, mods));
            let name = pressed.to_string();
            assert_eq!(Chord::parse(&name), Ok(pressed), "{name}");
            assert_eq!(Chord::parse_list(&format!("{name}, {name}")), Ok(vec![pressed; 2]));
            assert_eq!(Chord::from_event(pressed.event()), pressed, "{name}");
            assert_eq!(*names.entry(name.clone()).or_insert(pressed), pressed, "{name}");
            assert_eq!(*labels.entry(pressed.label()).or_insert(pressed), pressed, "{name}");
        }
    }
    searched(cases);
}

/// A chord is found under any spelling of its key and any order and case of its modifiers, by the
/// event a terminal sends for it: `Shift+Tab` as `BackTab` with shift, `ctrl` without a case.
#[test]
fn every_spelling_names_the_key_that_is_pressed() {
    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    let cases = [
        ("G", KeyCode::Char('G'), SHIFT),
        ("shift+g", KeyCode::Char('G'), SHIFT),
        ("SHIFT+G", KeyCode::Char('G'), SHIFT),
        ("g", KeyCode::Char('g'), NONE),
        ("ctrl+c", KeyCode::Char('c'), CTRL),
        ("Ctrl+C", KeyCode::Char('c'), CTRL),
        ("control+c", KeyCode::Char('c'), CTRL),
        ("ctrl+alt+x", KeyCode::Char('x'), CTRL.union(KeyModifiers::ALT)),
        ("meta+ctrl+x", KeyCode::Char('x'), CTRL.union(KeyModifiers::ALT)),
        ("shift+tab", KeyCode::BackTab, SHIFT),
        ("backtab", KeyCode::BackTab, SHIFT),
        ("Shift+BackTab", KeyCode::BackTab, SHIFT),
        ("shift+enter", KeyCode::Enter, SHIFT),
        ("return", KeyCode::Enter, NONE),
        ("escape", KeyCode::Esc, NONE),
        ("Del", KeyCode::Delete, NONE),
        ("ins", KeyCode::Insert, NONE),
        ("PgUp", KeyCode::PageUp, NONE),
        ("pgdn", KeyCode::PageDown, NONE),
        ("F5", KeyCode::F(5), NONE),
        ("+", KeyCode::Char('+'), NONE),
        ("ctrl++", KeyCode::Char('+'), CTRL),
        ("comma", KeyCode::Char(','), NONE),
        ("ctrl+comma", KeyCode::Char(','), CTRL),
        ("shift+space", KeyCode::Char(' '), SHIFT),
        ("-", KeyCode::Char('-'), NONE),
    ];
    for (text, code, mods) in cases {
        let pressed = Chord::from_event(KeyEvent::new(code, mods));
        assert_eq!(Chord::parse(text), Ok(pressed), "{text}");
        assert_eq!(Chord::parse_list(text), Ok(vec![pressed]), "{text}");
    }
    let refused = [
        "",
        "  ",
        ",",
        ", ,",
        "hyper+x",
        "nosuchkey",
        "ctrl+",
        "+x",
        "a+",
        "ctrl+nosuch",
        "f0",
        "f13",
        "shift+1",
        "shift+?",
        "x, nosuchkey",
        "a b",
    ];
    for text in refused {
        assert!(Chord::parse_list(text).is_err(), "{text:?}");
    }
    searched(cases.len() + refused.len());
}

/// `a-f` is every character from the first to the last of one kind: digits, small or capital
/// letters, upwards. Every pair of these ends. A digit chord carries its place, from 0.
#[test]
fn a_range_is_one_kind_upwards() {
    let ends = ['0', '1', '9', 'a', 'b', 'z', 'A', 'B', 'Z', '-', '?', 'é'];
    for from in ends {
        for to in ends {
            let kinds = ["0123456789", "abcdefghijklmnopqrstuvwxyz", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"];
            let want = kinds.iter().find_map(|kind| {
                let (from, to) = (kind.find(from)?, kind.find(to)?);
                (from < to).then(|| kind[from..=to].chars().collect::<Vec<_>>())
            });
            let got = Chord::parse_list(&format!("{from}-{to}")).ok();
            let got = got.map(|chords| {
                let char_of = |c: &Chord| match c.code {
                    KeyCode::Char(c) => c,
                    other => panic!("{other:?} in a range"),
                };
                chords.iter().map(char_of).collect()
            });
            assert_eq!(got, want, "{from}-{to}");
        }
    }
    for code in keys() {
        let want = match code {
            KeyCode::Char(c) => "123456789".find(c),
            _ => None,
        };
        assert_eq!(Chord::new(code, KeyModifiers::NONE).digit(), want, "{code:?}");
    }
    searched(ends.len() * ends.len() + keys().len());
}
