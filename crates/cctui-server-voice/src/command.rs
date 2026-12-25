//! "Mute" and "unmute", said to the page and to no session.

use cctui_proto::voice::VoiceCommand;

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

/// Said around a command without changing it.
const AROUND: &[&str] =
    &["please", "now", "ok", "okay", "hey", "uh", "um", "euh", "thanks", "thankyou", "svp"];

/// Longer than any command, also said twice.
const MAX_CHARS: usize = 60;

/// The command `text` consists of. "Mute the tests" is a message.
pub fn of(text: &str) -> Option<VoiceCommand> {
    let said: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'é' | 'è' | 'ê' => 'e',
            c => c,
        })
        .filter(|c| c.is_alphanumeric())
        .collect();
    if said.chars().count() > MAX_CHARS {
        return None;
    }
    // A Japanese "unmute" begins with "mute".
    if only(&said, UNMUTE, false) {
        Some(VoiceCommand::Unmute)
    } else if only(&said, MUTE, false) {
        Some(VoiceCommand::Mute)
    } else {
        None
    }
}

fn only(said: &str, words: &[&str], found: bool) -> bool {
    let after = |all: &[&str], found| {
        all.iter().any(|w| said.strip_prefix(w).is_some_and(|rest| only(rest, words, found)))
    };
    if said.is_empty() { found } else { after(words, true) || after(AROUND, found) }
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
}
