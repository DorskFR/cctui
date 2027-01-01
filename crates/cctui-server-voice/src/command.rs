//! What is said to the page and to no session: "mute", "unmute" and the words that
//! stop a reply.

use cctui_proto::voice::VoiceCommand;
use unicode_normalization::UnicodeNormalization;

const MUTE: &[&str] = &[
    "mute",
    "muteyourself",
    "mutemyself",
    "muteme",
    "mutemic",
    "mutethemic",
    "mutemymic",
    "mutemicrophone",
    "mutethemicrophone",
    "mutemymicrophone",
    "muet",
    "coupelemicro",
    "coupezlemicro",
    "coupemonmicro",
    "ミュート",
    "ミュートして",
    "ミュートにして",
];

const UNMUTE: &[&str] = &[
    "unmute",
    "unmuteyourself",
    "unmutemyself",
    "unmuteme",
    "unmutemic",
    "unmutethemic",
    "unmutemymic",
    "unmutemicrophone",
    "unmutethemicrophone",
    "unmutemymicrophone",
    "imback",
    "iamback",
    "reactivelemicro",
    "reactivezlemicro",
    "reactivemonmicro",
    "remetslemicro",
    "ミュート解除",
    "ミュート解除して",
    "ミュートを解除",
    "ミュートを解除して",
];

/// What a request may begin with.
const BEFORE: &[&str] =
    &["so", "well", "alright", "then", "and", "just", "sil", "te", "vous", "plait"];
/// Said alone, it takes back whatever is lent.
const LET_GO: &[&str] = &["letgo", "stop", "arrete", "ストップ", "止めて"];

/// Said alone, it asks for a moment and allows nothing.
const WAIT: &[&str] =
    &["wait", "waitaminute", "holdon", "attends", "attendez", "待って", "ちょっと待って", "待った"];

/// "Stop" or "wait", in the plain words an app gets for it even when it may be
/// an echo.
#[must_use]
pub fn waits(text: &str) -> Option<&'static str> {
    let said = plain(text);
    let alone = |words: &'static [&str]| only(&said, words).copied();
    if said.chars().count() > MAX_CHARS { None } else { alone(WAIT).or_else(|| alone(LET_GO)) }
}

/// What is said about an app that can be lent, which goes on to the session all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lend<'a> {
    Take(&'a str),
    /// This app, or all that the session has.
    LetGo(Option<&'a str>),
}

/// `apps`: each app and the names it may be heard as.
///
/// "Take Osprey and open the invoice" begins with it; "let go" and "stop" stand alone.
/// "Don't take Osprey" and "you could take Osprey later" are neither.
pub fn lend<'a>(text: &str, apps: &[(&'a str, &[String])]) -> Option<Lend<'a>> {
    let said = plain(text);
    if said.chars().count() <= MAX_CHARS && only(&said, LET_GO).is_some() {
        return Some(Lend::LetGo(None));
    }
    let words: Vec<String> = text.split_whitespace().map(plain).filter(|w| !w.is_empty()).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let begins = |words: &[&str]| {
        words.iter().take_while(|w| AROUND.contains(w) || BEFORE.contains(w)).count()
    };
    let words = &words[begins(&words)..];
    let words = match words {
        ["can" | "could" | "would", "you", rest @ ..] => &rest[begins(rest)..],
        _ => words,
    };
    let which = |fits: &dyn Fn(&str) -> bool| {
        apps.iter().find(|(_, names)| names.iter().any(|n| fits(n))).map(|(app, _)| *app)
    };
    let named = |w: Option<&&str>| w.and_then(|w| which(&|n| n == *w));
    match words {
        ["take", "the", rest @ ..] | ["take" | "prends", rest @ ..]
            if named(rest.first()).is_some() =>
        {
            named(rest.first()).map(Lend::Take)
        }
        ["let", "go", "of", k, ..]
        | ["let", k, "go", ..]
        | ["give", k, "back", ..]
        | ["give", "back", k, ..]
        | ["lache", k, ..] => named(Some(k)).map(|app| Lend::LetGo(Some(app))),
        // Japanese writes the name and what to do with it as one word.
        [k, rest @ ..] => {
            let app = which(&|n| !n.is_ascii() && k.starts_with(n))?;
            let says = |all: [&str; 2]| all.iter().any(|w| k.contains(w));
            if rest.is_empty() && says(["返して", "離して"]) {
                Some(Lend::LetGo(Some(app)))
            } else {
                says(["使って", "取って"]).then_some(Lend::Take(app))
            }
        }
        [] => None,
    }
}

/// Said around a command without changing it.
const AROUND: &[&str] = &[
    "please",
    "now",
    "ok",
    "okay",
    "hey",
    "uh",
    "um",
    "euh",
    "thanks",
    "thankyou",
    "svp",
    "silteplait",
    "silvousplait",
    "steplait",
    "merci",
    "ください",
    "お願いします",
];

/// Longer than any command, also said twice.
const MAX_CHARS: usize = 60;

/// The command `text` consists of. "Mute the tests" is a message.
pub fn of(text: &str) -> Option<VoiceCommand> {
    let said = plain(text);
    if said.chars().count() > MAX_CHARS {
        return None;
    }
    // A Japanese "unmute" begins with "mute".
    if only(&said, UNMUTE).is_some() {
        Some(VoiceCommand::Unmute)
    } else if only(&said, MUTE).is_some() {
        Some(VoiceCommand::Mute)
    } else {
        None
    }
}

/// Which of `words` there is in `said`, when it is only those and [`AROUND`].
fn only<'a, W: AsRef<str>>(said: &str, words: &'a [W]) -> Option<&'a W> {
    // How far `said` can be read: with no word yet, and with which first one.
    let mut around = vec![false; said.len() + 1];
    let mut first: Vec<Option<usize>> = vec![None; said.len() + 1];
    around[0] = true;
    for at in 0..said.len() {
        if !around[at] && first[at].is_none() {
            continue;
        }
        let rest = &said[at..];
        for a in AROUND.iter().filter(|a| rest.starts_with(**a)) {
            around[at + a.len()] |= around[at];
            first[at + a.len()] = first[at + a.len()].or(first[at]);
        }
        for (n, word) in words.iter().enumerate() {
            let word = word.as_ref();
            if !word.is_empty() && rest.starts_with(word) {
                let word_first = first[at].or(Some(n));
                first[at + word.len()] = first[at + word.len()].or(word_first);
            }
        }
    }
    first[said.len()].map(|n| &words[n])
}

/// More than anybody would list, and longer than any of them.
const MAX_WORDS: usize = 20;
const MAX_WORD_CHARS: usize = 40;

/// A word the user stops a reply with, as they wrote it and as it is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopWord {
    said: String,
    plain: String,
}

impl AsRef<str> for StopWord {
    fn as_ref(&self) -> &str {
        &self.plain
    }
}

/// Letters and digits alone, without case and accents.
pub fn plain(text: &str) -> String {
    text.nfkd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .nfc()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub fn stop_words(written: &[String]) -> Vec<StopWord> {
    written
        .iter()
        .filter(|w| w.chars().count() <= MAX_WORD_CHARS)
        .map(|w| StopWord { said: w.clone(), plain: plain(w) })
        .filter(|w| !w.plain.is_empty())
        .take(MAX_WORDS)
        .collect()
}

/// The stop word `text` consists of, as the user wrote it. "Stop the server" is
/// a message.
pub fn stop<'a>(text: &str, words: &'a [StopWord]) -> Option<&'a str> {
    let said = plain(text);
    if said.chars().count() > MAX_CHARS {
        return None;
    }
    only(&said, words).map(|w| w.said.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_stands_alone() {
        for said in [
            "Mute.",
            "mute",
            "Mute yourself.",
            "Mute, please.",
            "Mute the mic.",
            "Mute. Mute!",
            "Okay, mute.",
            "Coupe le micro.",
            "Muet",
            "ミュート。",
            "ミュートして。",
        ] {
            assert_eq!(of(said), Some(VoiceCommand::Mute), "{said}");
        }
        for said in [
            "Unmute.",
            "Un-mute.",
            "Unmute yourself, please.",
            "I'm back.",
            "I am back.",
            "Unmute. I'm back.",
            "Réactive le micro.",
            "ミュート解除。",
            "ミュートを解除して。",
        ] {
            assert_eq!(of(said), Some(VoiceCommand::Unmute), "{said}");
        }
    }

    #[test]
    fn inside_a_sentence_it_is_a_message() {
        for said in [
            "",
            "Please.",
            "Okay, thanks.",
            "Mute the tests in the pipeline.",
            "Can you mute the notifications?",
            "Unmute the server, please.",
            "I'm back at the office.",
            "The mute button is broken.",
            "Commute.",
            "Coupe le micro du test.",
            "ミュートのテストを直して。",
        ] {
            assert_eq!(of(said), None, "{said}");
        }
        assert_eq!(of(&"mute ".repeat(1000)), None);
    }

    #[test]
    fn an_app_is_asked_for_at_the_beginning() {
        let names = ["osprey", "ospray", "オスプレイ"].map(String::from);
        let other = ["merlin"].map(String::from);
        let apps = [("k", names.as_slice()), ("o", other.as_slice())];
        for said in [
            "Take Osprey.",
            "Take Osprey and open the invoice.",
            "Okay, take the osprey, please.",
            "Can you take Osprey and look at the right screen?",
            "Take ospray.",
            "Prends Osprey et ouvre la facture.",
            "S'il te plaît, prends Osprey.",
            "オスプレイを使ってメールを開いて。",
        ] {
            assert_eq!(lend(said, &apps), Some(Lend::Take("k")), "{said}");
            assert_eq!(lend(said, &apps[1..]), None, "{said}: switched off");
        }
        assert_eq!(lend("Take Merlin.", &apps), Some(Lend::Take("o")));
        for said in ["Let go of Osprey.", "Let Osprey go.", "Give Osprey back.", "Lâche Osprey."] {
            assert_eq!(lend(said, &apps), Some(Lend::LetGo(Some("k"))), "{said}");
        }
        for said in [
            "Let go.",
            "Okay, let go now.",
            "Stop.",
            "Stop, please.",
            "Arrête.",
            "Arrête, s'il te plaît.",
        ] {
            assert_eq!(lend(said, &apps), Some(Lend::LetGo(None)), "{said}");
        }
        for said in [
            "",
            "Don't take Osprey.",
            "I will take Osprey later.",
            "You can say take Osprey and I open it.",
            "Take the kettle.",
            "Osprey is a bird.",
            "Let go of the old plan.",
            "You could take Osprey later.",
            "Can you say what Osprey is?",
            "Let's go.",
            "Stop the server.",
            "Should I take Osprey?",
        ] {
            assert_eq!(lend(said, &apps), None, "{said}");
        }
    }

    #[test]
    fn only_a_word_that_allows_nothing_passes_in_a_fixed_form() {
        for (said, word) in [
            ("Wait!", Some("wait")),
            ("Okay, hold on please.", Some("holdon")),
            ("Attends, attends.", Some("attends")),
            ("待ってください。", Some("待って")),
            ("Stop.", Some("stop")),
            ("Wait, send it.", None),
            ("Yes.", None),
        ] {
            assert_eq!(waits(said), word, "{said}");
        }
    }

    #[test]
    fn politeness_changes_no_command() {
        for said in ["Coupe le micro, s'il te plaît.", "ミュートしてください"] {
            assert_eq!(of(said), Some(VoiceCommand::Mute), "{said}");
        }
        for said in ["Réactive le micro, s'il vous plaît", "ミュート解除してください"]
        {
            assert_eq!(of(said), Some(VoiceCommand::Unmute), "{said}");
        }
        assert_eq!(stop("Arrête, s'il te plaît", &words()), Some("arrête"));
        assert_eq!(stop("待ってください、お願いします。", &words()), Some("待って"));
        assert_eq!(of("Coupe le micro du salon, s'il te plaît"), None);
    }

    fn words() -> Vec<StopWord> {
        let written = ["stop", "wait", "hold on", "arrête", "attends", "ストップ", "待って"];
        stop_words(&written.map(String::from))
    }

    #[test]
    fn a_stop_word_stands_alone_whatever_its_case_accents_and_punctuation() {
        for (said, word) in [
            ("Stop.", "stop"),
            ("STOP!", "stop"),
            ("Stop, stop.", "stop"),
            ("Okay, stop please.", "stop"),
            ("Wait...", "wait"),
            ("Wait, stop.", "wait"),
            ("Hold on.", "hold on"),
            ("Hold-on!", "hold on"),
            ("Arrête.", "arrête"),
            ("ARRÊTE !", "arrête"),
            ("Arrete", "arrête"),
            ("Attends, attends.", "attends"),
            ("ストップ。", "ストップ"),
            ("ストップ、ストップ!", "ストップ"),
            ("ｽﾄｯﾌﾟ", "ストップ"),
            ("待って。", "待って"),
        ] {
            assert_eq!(stop(said, &words()), Some(word), "{said}");
        }
    }

    #[test]
    fn a_sentence_with_a_stop_word_in_it_is_a_message() {
        for said in [
            "",
            "Okay.",
            "Stop the server.",
            "Don't stop.",
            "Nonstop.",
            "Wait for the build.",
            "I'll wait.",
            "Hold on to the old branch.",
            "Arrête le serveur.",
            "N'arrête pas.",
            "Attends la fin des tests.",
            "サーバーをストップして。",
            "ストップウォッチ",
            "ビルドを待って。",
            "待ってください、先に説明して。",
        ] {
            assert_eq!(stop(said, &words()), None, "{said}");
        }
    }

    #[test]
    fn the_list_is_the_users_own_and_bounded() {
        assert_eq!(stop("Stop.", &[]), None, "none listed");
        let own = stop_words(&["Basta!".into(), "  ".into(), "…".into(), "w".repeat(41)]);
        assert_eq!(own.len(), 1);
        assert_eq!(stop("basta", &own), Some("Basta!"));
        assert_eq!(stop_words(&vec!["stop".to_owned(); 100]).len(), 20);
        let many = stop_words(&["a".into(), "aa".into(), "aaa".into()]);
        assert!(stop(&"a".repeat(60), &many).is_some());
        assert_eq!(stop(&format!("{}b", "a".repeat(59)), &many), None, "and it takes no time");
        assert_eq!(stop(&"stop ".repeat(1000), &words()), None);
    }
}
