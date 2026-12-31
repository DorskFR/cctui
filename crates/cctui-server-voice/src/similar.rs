//! How alike two names are when said aloud. Speech models write a name they do
//! not know as other words, joined or split.

use crate::command::plain;

pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substituted = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

/// How a name sounds: its consonants, alike ones as one, and whether it opens
/// with a vowel. Digits a model puts for syllables ("cc2e4") count as those,
/// one at the end as a number.
pub fn sound(word: &str) -> String {
    let c: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        let next = c.get(i + 1).copied().unwrap_or(' ');
        let (code, taken) = match (c[i], next) {
            ('t', 'c') if c.get(i + 2) == Some(&'h') => ("C", 3),
            ('c' | 's', 'h') => ("C", 2),
            ('p', 'h') => ("F", 2),
            ('c', 'e' | 'i' | 'y') | ('s' | 'z', _) => ("S", 1),
            ('g', 'e' | 'i') | ('j', _) => ("J", 1),
            ('c' | 'k' | 'q' | 'g', _) => ("K", 1),
            ('x', _) => ("KS", 1),
            ('d' | 't', _) => ("T", 1),
            ('b' | 'p', _) => ("P", 1),
            ('f' | 'v', _) => ("F", 1),
            ('m', _) | ('n', 'b' | 'p') => ("M", 1),
            ('n', _) => ("N", 1),
            ('l', _) => ("L", 1),
            ('r', _) => ("R", 1),
            ('2' | '8', _) if i + 1 < c.len() => ("T", 1),
            ('4', _) if i + 1 < c.len() => ("FR", 1),
            ('0'..='9', _) => ("#", 1),
            ('a' | 'e' | 'i' | 'o' | 'u' | 'y', _) if i == 0 => ("A", 1),
            _ => ("", 1),
        };
        if code == "#" {
            out.push(c[i]);
        } else if !out.ends_with(code) {
            out.push_str(code);
        }
        i += taken;
    }
    out
}

/// Near enough to ask whether it was meant.
pub const NEAR: u32 = 60;
/// Near enough for a name to be taken for it where little else says so.
pub const CLOSE: u32 = 80;
/// It sounds the same.
pub const SAME: u32 = 90;

fn share(a: &str, b: &str) -> u32 {
    let longest = a.chars().count().max(b.chars().count()).max(1);
    let same = longest - distance(a, b).min(longest);
    u32::try_from(same * 100 / longest).unwrap_or_default()
}

/// How alike two names without spaces are, out of 100: their letters and,
/// where it tells anything, their sound.
pub fn alikeness(heard: &str, name: &str) -> u32 {
    if heard.is_empty() || name.is_empty() {
        return 0;
    }
    let letters = share(heard, name);
    let (a, b) = (sound(heard), sound(name));
    let both = if a.len() < 3 || b.len() < 3 { letters } else { letters.midpoint(share(&a, &b)) };
    // "Supercode" for "Super": more was heard than the name has.
    if name.chars().count() >= 4 && heard.starts_with(name) { both.max(NEAR + 10) } else { both }
}

/// More than is read in the seconds an echo takes.
const LONGEST_READ: usize = 2000;
/// Shorter than this, letters alone tell nothing: "no" is in "now".
const LETTERS_TELL: usize = 8;

/// Whether `heard` is, or begins with, a piece of what was `read` aloud, give or
/// take what a speech model gets wrong. An echo comes first, whatever the user
/// says after it. "Yes, send it" is no piece of "Shall I send it?".
#[must_use]
pub fn echoes(heard: &str, read: &[String]) -> bool {
    let first = heard.split_inclusive(['.', '!', '?', '…', '。', '！', '？']);
    let first = first.map(plain).find(|sentence| !sentence.is_empty()).unwrap_or_default();
    let all: Vec<char> = plain(heard).chars().collect();
    let begins = String::from_iter(&all[..all.len().min(LETTERS_TELL)]);
    let short = |said: &str| said.chars().count() < LETTERS_TELL;
    let is_piece = |said: &str| {
        if short(said) && !unspaced(said) {
            is_words_of(said, read)
        } else {
            is_piece_of(said, read)
        }
    };
    is_piece(&begins)
        || (short(&first) && is_piece(&first))
        || is_piece(&String::from_iter(all))
        || ends_with_piece(heard, read)
}

/// How many words of the user's own may come before an echo.
const WORDS_BEFORE: usize = 3;

/// "Okay" and then the echo. The words of a question are the user's: an answer
/// repeats them.
fn ends_with_piece(heard: &str, read: &[String]) -> bool {
    let ends = ['.', '!', '?', '…', '。', '！', '？'];
    let told = read.iter().flat_map(|line| line.split_inclusive(ends));
    let told: Vec<String> =
        told.filter(|said| !said.ends_with(['?', '？'])).map(str::to_owned).collect();
    let words: Vec<String> = heard
        .split(|c: char| !c.is_alphanumeric())
        .map(plain)
        .filter(|word| !word.is_empty())
        .collect();
    (1..=WORDS_BEFORE.min(words.len())).any(|from| {
        let rest = words[from..].concat();
        rest.chars().count() >= LETTERS_TELL && is_piece_of(&rest, &told)
    })
}

/// One in eight letters, or one in a short word. A "yes" before the words of the
/// question is no mistake of the model's.
fn mistakes(letters: usize) -> usize {
    if letters < 4 { 0 } else { (letters / 8).max(1) }
}

/// Written without spaces between the words.
fn unspaced(text: &str) -> bool {
    text.chars().any(
        |c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{e00}'..='\u{eff}'),
    )
}

fn is_words_of(said: &str, read: &[String]) -> bool {
    let letters = said.chars().count();
    let wrong = usize::from(letters > 4);
    letters > 0
        && read.iter().any(|line| {
            let words: Vec<String> = line
                .split(|c: char| !c.is_alphanumeric())
                .map(plain)
                .filter(|word| !word.is_empty())
                .collect();
            (0..words.len()).any(|from| {
                let mut piece = String::new();
                words[from..].iter().any(|word| {
                    piece.push_str(word);
                    let long = piece.chars().count();
                    long.abs_diff(letters) <= wrong && distance(said, &piece) <= wrong
                })
            })
        })
}

fn is_piece_of(said: &str, read: &[String]) -> bool {
    let said: Vec<char> = said.chars().collect();
    let read: Vec<char> =
        read.iter().flat_map(|line| plain(line).chars().collect::<Vec<_>>()).collect();
    let read = &read[read.len().saturating_sub(LONGEST_READ)..];
    if said.is_empty() || read.is_empty() {
        return false;
    }
    // The least it takes to turn `said` into what ends at each place of `read`.
    let mut row = vec![0; read.len() + 1];
    for (i, a) in said.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, b) in read.iter().enumerate() {
            let substituted = diagonal + usize::from(a != b);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row.into_iter().min().is_some_and(|least| least <= mistakes(said.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_echo_is_a_piece_of_what_was_read() {
        let read = ["The draft is ready.", "Say yes, delete it, and it is gone."].map(String::from);
        for heard in
            ["Yes, delete it.", "yes deleted", "ready. Say yes", "and it is gone", "yes", "YES!"]
        {
            assert!(echoes(heard, &read), "{heard}");
        }
        for heard in ["No, delete the other one.", "Yes, send it.", "no", "ok", ""] {
            assert!(!echoes(heard, &read), "{heard}");
        }
        assert!(!echoes("Yes, delete it.", &[]));
    }

    #[test]
    fn an_echo_is_known_by_its_beginning() {
        for (read, heard) in [
            ("Say: yes, delete it.", "Yes, delete it. Hmm, let me think."),
            ("Say: yes, delete it.", "Yes, delete it hmm let me think"),
            ("Send the mail to Anna.", "Sent the mail to Anna. No no no."),
            ("Say yes or no.", "Yes. Hmm, let me think."),
            ("Dites oui, envoie-le.", "Oui, envoie-le. Attends voir."),
            ("「はい、送信して」と言って。", "はい、送信して。えっと、待って。"),
            ("Say: yes, delete it.", "Hmm. Yes, delete it."),
            ("Say: yes, delete it. Shall I wait?", "Okay yes delete it"),
        ] {
            assert!(echoes(heard, &[read.to_owned()]), "{heard}");
        }
    }

    #[test]
    fn a_short_answer_is_no_piece_of_a_longer_word() {
        for (read, heard) in [
            ("Shall I send it now?", "No."),
            ("I looked at it. Shall I delete it?", "OK."),
            ("Shall I do it today?", "Okay."),
            ("That is all, I hope.", "Nope."),
            ("Shall I send it to Anna?", "Yes, send it to Anna."),
            ("I wrote it. Shall I send it to Anna?", "Yes. Send it to Anna."),
        ] {
            assert!(!echoes(heard, &[read.to_owned()]), "{heard}");
        }
        for heard in ["Send it.", "Sent it.", "Now."] {
            assert!(echoes(heard, &["Shall I send it now?".to_owned()]), "{heard}");
        }
    }

    #[test]
    fn a_misheard_name_is_near_its_own_and_far_from_the_others() {
        for (heard, name, least) in [
            ("supercode", "superclaude", NEAR),
            ("supercode", "super", NEAR),
            ("supercloud", "superclaude", SAME),
            ("supeclod", "superclaude", NEAR),
            ("overload", "overlord", CLOSE),
            ("rome", "home", NEAR),
            ("tombodesk", "tonbodesk", SAME),
        ] {
            let got = alikeness(heard, name);
            assert!(got >= least, "{heard} / {name}: {got}");
        }
        for (heard, name) in [
            ("supercode", "overlord"),
            ("darkmode", "work"),
            ("darkmode", "home"),
            ("banana", "nova"),
            ("english", "home"),
        ] {
            let got = alikeness(heard, name);
            assert!(got < NEAR, "{heard} / {name}: {got}");
        }
    }
}
