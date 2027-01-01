//! Who gets what the user says when one voice conversation covers several
//! sessions: names and switching, taking a message back, and the answers of
//! the other sessions waiting to be heard.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use crate::mainline::squash;
use crate::question::{Ask, CHOICES, Call, Question, Reply, Step, TIMES, mean, step, sure, which};
use crate::similar::{CLOSE, NEAR, SAME, alikeness, distance, sound};

const SPOKEN_WORDS: usize = 6;
const LISTED: usize = 5;
/// Longest run of words tried as a name.
const NAME_WORDS: usize = 6;
/// What a session that got a message by mistake is told: stopping its turn
/// could cut work the message had nothing to do with.
const TAKEN_BACK: &str =
    "Ignore my previous message: it was meant for another session. Do not act on it or answer it.";

/// Said before a command without changing it.
const LEAD: &[&[&str]] = &[
    &["please"],
    &["okay"],
    &["ok"],
    &["now"],
    &["so"],
    &["and"],
    &["oh"],
    &["oops"],
    &["hey"],
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
    &["can", "i"],
    &["could", "i"],
    &["est", "ce", "que", "je", "peux"],
    &["i", "want", "to"],
    &["i", "d", "like", "to"],
    &["i", "would", "like", "to"],
    &["let", "me"],
    &["let", "s"],
    &["on"],
    &["je", "veux"],
    &["je", "voudrais"],
    &["tu", "peux"],
    &["peux", "tu"],
];
/// Hesitations are no words.
const FILLERS: &[&str] = &["um", "uh", "er", "erm", "hmm", "euh"];
/// Said after a name without changing the command.
const TAIL: &[&[&str]] = &[
    &["please"],
    &["now"],
    &["one"],
    &["session"],
    &["s", "il", "te", "plait"],
    &["s", "il", "vous", "plait"],
];
/// Clear enough that a name nobody has is a mistake, not a message.
const SWITCH_ONLY: &[&[&str]] =
    &[&["switch", "over", "to"], &["switch", "back", "to"], &["switch", "to"], &["switch"]];
const SWITCH: &[&[&str]] = &[
    &["switch"],
    &["switch", "over", "to"],
    &["switch", "back", "to"],
    &["switch", "to"],
    &["go", "back", "to"],
    &["go", "over", "to"],
    &["go", "to"],
    &["back", "to"],
    &["talk", "to"],
    &["speak", "to"],
    &["speak", "with"],
    &["talk", "with"],
    &["change", "to"],
    &["over", "to"],
    &["connect", "me", "to"],
    &["connect", "me", "with"],
    &["retour", "a"],
    &["retour", "sur"],
    &["passer", "a"],
    &["passer", "sur"],
    &["parle", "avec"],
    &["parler", "avec"],
    &["bascule", "sur"],
    &["bascule", "vers"],
    &["passe", "a"],
    &["passe", "moi"],
    &["passe", "au"],
    &["passe", "sur"],
    &["va", "sur"],
    &["va", "a"],
    &["retourne", "sur"],
    &["retourne", "a"],
    &["reviens", "a"],
    &["reviens", "sur"],
    &["parle", "a"],
    &["parle", "au"],
    &["parler", "a"],
    &["parler", "au"],
];
const ASK: &[&[&str]] = &[
    &["ask"],
    &["tell"],
    &["demande", "a"],
    &["demande", "au"],
    &["demander", "a"],
    &["dis", "a"],
    &["dis", "au"],
];
/// What follows a name in "ask X …"; anything else means the name was only
/// the start of something else ("tell the router component …").
const ASKED: &[&str] = &[
    "about", "and", "are", "can", "did", "do", "does", "for", "has", "have", "how", "i", "if",
    "is", "it", "my", "not", "please", "that", "the", "there", "they", "to", "we", "what", "when",
    "where", "whether", "which", "who", "why", "combien", "comment", "d", "de", "est", "ou",
    "pourquoi", "qu", "quand", "que", "quel", "quelle", "quels", "quelles", "s", "si",
];
/// What opens a request right after a short name, without a pause: likely
/// enough to ask, never to send.
const REQUEST: &[&[&str]] = &[
    &["what"],
    &["how"],
    &["when"],
    &["where"],
    &["why"],
    &["who"],
    &["tell"],
    &["show"],
    &["read"],
    &["give"],
    &["stop"],
    &["yes"],
    &["no"],
    &["yeah"],
    &["okay"],
    &["please"],
    &["run"],
    &["open"],
    &["check"],
    &["are", "you"],
    &["can", "you"],
    &["could", "you"],
    &["did", "you"],
    &["do", "you"],
    &["have", "you"],
    &["is", "the"],
    &["is", "it"],
    &["is", "that"],
    &["is", "this"],
    &["is", "everything"],
    &["est", "ce"],
    &["tu", "peux"],
    &["peux", "tu"],
    &["dis", "moi"],
    &["montre"],
    &["lis"],
    &["arrete"],
    &["combien"],
    &["comment"],
    &["pourquoi"],
    &["quand"],
    &["did"],
    &["do"],
    &["does"],
    &["i"],
    &["restart"],
    &["start"],
    &["delete"],
    &["remove"],
    &["push"],
    &["pull"],
    &["commit"],
    &["merge"],
    &["deploy"],
    &["release"],
    &["fix"],
    &["make"],
    &["add"],
    &["write"],
    &["go"],
    &["continue"],
    &["finish"],
    &["cancel"],
    &["wait"],
    &["try"],
    &["send"],
    &["use"],
    &["look"],
    &["find"],
    &["list"],
    &["close"],
    &["thanks"],
    &["lance"],
    &["fais"],
    &["supprime"],
    &["relance"],
    &["continue"],
    &["regarde"],
    &["ouvre"],
    &["ferme"],
    &["on", "a"],
    &["on", "va"],
    &["on", "peut"],
    &["on", "doit"],
    &["tu"],
    &["ca"],
    &["we"],
    &["you"],
    &["my"],
    &["our"],
    &["your"],
    &["the"],
    &["there"],
    &["remind"],
    &["buy"],
    &["let"],
    &["call"],
    &["tell"],
    &["je"],
    &["j"],
    &["il"],
    &["le"],
    &["la"],
    &["les"],
    &["mon"],
    &["ma"],
    &["rappelle"],
];
/// Names that are also words a sentence begins with: only what follows tells
/// whether someone is called. Any other name at the start is a call.
const OPENERS: &[&str] = &[
    "work", "home", "open", "test", "tests", "check", "build", "run", "show", "next", "start",
    "review", "plan", "page", "main", "help", "code", "design", "photos", "music", "house",
    "office", "maison", "travail", "bureau", "super", "top", "parfait",
];
/// Of these, those that praise: a request may follow without calling anyone.
const PRAISE: &[&str] = &["super", "top", "parfait"];
/// After an everyday word they go on with a sentence: "main is …", "check the …".
const TELLING: &[&str] = &[
    "the", "my", "our", "your", "i", "you", "we", "there", "is", "does", "le", "la", "les", "mon",
    "ma", "je", "j", "il", "tu", "ca", "on",
];
/// They follow an everyday word as part of one thing: "home page", "work laptop".
const PLAIN_AFTER: &[&str] = &[
    "address",
    "alone",
    "area",
    "assistant",
    "automation",
    "backwards",
    "bar",
    "book",
    "button",
    "calls",
    "cinema",
    "clothes",
    "colleague",
    "colleagues",
    "cooked",
    "cooking",
    "delivery",
    "desk",
    "directory",
    "email",
    "emails",
    "environment",
    "experience",
    "folder",
    "game",
    "grown",
    "hard",
    "harder",
    "hours",
    "icon",
    "improvement",
    "insurance",
    "internet",
    "key",
    "laptop",
    "life",
    "link",
    "loan",
    "logo",
    "made",
    "meeting",
    "meetings",
    "menu",
    "network",
    "office",
    "owner",
    "owners",
    "page",
    "phone",
    "place",
    "remedy",
    "row",
    "run",
    "schedule",
    "screen",
    "screens",
    "server",
    "shift",
    "smarter",
    "sweet",
    "tab",
    "team",
    "theater",
    "theatre",
    "time",
    "towards",
    "trip",
    "video",
    "view",
    "week",
    "wifi",
];
/// Whoever is named right after these gets what follows.
const GIVES: &[&str] = &[
    "ask", "tell", "give", "send", "remind", "warn", "inform", "notify", "message", "text",
    "previens", "prevenir", "informe", "avertis",
];
/// Everyday words a letter away from likely names: no misheard ones.
const EVERYDAY: &[&str] = &[
    "some", "come", "done", "none", "more", "same", "fine", "words", "here", "have", "how", "hold",
    "nope", "now", "not", "nice", "never", "when", "what", "with", "would", "want", "whoa", "wow",
    "hmm", "non", "nous", "vous", "voila", "note", "sure", "thanks", "sorry", "actually", "also",
    "first", "then", "well", "please", "wait", "right", "okay", "alors", "merci", "worse", "worth",
];
const EVERYONE: &[&str] = &["everyone", "everybody", "all", "tous"];
/// What is said around the name when one corrects who was meant.
const AROUND: &[&str] = &[
    "not", "you", "for", "was", "it", "that", "i", "im", "m", "talking", "speaking", "to", "with",
    "meant", "mean", "sorry", "no", "non", "pas", "toi", "c", "etait", "pour", "je", "parlais",
    "a", "avec", "voulais", "dire", "actually", "wait", "oops", "pardon", "the", "session", "said",
    "instead", "send", "envoie", "give", "this", "s", "one", "yes", "yeah", "yep", "oui", "plutot",
    "ai", "dit",
];
/// Said to someone along with the name, before or after it.
const GREETS: &[&str] = &[
    "hey", "hi", "hello", "ok", "okay", "and", "so", "et", "yes", "yeah", "yep", "oui", "thank",
    "thanks", "merci", "salut", "bonjour", "bravo", "alright", "right", "no", "non", "wait",
    "actually", "please", "well", "look", "listen", "oh", "bon", "he", "alors", "dis", "toi",
    "sorry", "pardon", "for", "pour", "in", "now", "then", "but", "mais",
];
/// Of these nothing but a name follows.
const HAILS: &[&str] = &["hey", "hi", "hello", "thanks", "merci", "salut", "bonjour"];
/// Of these the message is for whoever is named with them.
const AGREES: &[&str] = &["yes", "yeah", "yep", "oui"];
/// After a name they tell of it.
const TELLS_OF: &[&str] = &[
    "said", "says", "is", "was", "has", "had", "thinks", "wants", "did", "does", "a", "est",
    "etait", "dit", "va",
];
/// Something is handed "to" or "for" someone.
const HANDS: &[&str] = &["send", "give", "pass", "forward", "envoie", "donne"];
/// Before "for" and a name: "this is for", "a question for".
const MEANS: &[&str] = &[
    "s",
    "is",
    "est",
    "thats",
    "this",
    "that",
    "question",
    "message",
    "something",
    "note",
    "thing",
];
/// A name after these is refused.
const REFUSES: &[&str] = &["not", "pas", "don", "isn", "wasn"];
/// Said around a refused name, besides [`AROUND`].
const BETWEEN: &[&str] =
    &["is", "est", "ce", "n", "t", "do", "at", "all", "du", "tout", "or", "ou", "nor", "ni"];
const CORRECTS: &[&str] = &["no", "non", "pas", "not", "sorry", "pardon", "oops"];
/// What follows a name when the session is spoken to without a pause.
const SPOKEN_TO: &[&[&str]] = &[
    &["can", "you"],
    &["could", "you"],
    &["are", "you"],
    &["did", "you"],
    &["do", "you"],
    &["have", "you"],
    &["tu", "peux"],
    &["peux", "tu"],
    &["est", "ce", "que", "tu"],
];
const WRONG: &[&[&str]] = &[
    &["wrong", "session"],
    &["wrong", "one"],
    &["mauvaise", "session"],
    &["pas", "la", "bonne", "session"],
];
const MEANT: &[&[&str]] = &[
    &["i", "meant"],
    &["that", "was", "for"],
    &["that", "was", "meant", "for"],
    &["it", "was", "for"],
    &["it", "was", "meant", "for"],
    &["send", "it", "to"],
    &["send", "that", "to"],
    &["c", "etait", "pour"],
    &["je", "voulais", "dire"],
];
/// Plain enough to correct without a "no" before it.
const MEANT_FOR: &[&[&str]] =
    &[&["that", "was", "meant", "for"], &["it", "was", "meant", "for"], &["c", "etait", "pour"]];
const BACK: &[&str] = &["go back", "switch back", "reviens", "retour"];
/// Said by habit, or heard where nothing was said, after a finished command.
const ECHOED: &[&str] = &["yeah", "yep", "ok", "okay", "thanks", "thank", "you", "please", "merci"];
const NEXT: &[&str] = &["next", "next one", "next answer", "suivant", "suivante"];
const ANSWERS: &[&str] = &[
    "any answers",
    "any answer",
    "who is waiting",
    "who s waiting",
    "who has an answer",
    "des reponses",
    "qui attend",
];
const WHO: &[&str] = &[
    "who am i talking to",
    "who am i speaking to",
    "who is this",
    "who is listening",
    "who s listening",
    "where am i",
    "a qui je parle",
    "a qui est ce que je parle",
    "qui m ecoute",
];
const LIST: &[&str] = &[
    "list sessions",
    "list the sessions",
    "list my sessions",
    "which sessions are there",
    "what sessions are there",
    "liste les sessions",
    "quelles sessions",
];
/// An answer made of these words only.
const YES: &[&str] = &[
    "yes", "yeah", "yep", "yup", "correct", "right", "sure", "ok", "okay", "oui", "ouais", "ahead",
    "send", "envoie",
];
/// They ask for all of it to be sent.
const SEND: &[&str] = &["send", "envoie"];
const NO: &[&str] = &["no", "nope", "nah", "non"];
/// Said along with either.
const POLITE: &[&str] = &[
    "please", "do", "that", "it", "go", "thanks", "thank", "you", "merci", "for", "s", "il", "te",
    "plait",
];
/// "Ask me …", "tell the user …" name no session.
const NOBODY: &[&str] = &[
    "me",
    "him",
    "her",
    "them",
    "it",
    "us",
    "you",
    "yourself",
    "everyone",
    "everybody",
    "someone",
    "somebody",
    "people",
    "users",
    "the",
    "my",
    "your",
    "that",
    "this",
    "if",
    "for",
    "about",
    "to",
    "l",
    "la",
    "le",
    "les",
    "moi",
    "lui",
    "nous",
    "question",
    "questions",
];
/// Longest run of words tried as a misheard name.
const SOUND_WORDS: usize = 4;
const CANCEL: &[&[&str]] = &[
    &["cancel"],
    &["never", "mind"],
    &["nevermind"],
    &["forget", "it"],
    &["annule"],
    &["laisse", "tomber"],
];
/// "Don't send it", in these words only.
const UNSENT: &[&str] = &[
    "no", "non", "don", "t", "do", "not", "send", "it", "that", "please", "ne", "n", "l", "la",
    "envoie", "pas",
];
/// At the end of a message they take it all back.
const DROPPED: &[&[&str]] = &[&["never", "mind"], &["nevermind"], &["laisse", "tomber"]];
const ARTICLES: &[&str] = &["the", "session", "la", "le", "l", "to"];
/// Never a name on their own: too common at the start of a message.
const COMMON: &[&str] = &[
    "a", "actually", "all", "also", "and", "are", "at", "but", "can", "do", "first", "fix", "for",
    "good", "great", "he", "hello", "her", "hey", "hi", "him", "i", "if", "in", "is", "it", "me",
    "my", "new", "no", "not", "now", "of", "ok", "okay", "on", "or", "please", "right", "she",
    "so", "sorry", "sure", "thanks", "that", "the", "them", "then", "there", "they", "this", "to",
    "two", "us", "wait", "we", "well", "with", "yes", "you", "your", "alors", "bon", "de", "des",
    "du", "et", "la", "le", "les", "moi", "non", "oui", "un", "une",
];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Named {
    pub id: String,
    pub name: String,
    /// A helper another open session started: looked for by name last.
    pub helper: bool,
}

/// What to do with a message the user said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Send `text` to the session in focus, after moving to it if `moved`.
    Send { text: String, moved: bool },
    /// The focus moved and there is nothing to send.
    Moved,
    /// `text` goes to the session in focus, and `from` is told to ignore it.
    TakenBack { from: String, note: String, text: String },
    /// Nothing for a session; `understood` tells a command from a miss.
    Say { line: String, understood: bool },
    /// Read the oldest waiting answer.
    Next,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Waiting {
    pub from: Named,
    pub text: String,
}

/// How many of the words `heard` starts with are one of `phrases`.
fn starts(heard: &[&str], phrases: &[&[&str]]) -> usize {
    phrases.iter().filter(|p| heard.starts_with(p)).map(|p| p.len()).max().unwrap_or(0)
}

/// The same, as often as they follow each other.
fn run_of(heard: &[&str], phrases: &[&[&str]]) -> usize {
    let mut n = 0;
    loop {
        match starts(&heard[n..], phrases) {
            0 => return n,
            more => n += more,
        }
    }
}

pub type SharedDesk = Arc<Mutex<Desk>>;

/// What one connection of a call leaves to the next, see [`Desk::leave`].
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Left {
    known: Vec<Named>,
    waiting: VecDeque<Waiting>,
    unannounced: VecDeque<Named>,
    drafts: HashMap<String, String>,
    begun: HashMap<String, String>,
    hushed: HashMap<String, String>,
    hinted: bool,
}

#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct Desk {
    /// Off when the conversation is with one session only, which gets
    /// everything.
    several: bool,
    /// The user named the sessions: nobody else can be called, and answers wait
    /// without a word, as the browser shows them.
    fixed: bool,
    focus: Named,
    previous: Option<Named>,
    roster: Vec<Named>,
    /// Every open session under its full title, when the user calls some of
    /// them by a short name.
    open: Vec<Named>,
    /// Sessions spoken with in this conversation, whose answers matter.
    known: Vec<Named>,
    last_sent: Option<(Named, String)>,
    /// It was held back with a "no", so its session never got it.
    held_back: bool,
    /// Spoke up just now: what the user says next is an answer to it.
    answering: Option<String>,
    question: Option<Question>,
    /// How many times one was asked.
    asks: u64,
    /// Questions already asked about what is being sent.
    asked: u8,
    /// To be said once the talk is where it goes: what was not sent.
    note: Option<String>,
    /// The last answer of each session out of focus, until its turn ends.
    drafts: HashMap<String, String>,
    /// The prompt that began the running turn of each session, empty when it
    /// was not heard here.
    begun: HashMap<String, String>,
    /// Told to ignore a message, which is kept here: what they answer to that
    /// is no news.
    hushed: HashMap<String, String>,
    waiting: VecDeque<Waiting>,
    unannounced: VecDeque<Named>,
    hinted: bool,
    voices: Vec<String>,
    given: HashMap<String, Option<String>>,
    /// Misheard names the user confirmed, by session.
    learned: HashMap<String, String>,
    /// The user wants the last message sent although it closes a question.
    closing: bool,
}

const fn fold(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' | 'á' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' | 'í' => 'i',
        'ô' | 'ö' | 'ó' => 'o',
        'ù' | 'û' | 'ü' | 'ú' => 'u',
        'ç' => 'c',
        c => c,
    }
}

/// The words of `text`, each with the byte where it ends.
fn words(text: &str) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    let mut open = false;
    for (at, c) in text.char_indices() {
        if c.is_alphanumeric() {
            if !open {
                out.push((String::new(), at));
                open = true;
            }
            if let Some((word, end)) = out.last_mut() {
                word.extend(c.to_lowercase().map(fold));
                *end = at + c.len_utf8();
            }
        } else {
            open = false;
        }
    }
    out
}

/// A message, and its words without the hesitations.
struct Said<'a> {
    text: &'a str,
    heard: Vec<&'a str>,
    ends: Vec<usize>,
}

impl<'a> Said<'a> {
    fn new(text: &'a str, words: &'a [(String, usize)]) -> Self {
        let heard = words.iter().map(|(w, _)| w.as_str()).collect();
        Self { text, heard, ends: words.iter().map(|(_, end)| *end).collect() }
    }

    /// What was said after the first `n` words, if anything.
    fn after(&self, n: usize) -> Option<String> {
        let rest = self.text.get(self.ends[n - 1]..)?;
        let rest = rest.trim_start_matches(|c: char| !c.is_alphanumeric());
        (!rest.is_empty()).then(|| rest.to_owned())
    }

    /// What a finished switch leaves for the session: nothing where only
    /// habitual words follow, and no "and ask".
    fn told_after(&self, n: usize) -> Option<String> {
        let rest = &self.heard[n..];
        if rest.iter().all(|w| ECHOED.contains(w)) {
            return None;
        }
        let word = |i: usize, of: &[&str]| usize::from(rest.get(i).is_some_and(|w| of.contains(w)));
        let and = word(0, &["and", "et"]);
        let ask = and * word(1, &["ask", "tell"]);
        self.after(n + and + ask + ask * word(2, &["it", "them"]))
    }

    /// Taken back in the same breath: "…, never mind", "… actually never mind".
    fn dropped(&self) -> bool {
        DROPPED.iter().filter(|p| self.heard.ends_with(p)).any(|p| {
            let n = self.heard.len() - p.len();
            n > 0
                && (self.pause_after(n)
                    || matches!(self.heard[n - 1], "actually" | "no" | "wait" | "oh" | "non"))
        })
    }

    /// A sentence ends there.
    fn stop_after(&self, n: usize) -> bool {
        n > 0 && self.text[self.ends[n - 1]..].starts_with(['.', ':', ';', '!', '?', '…'])
    }

    /// How many words from `from` on come before the next pause.
    fn clause(&self, from: usize) -> usize {
        let pause = |n: &usize| self.pause_after(*n) || self.stop_after(*n);
        (from + 1..self.heard.len()).find(pause).unwrap_or(self.heard.len()) - from
    }

    fn pause_after(&self, n: usize) -> bool {
        n > 0 && self.text[self.ends[n - 1]..].starts_with([',', '.', ':', ';'])
    }
}

fn digit(word: &str) -> &str {
    const NUMBERS: [&str; 9] =
        ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
    const DIGITS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
    if word == "too" {
        return "2";
    }
    NUMBERS.iter().position(|n| *n == word).map_or(word, |i| DIGITS[i])
}

/// Speech models misspell names: longer words may be further off.
fn alike(heard: &str, word: &str) -> bool {
    let (heard, word) = (digit(heard), digit(word));
    let slack = match heard.chars().count().min(word.chars().count()) {
        0..=4 => 0,
        5..=7 => 1,
        _ => 2,
    };
    heard == word || (slack > 0 && distance(heard, word) <= slack)
}

/// Whether every word heard is in the name, two of them possibly being one of
/// its words cut in half ("back log").
fn named_by(heard: &[&str], name: &[String]) -> bool {
    let mut i = 0;
    while i < heard.len() {
        if name.iter().any(|w| alike(heard[i], w)) {
            i += 1;
        } else if i + 1 < heard.len()
            && name.iter().any(|w| alike(&format!("{}{}", heard[i], heard[i + 1]), w))
        {
            i += 2;
        } else {
            return false;
        }
    }
    true
}

/// Whether part of `name` sounds like `heard`, short sounds being like
/// anything.
fn sounds_like(heard: &str, name: &[String]) -> bool {
    let heard = sound(heard);
    heard.len() >= 3 && (1..=3).any(|n| name.windows(n).any(|w| sound(&spelled(w)) == heard))
}

/// How much `heard` sounds like some words of `name` in a row, joined.
fn likeness_of(heard: &str, name: &[String]) -> u32 {
    let runs = (1..=SOUND_WORDS).flat_map(|n| name.windows(n));
    let of = |run: &[String]| {
        let run = spelled(run);
        // "The" or "app" of a title is nobody's name.
        if run.len() < 3 || (run.len() < 4 && name.len() > 1) { 0 } else { alikeness(heard, &run) }
    };
    runs.map(of).max().unwrap_or(0)
}

fn spelled<S: AsRef<str>>(words: &[S]) -> String {
    words.iter().map(|w| digit(w.as_ref())).collect()
}

fn only(heard: &[&str], of: &[&str]) -> bool {
    heard.iter().any(|w| of.contains(w))
        && heard.iter().all(|w| of.contains(w) || POLITE.contains(w))
}

/// Whether all that is said is not to send it.
fn never(heard: &[&str]) -> bool {
    let idle = |w: &&str| [NO, POLITE, GREETS].iter().any(|of| of.contains(w));
    let cancel = CANCEL.iter().any(|p| {
        let at = heard.windows(p.len()).position(|w| w == *p);
        at.is_some_and(|at| heard[..at].iter().chain(&heard[at + p.len()..]).all(idle))
    });
    let unsent = heard.iter().all(|w| UNSENT.contains(w))
        && heard.iter().any(|w| SEND.contains(w))
        && heard.iter().any(|w| matches!(*w, "don" | "not" | "pas"));
    cancel || unsent
}

fn name_words(name: &str) -> Vec<String> {
    words(name).into_iter().map(|(w, _)| w).collect()
}

/// A session name as said aloud: its first words, no asides.
#[must_use]
pub fn spoken_name(name: &str) -> String {
    let plain = name.split(['(', '[']).next().unwrap_or_default();
    let short: Vec<&str> = plain.split_whitespace().take(SPOKEN_WORDS).collect();
    let short = short.join(" ");
    let short = short.trim_end_matches(|c: char| !c.is_alphanumeric());
    if short.is_empty() { "this session".to_owned() } else { short.to_owned() }
}

/// Whether `heard`, which names `to`, may as well be about something else:
/// "the router", or a single word from the middle of the name.
fn vague(to: &Named, heard: &[&str]) -> bool {
    let article = heard.first().is_some_and(|w| ARTICLES.contains(w));
    let first = name_words(&to.name).first().is_some_and(|w| alike(heard[0], w));
    !heard.contains(&"session") && (article || (heard.len() == 1 && !first))
}

fn thanks(heard: &[&str]) -> bool {
    heard.iter().any(|w| matches!(*w, "thank" | "thanks" | "merci" | "bravo"))
}

/// Stable across servers and restarts, unlike the standard hasher.
fn hash(id: &str) -> usize {
    let h = id
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    usize::try_from(h >> 32).unwrap_or_default()
}

/// The language a voice id such as `af_heart` speaks; both English accents
/// count as one.
fn voice_language(voice: &str) -> Option<char> {
    let (kind, _) = voice.split_once('_')?;
    let mut kind = kind.chars();
    let (language, _, None) = (kind.next()?, kind.next()?, kind.next()) else { return None };
    Some(if language == 'b' { 'a' } else { language })
}

/// The other voices speaking the language of `base`.
#[must_use]
pub fn other_voices(all: Vec<String>, base: &str) -> Vec<String> {
    let language = voice_language(base);
    all.into_iter().filter(|v| v != base && voice_language(v) == language).collect()
}

enum Found {
    None,
    One(Named),
    Many(Vec<Named>),
}

impl Desk {
    /// The session voice was started in keeps the voice the user picked.
    #[must_use]
    pub fn new(focus: Named, voices: Vec<String>) -> Self {
        Self {
            several: true,
            fixed: false,
            given: HashMap::from([(focus.id.clone(), None)]),
            known: vec![focus.clone()],
            focus,
            previous: None,
            roster: Vec::new(),
            open: Vec::new(),
            last_sent: None,
            held_back: false,
            answering: None,
            question: None,
            asks: 0,
            asked: 0,
            note: None,
            drafts: HashMap::new(),
            begun: HashMap::new(),
            hushed: HashMap::new(),
            waiting: VecDeque::new(),
            unannounced: VecDeque::new(),
            hinted: false,
            voices,
            learned: HashMap::new(),
            closing: false,
        }
    }

    #[must_use]
    pub fn alone(focus: Named) -> Self {
        Self { several: false, ..Self::new(focus, Vec::new()) }
    }

    #[must_use]
    pub const fn several(&self) -> bool {
        self.several
    }

    /// The sessions the user calls by a short name, each with its voice.
    pub fn fix(&mut self, sessions: Vec<(Named, Option<String>)>) {
        self.fixed = true;
        for (session, voice) in &sessions {
            self.given.insert(session.id.clone(), voice.clone());
        }
        let sessions: Vec<Named> = sessions.into_iter().map(|(s, _)| s).collect();
        let here = |s: &Named| sessions.iter().any(|n| n.id == s.id);
        self.waiting.retain(|w| here(&w.from));
        self.previous.take_if(|s| !here(s));
        self.known.clone_from(&sessions);
        self.set_roster(sessions);
    }

    #[must_use]
    pub const fn fixed(&self) -> bool {
        self.fixed
    }

    /// Whose unheard answers wait.
    #[must_use]
    pub fn waiting(&self) -> Vec<String> {
        self.waiting.iter().map(|w| w.from.id.clone()).collect()
    }

    fn call(&self) -> Call<'_> {
        Call { focus: &self.focus, roster: &self.roster }
    }

    /// The question in progress: the message it is about, and the sessions it
    /// may be for.
    #[must_use]
    pub fn asked(&self) -> Option<(String, Vec<String>)> {
        self.question.as_ref().map(|q| q.choices(self.call()))
    }

    /// Which time of asking the open question stands at.
    #[must_use]
    pub fn asking(&self) -> Option<u64> {
        self.question.as_ref().map(|_| self.asks)
    }

    /// `id` has read out a question while one is open here: a plain answer is
    /// for that one from then on.
    pub fn overtaken(&mut self, id: &str) {
        let by = self.roster.iter().chain([&self.focus]).find(|s| s.id == id).cloned();
        if let Some(question) = &mut self.question {
            question.overtaken = by;
        }
    }

    /// `text` answers what a session has asked since `question`, which is over.
    fn theirs(&mut self, question: Question, to: Named, text: &str) -> Route {
        self.question = Some(question);
        self.note = self.close();
        self.deliver(to, Some(text.to_owned()))
    }

    /// What is to be said of a message that a move left unsent.
    pub const fn note(&mut self) -> Option<String> {
        self.note.take()
    }

    /// The last message was taken back before it left: nobody has it.
    pub fn unsent(&mut self) {
        self.last_sent = None;
    }

    /// The last message was held back with a "no": whom it was for may follow.
    pub const fn held_back(&mut self) {
        self.held_back = true;
    }

    /// The user wants neither: nothing is sent.
    pub fn forget(&mut self) -> bool {
        self.question.take().is_some()
    }

    /// The user answered it by hand.
    pub fn choose(&mut self, id: &str) -> Option<Route> {
        let mut question = self.question.take()?;
        let named = question.sessions().find(|s| s.id == id).cloned();
        let known = self.roster.iter().chain([&self.focus]).find(|s| s.id == id).cloned();
        let Some(to) = known.or(named) else {
            self.question = Some(question);
            return None;
        };
        Some(self.settle(question, Reply::To { to, send: false }))
    }

    /// Asks with `line`. Nothing older is corrected after that.
    fn ask(&mut self, question: Question, line: String) -> Route {
        self.last_sent = None;
        self.question = Some(question);
        self.asks += 1;
        Route::Say { line, understood: false }
    }

    /// The talk goes elsewhere: the question is over, and what is to be said of
    /// the words that waited for it.
    fn close(&mut self) -> Option<String> {
        let question = self.question.take()?;
        match step(question, Reply::Elsewhere, self.call()) {
            Step::Over { line, .. } => line,
            _ => None,
        }
    }

    fn settle(&mut self, question: Question, reply: Reply) -> Route {
        let named = question.name.clone().zip(question.asked().map(|s| s.id.clone()));
        let open = question.ask == Ask::Open;
        self.asked = question.times;
        let next = step(question, reply, self.call());
        if let (Some((name, id)), Step::Send { to, .. } | Step::Move(to)) = (named, &next)
            && to.id == id
        {
            self.learned.insert(name, id);
        }
        match next {
            Step::Send { to, text } => {
                self.closing = open && to.id == self.focus.id;
                self.deliver(to, Some(text))
            }
            Step::Move(to) if to.id == self.focus.id => self.already(),
            Step::Move(to) => self.deliver(to, None),
            Step::TakeBack { from, to, text } => self.take_back(from, text, to),
            Step::Ask(question, line) => self.ask(question, line),
            Step::Over { line, understood } => {
                self.asked = 0;
                Route::Say { line: line.unwrap_or_default(), understood }
            }
        }
    }

    /// `to` continues `from`, with its voice, place and waiting answers, and
    /// under the name the user gave it. Returns it as it is known here.
    pub fn supersede(&mut self, from: &str, to: &Named) -> Named {
        let known = self.roster.iter().find(|s| s.id == from).filter(|_| self.fixed);
        let to = &Named {
            name: known.map_or_else(|| to.name.clone(), |s| s.name.clone()),
            ..to.clone()
        };
        let swap = |s: &mut Named| {
            if s.id == from {
                *s = to.clone();
            }
        };
        swap(&mut self.focus);
        self.roster.iter_mut().for_each(swap);
        self.previous.iter_mut().for_each(swap);
        self.known.iter_mut().for_each(swap);
        self.unannounced.iter_mut().for_each(swap);
        self.waiting.iter_mut().for_each(|w| swap(&mut w.from));
        if let Some((last, _)) = &mut self.last_sent {
            swap(last);
        }
        self.question.iter_mut().flat_map(Question::sessions).for_each(swap);
        if let Some(voice) = self.given.remove(from) {
            self.given.insert(to.id.clone(), voice);
        }
        self.answering.iter_mut().filter(|id| *id == from).for_each(|id| id.clone_from(&to.id));
        if let Some(draft) = self.drafts.remove(from) {
            self.drafts.insert(to.id.clone(), draft);
        }
        self.learned.values_mut().filter(|id| *id == from).for_each(|id| id.clone_from(&to.id));
        self.begun.remove(from);
        self.hushed.remove(from);
        to.clone()
    }

    #[must_use]
    pub const fn focus(&self) -> &Named {
        &self.focus
    }

    pub fn answering(&mut self, id: Option<String>) {
        self.answering = id;
    }

    /// Whether what is being said is for this session, unless it names another.
    #[must_use]
    pub fn answers(&self, id: &str) -> bool {
        self.answering.as_deref().unwrap_or(&self.focus.id) == id
    }

    /// With one session: what to say of an answer to another, which has left.
    pub fn astray(&mut self) -> Option<String> {
        self.answering.take().filter(|id| *id != self.focus.id)?;
        Some("The session you answered is not in this call any more. Not sent.".to_owned())
    }

    /// The name of a session of the call.
    #[must_use]
    pub fn called(&self, id: &str) -> Option<String> {
        let of = |s: &&Named| s.id == id;
        self.roster.iter().find(of).or_else(|| Some(&self.focus).filter(of)).map(|s| s.name.clone())
    }

    #[must_use]
    pub fn knows(&self, id: &str) -> bool {
        self.known.iter().any(|s| s.id == id)
    }

    /// The sessions the user can name now, most recent first.
    pub fn set_roster(&mut self, roster: Vec<Named>) {
        if let Some(now) = roster.iter().find(|s| s.id == self.focus.id) {
            self.focus = now.clone();
        }
        self.roster = roster;
    }

    /// Whether `text` asks for another session, so that all of them count.
    #[must_use]
    pub fn wants_open(&self, text: &str) -> bool {
        let spans = words(text);
        let heard = Said::new(text, &spans).heard;
        self.fixed && starts(&heard[run_of(&heard, LEAD)..], SWITCH) > 0
    }

    pub fn set_open(&mut self, open: Vec<Named>) {
        self.open = open;
    }

    /// `None` is the voice the user picked.
    pub fn voice(&mut self, id: &str, picked: Option<&str>) -> Option<String> {
        if let Some(voice) = self.given.get(id) {
            return voice.clone();
        }
        let n = self.voices.len();
        let start = hash(id);
        let taken: Vec<&String> = self.given.values().flatten().collect();
        let voice = (0..n)
            .map(|i| &self.voices[(start + i) % n])
            .find(|v| !taken.contains(v) && picked != Some(v.as_str()))
            .or_else(|| self.voices.get(start.checked_rem(n)?))
            .cloned();
        self.given.insert(id.to_owned(), voice.clone());
        voice
    }

    fn find(among: &[Named], heard: &[&str]) -> Found {
        let telling = heard.iter().any(|w| w.len() >= 3 && !COMMON.contains(w));
        if !telling {
            return Found::None;
        }
        let mut hits: Vec<(Named, usize)> = among
            .iter()
            .filter_map(|s| {
                let name = name_words(&s.name);
                named_by(heard, &name).then(|| (s.clone(), name.len()))
            })
            .collect();
        if let Some(i) = hits.iter().position(|(_, len)| *len == heard.len())
            && hits.iter().filter(|(_, len)| *len == heard.len()).count() == 1
        {
            return Found::One(hits.swap_remove(i).0);
        }
        match hits.len() {
            0 => Found::None,
            1 => Found::One(hits.remove(0).0),
            _ => Found::Many(hits.into_iter().map(|(s, _)| s).collect()),
        }
    }

    /// The name `heard` starts with, and how many of its words it takes.
    fn find_first(among: &[Named], heard: &[&str]) -> (Found, usize) {
        let skip = heard.iter().take_while(|w| ARTICLES.contains(w)).count();
        let heard = &heard[skip..];
        for n in (1..=heard.len().min(NAME_WORDS)).rev() {
            let name = &heard[..n];
            if n < heard.len() && COMMON.contains(&name[n - 1]) {
                continue;
            }
            let found = Self::find(among, name);
            if !matches!(found, Found::None) {
                let after = heard[n..].iter().take_while(|w| **w == "session").count();
                return (found, skip + n + after);
            }
        }
        (Found::None, 0)
    }

    /// The same among all sessions; helpers only for a name that fits them
    /// better than any other.
    fn look(&self, heard: &[&str]) -> (Found, usize) {
        let (all, taken) = Self::find_first(&self.roster, heard);
        let own: Vec<Named> = self.roster.iter().filter(|s| !s.helper).cloned().collect();
        let (found, used) = Self::find_first(&own, heard);
        if used >= taken && used > 0 { (found, used) } else { (all, taken) }
    }

    /// A misheard name at the start of `heard`, of `n` words at most.
    fn by_sound(&self, heard: &[&str], n: usize) -> Option<(Vec<Named>, usize)> {
        for n in (1..=heard.len().min(n)).rev() {
            let name = spelled(&heard[..n]);
            if let Some(id) = self.learned.get(&name)
                && let Some(to) = self.roster.iter().find(|s| s.id == *id)
            {
                return Some((vec![to.clone()], n));
            }
            let mut hits: Vec<Named> = self
                .roster
                .iter()
                .filter(|s| sounds_like(&name, &name_words(&s.name)))
                .cloned()
                .collect();
            if hits.iter().any(|s| !s.helper) {
                hits.retain(|s| !s.helper);
            }
            if !hits.is_empty() {
                return Some((hits, n));
            }
        }
        None
    }

    /// Asks before a name that only sounds right is taken for one, unless the
    /// user has confirmed it before.
    fn heard_as(
        &mut self,
        mut hits: Vec<Named>,
        name: &[&str],
        rest: Option<String>,
        text: &str,
    ) -> Option<Route> {
        if hits.iter().any(|s| s.id == self.focus.id) {
            return None;
        }
        if hits.len() > 1 {
            return self.resolve(Found::Many(hits), rest, text);
        }
        let to = hits.pop()?;
        let name = spelled(name);
        if self.learned.contains_key(&name) {
            return Some(self.deliver(to, rest));
        }
        let line = sure(&to);
        let question = Question { name: Some(name), ..Question::new(Ask::Sure(to), text, rest) };
        Some(self.ask(question, line))
    }

    /// "Ask NAME if …" with a name nobody has must not reach the session in
    /// focus unnoticed.
    fn nobody(&mut self, said: &Said<'_>, from: usize) -> Option<Route> {
        let heard = &said.heard[from..];
        let n = (1..=heard.len().min(SOUND_WORDS)).find(|n| {
            heard.get(*n).is_some_and(|w| ASKED.contains(w)) || said.pause_after(from + n)
        })?;
        if heard[..n].iter().any(|w| NOBODY.contains(w)) {
            return None;
        }
        let rest = said.after(from + n);
        Some(self.ask_whose(&heard[..n], rest, said.text))
    }

    fn ask_whose(&mut self, name: &[&str], rest: Option<String>, text: &str) -> Route {
        let line = format!(
            "I don't know {}. Is this for {}, yes or no?",
            name.join(" "),
            spoken_name(&self.focus.name)
        );
        self.ask(Question::new(Ask::Here, text, rest.or_else(|| Some(text.to_owned()))), line)
    }

    /// Asks with `line` whether `text` is a message for the session in focus:
    /// whoever is named instead gets all of it too.
    fn offer(&mut self, line: String, text: &str) -> Route {
        self.ask(Question::new(Ask::Here, text, Some(text.to_owned())), line)
    }

    /// What a switch to the session in focus is answered with.
    fn already(&self) -> Route {
        let line = format!("You are already with {}.", spoken_name(&self.focus.name));
        Route::Say { line, understood: true }
    }

    /// `open` is the plan (`true`) or question the session in focus waits with
    /// on screen: `text` is held, and this is what to say. `None` when nothing
    /// is open or the user has already said to send it.
    pub fn hold(&mut self, text: &str, open: Option<bool>) -> Option<String> {
        let closing = std::mem::take(&mut self.closing);
        let asked = std::mem::take(&mut self.asked);
        let what = if open? { "a plan" } else { "a question" };
        if closing || self.call().alone() {
            return None;
        }
        self.last_sent = None;
        let here = spoken_name(&self.focus.name);
        let line = format!("{here} has {what} open on screen. Your message would close it.");
        if asked >= TIMES {
            return Some(format!("{line} It is not sent."));
        }
        let mut question = Question::new(Ask::Open, text, Some(text.to_owned()));
        question.times += asked;
        self.question = Some(question);
        self.asks += 1;
        Some(format!("{line} Send it, yes or no?"))
    }

    /// The user picked a session by hand.
    pub fn pick(&mut self, id: &str) -> bool {
        let Some(to) = self.roster.iter().find(|s| s.id == id).cloned() else { return false };
        self.note = self.close();
        self.answering = None;
        self.last_sent = None;
        self.move_to(to);
        true
    }

    fn move_to(&mut self, to: Named) {
        if to.id != self.focus.id {
            self.previous = Some(std::mem::replace(&mut self.focus, to.clone()));
        }
        if !self.known.iter().any(|s| s.id == to.id) {
            self.known.push(to);
        }
    }

    fn send(&mut self, text: String, moved: bool) -> Route {
        self.last_sent = Some((self.focus.clone(), text.clone()));
        self.held_back = false;
        Route::Send { text, moved }
    }

    fn deliver(&mut self, to: Named, text: Option<String>) -> Route {
        let moved = to.id != self.focus.id;
        self.move_to(to);
        if text.is_none() {
            // "No, I meant …" is then about the move, not an older message.
            self.last_sent = None;
        }
        text.map_or(Route::Moved, |text| self.send(text, moved))
    }

    fn in_focus(&self, found: &Found) -> bool {
        match found {
            Found::None => false,
            Found::One(to) => to.id == self.focus.id,
            Found::Many(names) => names.iter().any(|s| s.id == self.focus.id),
        }
    }

    /// Switching away from one of two similar names leaves the other.
    fn elsewhere(&self, found: Found) -> Found {
        let Found::Many(mut names) = found else { return found };
        names.retain(|s| s.id != self.focus.id);
        if names.len() == 1 { Found::One(names.remove(0)) } else { Found::Many(names) }
    }

    /// `whole` is all that was said, and `rest` what is for the one found.
    fn resolve(&mut self, found: Found, rest: Option<String>, whole: &str) -> Option<Route> {
        match found {
            Found::None => None,
            Found::One(to) => Some(self.deliver(to, rest)),
            Found::Many(names) => {
                let line = which(&names);
                Some(self.ask(Question::new(Ask::Which(names), whole, rest), line))
            }
        }
    }

    fn take_back(&mut self, from: Named, text: String, to: Named) -> Route {
        if self.held_back {
            // `from` has nothing to ignore.
            return self.deliver(to, Some(text));
        }
        self.drafts.remove(&from.id);
        self.hushed.insert(from.id.clone(), text.clone());
        self.move_to(to.clone());
        self.last_sent = Some((to, text.clone()));
        Route::TakenBack { from: from.id, note: TAKEN_BACK.to_owned(), text }
    }

    /// What was said, as an answer to `question`, if it is one.
    fn reply(&self, question: &Question, said: &Said<'_>) -> Option<Reply> {
        let heard = &said.heard[..];
        let has = |w: &str, of: &[&str]| of.contains(&w);
        let send = heard.iter().any(|w| has(w, SEND));
        if said.dropped() || never(heard) {
            return Some(Reply::Never);
        }
        if only(heard, YES) {
            return Some(Reply::Yes { send });
        }
        if only(heard, NO) {
            return Some(Reply::No);
        }
        if heard.iter().any(|w| has(w, REFUSES)) {
            return Some(match self.refusal(said)? {
                (refused, Some(Found::One(to))) if !refused.contains(&to) => Reply::To { to, send },
                (_, Some(Found::Many(names))) => Reply::Several(names),
                (refused, None) if !refused.is_empty() => Reply::Not(refused),
                _ => Reply::Else,
            });
        }
        let lead = heard.iter().take_while(|w| has(w, AROUND)).count();
        let just = self.just_named(heard).filter(|_| self.fixed);
        let found = just.map(Found::One).or_else(|| {
            (0..=lead.min(heard.len().checked_sub(1)?))
                .find_map(|at| self.answered(question, &heard[at..], at == lead))
        })?;
        match found {
            Found::None => None,
            // "No, Home" to "For Home?" says both.
            Found::One(to) => {
                let asked = question.asked().is_some_and(|s| s.id == to.id);
                let no = heard.iter().any(|w| has(w, NO));
                Some(if asked && no { Reply::Else } else { Reply::To { to, send } })
            }
            Found::Many(names) => Some(Reply::Several(names)),
        }
    }

    /// Whom a sentence with "not" in it refuses, and whom it means instead, if
    /// it says no more than that.
    fn refusal(&self, said: &Said<'_>) -> Option<(Vec<Named>, Option<Found>)> {
        let heard = &said.heard;
        let of = |w: &str, lists: &[&[&str]]| lists.iter().any(|list| list.contains(&w));
        if !heard.iter().any(|w| of(w, &[REFUSES])) {
            return None;
        }
        let (mut not, mut refused, mut meant, mut i) = (false, Vec::new(), None, 0);
        while let Some(word) = heard.get(i).copied() {
            if of(word, &[REFUSES, AROUND, BETWEEN, POLITE, GREETS]) {
                i += 1;
                // "Not you, Nova", "not that one, Home".
                let over = matches!(word, "you" | "toi" | "but" | "mais")
                    || (matches!(word, "one" | "that" | "this" | "it")
                        && said.pause_after(i)
                        && !heard[..i].iter().any(|w| of(w, &[SEND])));
                not = of(word, &[REFUSES]) || (not && !over);
                continue;
            }
            let (found, used) = self.look(&heard[i..]);
            if used == 0 {
                return None;
            }
            i += used;
            if !not {
                if meant.replace(found).is_some() {
                    return None;
                }
                continue;
            }
            match found {
                Found::One(to) => refused.push(to),
                Found::Many(names) => refused.extend(names),
                Found::None => {}
            }
            not = matches!(heard.get(i), Some(&("or" | "ou" | "nor" | "ni")));
        }
        Some((refused, meant))
    }

    /// Who `heard` names, if it says no more than that; one that only sounds
    /// like it too if `loose`.
    fn answered(&self, question: &Question, heard: &[&str], loose: bool) -> Option<Found> {
        let among = match &question.ask {
            Ask::Which(names) => names,
            Ask::Sure(to) | Ask::Near(to) => std::slice::from_ref(to),
            Ask::Here | Ask::Open => &[][..],
        };
        let which = matches!(question.ask, Ask::Which(_));
        let all = |used: usize| used > 0 && used + run_of(&heard[used..], TAIL) == heard.len();
        let at = heard.iter().take_while(|w| ARTICLES.contains(w)).count();
        let nth = match *heard.get(at)? {
            "first" | "premier" | "premiere" => among.first(),
            "second" | "deuxieme" => among.get(1),
            "third" | "troisieme" => among.get(2),
            _ => None,
        };
        if let Some(nth) = nth.filter(|_| which && all(at + 1)) {
            return Some(Found::One(nth.clone()));
        }
        if among.len() <= CHOICES
            && let (found, used) = Self::find_first(among, heard)
            && all(used)
        {
            return Some(found);
        }
        let (found, used) = self.look(heard);
        if all(used) {
            return Some(found);
        }
        if !loose {
            return None;
        }
        if let Some(to) = question.asked()
            && self.fixed
            && heard.len() <= SOUND_WORDS
            && self.likeness(to, &spelled(heard)) >= CLOSE
        {
            return Some(Found::One(to.clone()));
        }
        let (mut hits, used) = self.by_sound(heard, SOUND_WORDS).filter(|(_, used)| all(*used))?;
        // Words that only sound like somebody not asked about are no name.
        hits.retain(|s| used > 0 && among.iter().any(|a| a.id == s.id));
        match hits.len() {
            0 => None,
            1 => hits.pop().map(Found::One),
            _ => Some(Found::Many(hits)),
        }
    }

    fn make_sure(
        &mut self,
        to: Named,
        from: Option<Named>,
        yes: Option<String>,
        no: &str,
    ) -> Route {
        let line = sure(&to);
        self.ask(Question { from, ..Question::new(Ask::Sure(to), no, yes) }, line)
    }

    fn command(&mut self, all: &str) -> Option<Route> {
        let say = |line| Some(Route::Say { line, understood: true });
        if WHO.contains(&all) {
            return say(format!("You are talking to {}.", spoken_name(&self.focus.name)));
        }
        if BACK.contains(&all) {
            let Some(to) = self.previous.clone() else {
                return say("There is no session to go back to.".to_owned());
            };
            return Some(self.deliver(to, None));
        }
        if NEXT.contains(&all) && !self.waiting.is_empty() {
            return Some(Route::Next);
        }
        if ANSWERS.contains(&all) {
            if self.waiting.is_empty() {
                return say("Nobody has an answer waiting.".to_owned());
            }
            return Some(Route::Next);
        }
        if LIST.contains(&all) {
            let names: Vec<String> =
                self.roster.iter().take(LISTED).map(|s| spoken_name(&s.name)).collect();
            return say(format!("The latest are: {}.", names.join(", ")));
        }
        None
    }

    fn wrong(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let mut at = run_of(heard, LEAD);
        let no = matches!(heard.get(at), Some(&("no" | "non" | "sorry")));
        at += usize::from(no);
        let wrong = starts(&heard[at..], WRONG);
        at += wrong;
        let plain = starts(&heard[at..], MEANT_FOR);
        let meant = starts(&heard[at..], MEANT);
        if wrong == 0 && plain == 0 && (!no || meant == 0) {
            return None;
        }
        let rest = &heard[at + meant..];
        let (found, used) = self.look(rest);
        if used + run_of(&rest[used..], TAIL) < rest.len() {
            return None;
        }
        let Some((from, text)) = self.last_sent.clone() else {
            if used == 0 {
                return Some(self.which_one());
            }
            return self.resolve(found, None, "");
        };
        if let Found::One(to) = found {
            if to.id == from.id && !self.held_back {
                let line = format!("{} already has it.", spoken_name(&to.name));
                return Some(Route::Say { line, understood: true });
            }
            // "No, I meant shipping" may be about a word, not a session.
            if wrong == 0 && plain == 0 && vague(&to, &rest[..used]) {
                return Some(self.make_sure(to, Some(from), Some(text), said.text));
            }
            return Some(self.take_back(from, text, to));
        }
        let ask = Ask::Which(self.roster.clone());
        let question =
            Question { from: Some(from), ..Question::new(ask, &text, Some(text.clone())) };
        Some(self.ask(question, "Sorry. Who was it for?".to_owned()))
    }

    /// Which one to switch to.
    fn which_one(&mut self) -> Route {
        let question = Question::new(Ask::Which(self.roster.clone()), "", None);
        self.ask(question, "Which session do you want?".to_owned())
    }

    /// How much `heard` sounds like what `to` is called or, in full, titled.
    fn likeness(&self, to: &Named, heard: &str) -> u32 {
        let title = self.open.iter().find(|s| s.id == to.id).map(|s| name_words(&s.name));
        likeness_of(heard, &name_words(&to.name))
            .max(likeness_of(heard, &title.unwrap_or_default()))
    }

    /// How many words name `found`, which the first `used` do already: more,
    /// where all up to the pause sound like its title; and whether they are sure
    /// to be the name.
    fn whole_name(
        &self,
        said: &Said<'_>,
        from: usize,
        used: usize,
        found: &Found,
    ) -> (usize, bool) {
        let Found::One(to) = found else { return (used, true) };
        let to_pause = said.clause(from);
        let and = said.heard[from + used..from + to_pause.max(used)]
            .iter()
            .position(|w| matches!(*w, "and" | "et"));
        let to_pause = and.map_or(to_pause, |i| used + i);
        let all = spelled(&said.heard[from..from + to_pause]);
        let more = self.fixed && to_pause > used && to_pause <= SOUND_WORDS;
        let like = if more { self.likeness(to, &all) } else { 0 };
        if like >= NEAR { (to_pause, like >= SAME) } else { (used, true) }
    }

    /// "Switch to …" with a name nobody in the call has: it is asked about or
    /// refused, never passed on as a message.
    fn switch_near(&mut self, said: &Said<'_>, start: usize, from: usize) -> Option<Route> {
        let heard = &said.heard;
        let only = starts(&heard[start..], SWITCH_ONLY) > 0;
        let must = only && heard[from - 1] == "to";
        if from == heard.len() {
            return only.then(|| self.which_one());
        }
        let skip = heard[from..].iter().take_while(|w| ARTICLES.contains(w)).count();
        let at = if from + skip < heard.len() { from + skip } else { from };
        let clause = &heard[at..at + said.clause(at)];
        let and = clause.iter().skip(1).position(|w| matches!(*w, "and" | "et"));
        let clause = &clause[..and.map_or(clause.len(), |i| i + 1)];
        // "Switch to supercode restart it": a word alone may be of the name.
        let request =
            (1..clause.len()).find(|i| clause.len() - i > 1 && starts(&clause[*i..], REQUEST) > 0);
        let clause = &clause[..request.unwrap_or(clause.len())];
        let polite = (1..clause.len()).find(|n| run_of(&clause[*n..], TAIL) == clause.len() - n);
        let n = polite.unwrap_or(clause.len()).min(SOUND_WORDS);
        // Where the name ends is not known in a long one.
        let rest = if polite.unwrap_or(clause.len()) > n {
            Some(said.text.to_owned())
        } else {
            said.told_after(at + clause.len())
        };
        let here = spoken_name(&self.focus.name);
        let name = spelled(&heard[at..at + n]);
        let least = if only { NEAR } else { CLOSE };
        let learned = self.learned.get(&name).cloned();
        let mut near: Vec<(u32, Named)> = self
            .roster
            .iter()
            .map(|s| {
                let known = learned.as_ref() == Some(&s.id);
                (if known { 100 } else { self.likeness(s, &name) }, s.clone())
            })
            .filter(|(score, _)| *score >= least)
            .collect();
        near.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let best = near.first().map_or(0, |(score, _)| *score);
        if let Some((score, other)) = self.outside(&name)
            && score > best
            && (must || score >= SAME)
        {
            let line = format!("{other} is not in this call.");
            if rest.is_some() {
                let line = format!("{line} Shall I send it to {here}?");
                return Some(self.offer(line, said.text));
            }
            let line = format!("{line} Start voice in it first.");
            return Some(Route::Say { line, understood: false });
        }
        near.retain(|(score, _)| score + 10 >= best);
        if near.len() > 1 {
            let names = near.into_iter().map(|(_, s)| s).collect();
            return self.resolve(Found::Many(names), rest, said.text);
        }
        let to = near.pop().map(|(_, s)| s).or_else(|| self.near(heard[at], true));
        if let Some(to) = to {
            if to.id == self.focus.id {
                return Some(match rest {
                    Some(rest) if best >= SAME => self.send(rest, false),
                    // Maybe no switch: it is for this session either way.
                    Some(_) => self.send(said.text.to_owned(), false),
                    None if best >= SAME => self.already(),
                    None => {
                        let line = format!("You are already with {here}. Shall I send that to it?");
                        self.offer(line, said.text)
                    }
                });
            }
            if best >= SAME {
                return Some(self.deliver(to, rest));
            }
            let line = mean(&to);
            let question = Question::new(Ask::Near(to), said.text, rest);
            return Some(self.ask(Question { name: Some(name), ..question }, line));
        }
        if !must {
            return None;
        }
        let called = heard[at..at + n].join(" ");
        let line = format!("Nobody in this call is called {called}. Shall I send it to {here}?");
        Some(self.offer(line, said.text))
    }

    /// The open session outside the call that `heard` names best.
    fn outside(&self, heard: &str) -> Option<(u32, String)> {
        let (score, session) = self
            .open
            .iter()
            .filter(|s| !s.helper && !self.roster.iter().any(|r| r.id == s.id))
            .map(|s| (likeness_of(heard, &name_words(&s.name)), s))
            .max_by_key(|(score, _)| *score)
            .filter(|(score, _)| *score >= CLOSE)?;
        Some((score, spoken_name(&session.name)))
    }

    fn switch(&mut self, said: &Said<'_>, start: usize) -> Option<Route> {
        let heard = &said.heard;
        let verb = starts(&heard[start..], SWITCH);
        let from = start + verb;
        let (mut found, used) = self.look(&heard[from..]);
        if used == 0 {
            if !self.fixed
                && let Some((hits, n)) = self.by_sound(&heard[from..], SOUND_WORDS)
                && from + n + run_of(&heard[from + n..], TAIL) == heard.len()
            {
                if hits.iter().any(|s| s.id == self.focus.id) {
                    return Some(self.already());
                }
                return self.heard_as(hits, &heard[from..from + n], None, said.text);
            }
            if self.fixed {
                return self.switch_near(said, start, from);
            }
            if starts(&heard[start..], SWITCH_ONLY) == 0 || from == heard.len() {
                return None;
            }
            let end = heard.len().min(from + SOUND_WORDS);
            return Some(self.ask_whose(&heard[from..end], None, said.text));
        }
        let (named, sure) = self.whole_name(said, from, used, &found);
        let mut end = from + named;
        // "Switch to super user mode, then …" may be no switch at all.
        let more = &heard[(from + used).min(end)..end];
        let request = run_of(more, TAIL) < more.len()
            && (1..more.len()).any(|i| starts(&more[i - 1..], REQUEST) > 0);
        if !sure && (request || self.in_focus(&found) || said.told_after(end).is_some()) {
            return self.switch_near(said, start, from);
        }
        // "Switch to garden, no wait, backlog."
        let again = heard[end..]
            .iter()
            .take_while(|w| matches!(**w, "no" | "wait" | "actually" | "sorry" | "non"))
            .count();
        if again > 0 {
            let (other, more) = self.look(&heard[end + again..]);
            if more > 0 {
                (found, end) = (other, end + again + more);
            }
        }
        end += run_of(&heard[end..], TAIL);
        if self.fixed && heard[end..].iter().all(|w| ECHOED.contains(w)) {
            end = heard.len();
        }
        let found = self.elsewhere(found);
        if end == heard.len() {
            if matches!(&found, Found::One(to) if to.id == self.focus.id) {
                return Some(self.already());
            }
            return self.resolve(found, None, said.text);
        }
        let asked = usize::from(matches!(heard.get(end + 1), Some(&("ask" | "tell"))));
        // "Go to shipping and add a field" is about a page as likely as not.
        let clear = asked > 0 || starts(&heard[start..], SWITCH_ONLY) > 0;
        if clear && matches!(heard[end], "and" | "et") {
            let it = usize::from(asked > 0 && matches!(heard.get(end + 2), Some(&("it" | "them"))));
            return self.resolve(found, said.after(end + 1 + asked + it), said.text);
        }
        if said.pause_after(end) {
            return self.resolve(found, said.after(end), said.text);
        }
        let bare = !ARTICLES.contains(&heard[from]);
        // "Switch to garden …" with words that fit nothing is still no message.
        match found {
            // Maybe no switch: it is for this session either way.
            Found::One(to) if self.fixed && to.id == self.focus.id => {
                Some(self.send(said.text.to_owned(), false))
            }
            Found::One(to)
                if self.fixed
                    && bare
                    && (!Self::opener(&to)
                        || starts(&heard[start..], SWITCH_ONLY) > 0
                        || matches!(heard[end], "and" | "et")
                        || starts(&heard[end..], REQUEST) > 0) =>
            {
                Some(self.make_sure(to, None, said.after(end), said.text))
            }
            Found::One(to) if starts(&heard[start..], SWITCH_ONLY) > 0 => {
                Some(self.make_sure(to, None, said.after(end), said.text))
            }
            Found::Many(_) if starts(&heard[start..], SWITCH_ONLY) > 0 => {
                self.resolve(found, said.after(end), said.text)
            }
            _ => None,
        }
    }

    /// The session `word` is the short name of.
    fn named(&self, word: &str) -> Option<Named> {
        let is = |s: &&Named| matches!(&name_words(&s.name)[..], [name] if name == word);
        self.roster.iter().find(is).cloned()
    }

    /// Whether something was called that is also an everyday word.
    fn opener(to: &Named) -> bool {
        name_words(&to.name).iter().any(|w| OPENERS.contains(&w.as_str()))
    }

    /// The session whose title, short name included, is all that was said:
    /// "super cloud" for Super, titled "super claude".
    fn titled(&self, heard: &[&str]) -> Option<Named> {
        if !(2..=SOUND_WORDS).contains(&heard.len()) {
            return None;
        }
        let all = spelled(heard);
        let is = |s: &&Named| {
            let short = name_words(&s.name);
            let title = self.open.iter().find(|o| o.id == s.id).map(|o| name_words(&o.name));
            title.unwrap_or_default().windows(heard.len()).any(|run| {
                run.windows(short.len()).any(|w| *w == short[..])
                    && alikeness(&all, &spelled(run)) >= SAME
            })
        };
        let mut hits = self.roster.iter().filter(is);
        hits.next().filter(|_| hits.next().is_none()).cloned()
    }

    /// Someone called by a short name at the start. With a pause after it, or
    /// nothing, it is a call. Without one it is asked about where that is no
    /// ordinary sentence, as the pause may not have been heard.
    fn call_of(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let start = heard.iter().take_while(|w| GREETS.contains(w)).count();
        if heard.get(start).is_some_and(|w| EVERYONE.contains(w)) && said.pause_after(start + 1) {
            let ask = Ask::Which(self.roster.clone());
            let question = Question::new(ask, said.text, said.after(start + 1));
            return Some(self.ask(question, "One at a time. Who is it for?".to_owned()));
        }
        if let Some(to) = self.titled(&heard[start..]) {
            return Some(if to.id == self.focus.id {
                self.already()
            } else {
                self.deliver(to, None)
            });
        }
        let pause = |n: usize| said.pause_after(n) || said.stop_after(n);
        if let (Found::One(to), used) = Self::find_first(&self.roster, &heard[start..])
            && !ARTICLES.contains(&heard[start])
        {
            let end = start + used;
            if let Some(route) = self.several_named(said, &to, end) {
                return Some(route);
            }
            if to.id == self.focus.id {
                return (end == heard.len() && start == 0).then(|| self.already());
            }
            let before = &heard[..start];
            let opener = Self::opener(&to);
            let unsure = before.iter().any(|w| matches!(*w, "for" | "pour"));
            let hailed = !pause(start)
                && before.iter().any(|w| HAILS.contains(w) || matches!(*w, "thank" | "toi"));
            if end == heard.len() {
                if opener && start > 0 {
                    return (unsure || hailed).then(|| self.make_sure(to, None, None, said.text));
                }
                let agrees = before.iter().any(|w| AGREES.contains(w));
                let before = &said.text[..start.checked_sub(1).map_or(0, |i| said.ends[i])];
                return Some(self.deliver(to, agrees.then(|| before.trim().to_owned())));
            }
            let rest = said.after(end);
            if before.last() == Some(&"in") {
                return None;
            }
            if unsure && pause(end) {
                return Some(self.make_sure(to, None, rest, said.text));
            }
            if pause(end) && rest.is_some() {
                return Some(self.deliver(to, rest));
            }
            let next = heard[end];
            let call = if opener {
                let ordinary = TELLING.contains(&next) || PRAISE.contains(&heard[end - 1]);
                (starts(&heard[end..], REQUEST) > 0 && !ordinary)
                    || (hailed && !PLAIN_AFTER.contains(&next))
            } else {
                !TELLS_OF.contains(&next) || starts(&heard[end..], REQUEST) > 0
            };
            if call {
                return Some(self.make_sure(to, None, rest, said.text));
            }
        }
        None
    }

    /// More than one of them in one breath, `first` ending at word `end`.
    fn several_named(&mut self, said: &Said<'_>, first: &Named, end: usize) -> Option<Route> {
        let heard = &said.heard;
        let mut named = vec![first.clone()];
        for i in end..heard.len() {
            let both = !OPENERS.contains(&heard[i])
                || !Self::opener(first)
                || said.pause_after(i + 1)
                || i + 1 == heard.len();
            let joined = (both && matches!(heard[i - 1], "and" | "et"))
                || heard[end.max(i.saturating_sub(3))..i].iter().any(|w| {
                    matches!(*w, "sorry" | "no" | "non" | "wait" | "mean" | "meant" | "pardon")
                })
                || (said.stop_after(i) && said.pause_after(i + 1));
            if joined
                && let Some(other) = self.named(heard[i])
                && !named.contains(&other)
            {
                named.push(other);
            }
        }
        if named.len() < 2 {
            return None;
        }
        let line = which(&named);
        let whole = Some(said.text.to_owned());
        Some(self.ask(Question::new(Ask::Which(named), said.text, whole), line))
    }

    /// A name further on, where a sentence begins with it, ends with it after a
    /// pause, or hands something to it. Inside any other it calls nobody.
    fn mentioned(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        if let Some((_, None)) = self.refusal(said) {
            return None;
        }
        for i in 1..heard.len() {
            let Some(to) = self.named(heard[i]).filter(|to| to.id != self.focus.id) else {
                continue;
            };
            let (before, last) = (heard[i - 1], i + 1 == heard.len());
            let pause = said.pause_after(i + 1) || said.stop_after(i + 1);
            let sentence = said.stop_after(i);
            let only_around = heard[..i].iter().all(|w| AROUND.contains(w) || GREETS.contains(w));
            let next = &heard[i + 1..];
            let to_them = matches!(before, "for" | "pour" | "to" | "a");
            let opener = Self::opener(&to);
            let request = starts(next, REQUEST) > 0;
            let hands = heard[i.saturating_sub(5)..i - 1].iter().any(|w| HANDS.contains(w));
            let means = i > 1
                && matches!(before, "for" | "pour")
                && MEANS.contains(&heard[i - 2])
                && (last || pause || (request && !opener));
            let handed = to_them && (hands || means);
            let thanked = matches!(before, "you" | "toi") && thanks(&heard[..i]);
            let alone = only_around && (pause || last) && (!opener || to_them || thanked);
            let session =
                next.first() == Some(&"session") && (next.len() == 1 || said.pause_after(i + 2));
            let ends_it = last && said.pause_after(i);
            let given = GIVES.contains(&before)
                && !(opener
                    && (matches!(before, "text" | "message")
                        || next.first().is_some_and(|w| PLAIN_AFTER.contains(w))));
            let begins = sentence && (pause || (!opener && (last || request)));
            let set_off = !opener && said.pause_after(i) && (last || pause);
            let clause = (1..i).rev().find(|n| said.pause_after(*n) || said.stop_after(*n));
            let refused = heard[clause.unwrap_or(0)..i].iter().any(|w| REFUSES.contains(w));
            let call = begins || session || given || set_off || (!refused && (alone || handed));
            if !call {
                continue;
            }
            let text = if sentence && !last && only_around {
                said.after(i + 1)
            } else if ends_it || (last && (!AROUND.contains(&before) || thanks(&heard[..i]))) {
                Some(said.text[..said.ends[i - 1]].trim().to_owned())
            } else {
                Some(said.text.to_owned())
            };
            let text = text.filter(|_| !(last && only_around && !thanks(&heard[..i])));
            return Some(self.make_sure(to, None, text, said.text));
        }
        None
    }

    /// The session whose name `word` may be a misheard form of.
    fn near(&self, word: &str, loose: bool) -> Option<Named> {
        if word.len() < 3 || EVERYDAY.contains(&word) || self.named(word).is_some() {
            return None;
        }
        let near = |s: &&Named| {
            name_words(&s.name).first().is_some_and(|w| {
                let off = distance(word, w);
                let same = word.chars().next() == w.chars().next();
                off <= 1 || (loose && same && off <= 2 && word.len() >= 4)
            })
        };
        self.roster.iter().find(near).filter(|s| s.id != self.focus.id).cloned()
    }

    /// "Nora, …" with a Nova around, or "tell Nora to …".
    fn nearly(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let lead = run_of(heard, LEAD);
        let verb = starts(&heard[lead..], ASK).max(starts(&heard[lead..], SWITCH_ONLY));
        let greets = heard.iter().take_while(|w| GREETS.contains(w)).count();
        let at = if verb > 0 { lead + verb } else { greets };
        let word = *heard.get(at)?;
        let next = &heard[at + 1..];
        let pause = said.pause_after(at + 1);
        let to = self.near(word, pause || (verb > 0 && next.is_empty()))?;
        let inflected = Self::opener(&to) && word.starts_with(&name_words(&to.name)[0]);
        let called = (pause && (verb > 0 || !inflected))
            || (verb > 0 && next.first().is_none_or(|w| ASKED.contains(w)))
            || (starts(next, REQUEST) > 0 && !inflected);
        called.then(|| self.make_sure(to, None, said.after(at + 1), said.text))
    }

    /// The one session `heard` names, when it says little else.
    fn just_named(&self, heard: &[&str]) -> Option<Named> {
        let mut names = heard.iter().filter(|w| !AROUND.contains(w));
        self.named(names.next()?).filter(|_| names.next().is_none())
    }

    /// "No, not you, Nova": a correction that says nothing but the name.
    fn corrected(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let has = |phrase: &[&str]| heard.windows(phrase.len()).any(|w| w == phrase);
        let corrects = CORRECTS.contains(heard.first()?)
            || has(&["talking", "to"])
            || has(&["parlais", "a"])
            || has(&["i", "meant"])
            || has(&["i", "said"])
            || has(&["j", "ai", "dit"])
            || has(&["instead"]);
        if !corrects {
            return None;
        }
        let to = match self.refusal(said) {
            None => self.just_named(heard)?,
            Some((_, Some(Found::One(to)))) => to,
            Some(_) => return None,
        };
        let Some((from, text)) = self.last_sent.clone() else {
            return Some(self.deliver(to, None));
        };
        if from.id == to.id {
            return None;
        }
        if heard.len() == 2 && OPENERS.contains(&heard[1]) {
            return Some(self.make_sure(to, Some(from), Some(text), said.text));
        }
        Some(self.take_back(from, text, to))
    }

    #[allow(clippy::too_many_lines)]
    fn addressed(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let start = run_of(heard, LEAD);
        if starts(&heard[start..], SWITCH) > 0 {
            return self.switch(said, start);
        }
        if self.fixed
            && let Some(route) = self.call_of(said)
        {
            return Some(route);
        }
        let verb = starts(&heard[start..], ASK);
        let know = heard[start..].starts_with(&["let"]);
        if verb > 0 || know {
            let from = start + verb.max(1);
            let (found, used) = self.look(&heard[from..]);
            let end = from + used;
            if self.fixed
                && let Found::One(to) = &found
                && let Some("and" | "et") = heard.get(end).copied()
                && let Some(other) = heard.get(end + 1).and_then(|w| self.named(w))
                && other.id != to.id
            {
                let both = Found::Many(vec![to.clone(), other]);
                return self.resolve(both, said.after(end + 2), said.text);
            }
            if self.fixed
                && let Found::One(to) = &found
                && let Some(route) = self.several_named(said, to, end)
            {
                return Some(route);
            }
            if used == 0 {
                let sound = self.by_sound(&heard[from..], SOUND_WORDS).filter(|(_, n)| {
                    let next = heard.get(from + n);
                    if know {
                        next == Some(&"know")
                    } else {
                        next.is_none_or(|w| ASKED.contains(w))
                    }
                });
                if let Some((hits, n)) = sound {
                    let rest = said.after(from + n + usize::from(know));
                    return self.heard_as(hits, &heard[from..from + n], rest, said.text);
                }
                return if know || self.fixed { None } else { self.nobody(said, from) };
            }
            if self.in_focus(&found) {
                return None;
            }
            let next = heard.get(end);
            let goes_on = if know {
                next == Some(&"know")
            } else {
                next.is_none_or(|w| ASKED.contains(w)) || said.pause_after(end)
            };
            // "Ask shipping 9 …" when the ninth is gone.
            let number = next.is_some_and(|w| digit(w).chars().all(|c| c.is_ascii_digit()));
            if !goes_on && number && !know {
                let rest = said.after(end + 1);
                return match found {
                    Found::One(to) => Some(self.make_sure(to, None, rest, said.text)),
                    found => self.resolve(found, rest, said.text),
                };
            }
            if !goes_on {
                return match found {
                    Found::One(to)
                        if self.fixed
                            && (!Self::opener(&to)
                                || starts(&heard[end..], REQUEST) > 0
                                || !PLAIN_AFTER.contains(&heard[end])) =>
                    {
                        Some(self.make_sure(to, None, said.after(end), said.text))
                    }
                    _ => None,
                };
            }
            let rest = said.after(end + usize::from(know));
            return match found {
                Found::One(to) if heard[from - 1] == "au" || vague(&to, &heard[from..end]) => {
                    Some(self.make_sure(to, None, rest, said.text))
                }
                found => self.resolve(found, rest, said.text),
            };
        }
        let greeting =
            heard.iter().take_while(|w| matches!(**w, "hey" | "ok" | "okay" | "hi")).count();
        let bare = !heard.get(greeting).is_some_and(|w| ARTICLES.contains(w));
        let (found, used) = self.look(&heard[greeting..]);
        if used == 0
            && let Some((hits, n)) = self.by_sound(&heard[greeting..], SOUND_WORDS)
            && greeting + n < heard.len()
            && said.pause_after(greeting + n)
        {
            let rest = said.after(greeting + n);
            return self.heard_as(hits, &heard[greeting..greeting + n], rest, said.text);
        }
        let end = greeting + used;
        let called = said.pause_after(end) || (bare && starts(&heard[end..], SPOKEN_TO) > 0);
        if self.fixed || used == 0 || end == heard.len() || !called || self.in_focus(&found) {
            return None;
        }
        self.resolve(found, said.after(end), said.text)
    }

    /// Decides who `text` is for.
    pub fn route(&mut self, text: &str) -> Route {
        if !self.several {
            return self.send(text.to_owned(), false);
        }
        let mut spans = words(text);
        spans.retain(|(w, _)| !FILLERS.contains(&w.as_str()));
        let said = Said::new(text, &spans);
        self.closing = false;
        self.asked = 0;
        self.note = None;
        if let Some(question) = self.question.take() {
            if let Some(reply) = self.reply(&question, &said) {
                self.answering = None;
                if matches!(reply, Reply::Yes { .. } | Reply::No | Reply::Else)
                    && let Some(to) = question.since(self.call())
                {
                    return self.theirs(question, to, text);
                }
                return self.settle(question, reply);
            }
            self.question = Some(question);
        }
        if self.call().alone() {
            self.note = self.close();
            if let Some(line) = self.astray() {
                let note = self.note.take().map_or_else(String::new, |note| note + " ");
                return Route::Say { line: note + &line, understood: false };
            }
            return self.send(text.to_owned(), false);
        }
        let answering = self.answering.take();
        if said.dropped() {
            return Route::Say { line: "Okay, not sent.".to_owned(), understood: true };
        }
        let before = self.question.take();
        if let Some(route) = self.called_for(&said) {
            return self.instead(before, route);
        }
        if let Some(question) = before {
            if let Some(to) = question.since(self.call()) {
                return self.theirs(question, to, text);
            }
            return self.settle(question, Reply::Else);
        }
        let Some(id) = answering.filter(|id| *id != self.focus.id) else {
            return self.send(text.to_owned(), false);
        };
        if let Some(to) = self.roster.iter().find(|s| s.id == id).cloned() {
            return self.deliver(to, Some(text.to_owned()));
        }
        let ask = Ask::Which(self.roster.clone());
        let question = Question::new(ask, text, Some(text.to_owned()));
        self.ask(question, "Which session is it for?".to_owned())
    }

    /// A command, or a message that names its session.
    fn called_for(&mut self, said: &Said<'_>) -> Option<Route> {
        let fixed = self.fixed;
        self.command(&said.heard.join(" "))
            .or_else(|| self.wrong(said))
            .or_else(|| if fixed { self.corrected(said) } else { None })
            .or_else(|| self.addressed(said))
            .or_else(|| if fixed { self.mentioned(said) } else { None })
            .or_else(|| if fixed { self.nearly(said) } else { None })
    }

    /// `route` was said while the question `before` was open. One that only
    /// tells something leaves it so; any other ends it, and says what that
    /// leaves unsent.
    fn instead(&mut self, before: Option<Question>, route: Route) -> Route {
        let Some(before) = before else { return route };
        let asked = self.question.replace(before);
        match route {
            Route::Say { .. } if asked.is_none() => route,
            Route::Say { line, understood } => {
                let note = self.close().map_or_else(String::new, |note| note + " ");
                self.question = asked;
                Route::Say { line: note + &line, understood }
            }
            route => {
                self.note = self.close();
                route
            }
        }
    }

    /// A prompt reached a session, in focus or not. In a turn that runs already
    /// it changes nothing: that turn is about what it began with.
    pub fn began(&mut self, id: &str, prompt: &str) {
        if self.knows(id) {
            self.begun.entry(id.to_owned()).or_insert_with(|| prompt.to_owned());
        }
    }

    /// The turn of the session in focus is over: the user heard it.
    pub fn ended(&mut self, id: &str) {
        self.begun.remove(id);
    }

    /// Its running turn began with the message to ignore, or with the word to
    /// ignore it.
    fn ignoring(&self, id: &str) -> bool {
        let (Some(text), Some(begun)) = (self.hushed.get(id), self.begun.get(id)) else {
            return false;
        };
        let begun = squash(begun);
        begun.ends_with(&squash(text)) || begun.ends_with(&squash(TAKEN_BACK))
    }

    /// A session out of focus said something; its last words are its answer.
    pub fn said(&mut self, id: &str, text: &str) {
        if !text.trim().is_empty() && self.knows(id) {
            self.began(id, "");
            self.drafts.insert(id.to_owned(), text.to_owned());
        }
    }

    /// Whose answers wait here, or are being written.
    #[must_use]
    pub fn heard_from(&self) -> Vec<String> {
        let waiting = self.waiting.iter().map(|w| &w.from.id);
        let mut ids: Vec<String> = waiting.chain(self.drafts.keys()).cloned().collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// A desk with nothing but what a connection to another server left, for the next to inherit.
    #[must_use]
    pub fn of(left: Left) -> Self {
        let nobody = Named { id: String::new(), name: String::new(), helper: false };
        let Left { known, waiting, unannounced, drafts, begun, hushed, hinted } = left;
        Self { known, drafts, begun, hushed, waiting, unannounced, hinted, ..Self::alone(nobody) }
    }

    /// Hands what waits to be heard, and what is known of the turns that still run,
    /// to the desk of the next connection.
    pub fn leave(&mut self) -> Left {
        Left {
            known: self.known.clone(),
            waiting: std::mem::take(&mut self.waiting),
            unannounced: std::mem::take(&mut self.unannounced),
            drafts: std::mem::take(&mut self.drafts),
            begun: std::mem::take(&mut self.begun),
            hushed: std::mem::take(&mut self.hushed),
            hinted: self.hinted,
        }
    }

    /// Goes on with what the desk of the connection before has left.
    pub fn inherit(&mut self, left: Left) {
        let Left { known, waiting, unannounced, drafts, begun, hushed, hinted } = left;
        if !self.fixed {
            for session in known {
                if !self.known.iter().any(|s| s.id == session.id) {
                    self.known.push(session);
                }
            }
        }
        for (id, text) in hushed {
            self.hushed.entry(id).or_insert(text);
        }
        for (id, prompt) in begun {
            self.begun.entry(id).or_insert(prompt);
        }
        for (id, text) in drafts {
            if self.knows(&id) {
                self.drafts.entry(id).or_insert(text);
            }
        }
        let newer = std::mem::take(&mut self.waiting);
        for Waiting { from, text } in waiting.into_iter().chain(newer) {
            if from.id == self.focus.id || !self.knows(&from.id) {
                continue;
            }
            match self.waiting.iter_mut().find(|w| w.from.id == from.id) {
                // Both connections were open when it came.
                Some(before) if before.text.ends_with(&text) => {}
                Some(before) => {
                    before.text.push('\n');
                    before.text.push_str(&text);
                }
                None => self.waiting.push_back(Waiting { from, text }),
            }
        }
        self.unannounced.extend(unannounced);
        self.hinted |= hinted;
    }

    /// Its turn is over: the answer waits, after an older one.
    pub fn done(&mut self, id: &str) {
        let draft = self.drafts.remove(id);
        let ignoring = self.ignoring(id);
        let begun = self.begun.remove(id);
        if ignoring {
            if begun.is_some_and(|b| squash(&b).ends_with(&squash(TAKEN_BACK))) {
                self.hushed.remove(id);
            }
            return;
        }
        let Some(text) = draft else { return };
        let Some(from) = self.roster.iter().chain(&self.known).find(|s| s.id == id).cloned() else {
            return;
        };
        if let Some(older) = self.waiting.iter_mut().find(|w| w.from.id == id) {
            older.text.push('\n');
            older.text.push_str(&text);
        } else {
            if !self.fixed {
                self.unannounced.push_back(from.clone());
            }
            self.waiting.push_back(Waiting { from, text });
        }
    }

    /// The next session to announce, and what it says.
    pub fn announce(&mut self) -> Option<(Named, String)> {
        let from = self.unannounced.pop_front()?;
        let hint = if self.hinted { "" } else { " Say next to hear it." };
        self.hinted = true;
        let line = format!("{} has an answer.{hint}", spoken_name(&from.name));
        Some((from, line))
    }

    /// All `id` has said and nobody heard, as the user is with it now.
    pub fn take(&mut self, id: &str) -> Option<String> {
        self.unannounced.retain(|s| s.id != id);
        let ignoring = self.ignoring(id);
        self.hushed.remove(id);
        let draft = self.drafts.remove(id).filter(|_| !ignoring);
        let at = self.waiting.iter().position(|w| w.from.id == id);
        let waiting = at.and_then(|at| self.waiting.remove(at)).map(|w| w.text);
        match (waiting, draft) {
            (Some(waiting), Some(draft)) => Some(format!("{waiting}\n{draft}")),
            (waiting, draft) => waiting.or(draft),
        }
    }

    /// Moves to the session whose answer waits longest.
    pub fn next_waiting(&mut self) -> bool {
        let Some(first) = self.waiting.front().map(|w| w.from.clone()) else { return false };
        self.move_to(first);
        self.last_sent = None;
        true
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    fn named(id: &str, name: &str) -> Named {
        Named { id: id.into(), name: name.into(), helper: false }
    }

    fn desk() -> Desk {
        let roster = vec![
            named("a", "cctui Android app"),
            named("t", "Backlog sprint: triage"),
            named("s", "Backlog sprint: shipping"),
            named("o", "conductor 2"),
            named("i", "Garden 4 upgrade (laptop)"),
        ];
        let voices = ["af_bella", "am_onyx", "bf_emma"].map(str::to_owned).to_vec();
        let mut desk = Desk::new(roster[0].clone(), voices);
        desk.set_roster(roster);
        desk
    }

    fn sent(text: &str, moved: bool) -> Route {
        Route::Send { text: text.into(), moved }
    }

    fn says(route: &Route) -> &str {
        match route {
            Route::Say { line, .. } => line,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_message_without_a_name_goes_to_the_session_in_focus() {
        for text in [
            "What is left to do?",
            "Tell me what you found.",
            "Ask the user before you delete it.",
            "Yes, do it.",
            "Next, fix the tests.",
            "Next.",
            "Okay, android is fine.",
            "The backlog is too long.",
            "Go ahead.",
            "No, that was for the old version.",
        ] {
            let mut d = desk();
            assert_eq!(d.route(text), sent(text, false), "{text}");
            assert_eq!(d.focus().id, "a", "{text}");
        }
    }

    #[test]
    fn a_name_moves_the_focus() {
        for (text, id, route) in [
            ("Switch to conductor two.", "o", Route::Moved),
            ("switch to the garden session please", "i", Route::Moved),
            ("Talk to shipping.", "s", Route::Moved),
            ("Switch to back log triage", "t", Route::Moved),
            ("Passe à conductor 2", "o", Route::Moved),
            ("Ask Garden if the backup ran.", "i", sent("if the backup ran.", true)),
            ("Tell conductor to wait.", "o", sent("to wait.", true)),
            ("Gardn, did the backup run?", "i", sent("did the backup run?", true)),
            ("Hey conductor, how is it going?", "o", sent("how is it going?", true)),
            ("Switch to triage, what is left?", "t", sent("what is left?", true)),
        ] {
            let mut d = desk();
            assert_eq!(d.route(text), route, "{text}");
            assert_eq!(d.focus().id, id, "{text}");
        }
    }

    #[test]
    fn two_similar_names_are_asked_about_and_the_message_waits() {
        for (reply, id) in [("Shipping.", "s"), ("The first one.", "t"), ("the second", "s")] {
            let mut d = desk();
            let route = d.route("Ask backlog what is left.");
            assert!(says(&route).contains("triage, or Backlog sprint: shipping"), "{route:?}");
            assert_eq!(d.focus().id, "a");
            assert_eq!(d.route(reply), sent("what is left.", true), "{reply}");
            assert_eq!(d.focus().id, id);
        }
        let mut d = desk();
        d.route("Ask backlog what is left.");
        assert_eq!(says(&d.route("Never mind.")), "Okay, not sent.");
        let mut d = desk();
        d.route("switch to triage");
        assert_eq!(d.route("switch to the backlog"), Route::Moved);
        assert_eq!(d.focus().id, "s");
    }

    #[test]
    fn an_unknown_name_is_told_and_nothing_is_sent() {
        let mut d = desk();
        let route = d.route("Switch to banana.");
        assert!(matches!(route, Route::Say { understood: false, .. }), "{route:?}");
        assert!(says(&route).contains("banana"));
        assert_eq!(d.focus().id, "a");
    }

    #[test]
    fn a_message_is_taken_back_from_the_wrong_session() {
        for text in
            ["Wrong session, I meant Garden.", "No, I meant Garden", "No, that was for Garden."]
        {
            let mut d = desk();
            d.route("Did the backup run?");
            let Route::TakenBack { from, text: moved, .. } = d.route(text) else {
                panic!("{text}")
            };
            assert_eq!((from.as_str(), moved.as_str()), ("a", "Did the backup run?"));
            assert_eq!(d.focus().id, "i");
        }
        let mut d = desk();
        d.route("Did the backup run?");
        assert_eq!(says(&d.route("Wrong session.")), "Sorry. Who was it for?");
        assert!(matches!(d.route("Garden."), Route::TakenBack { .. }));
        d.began("a", TAKEN_BACK);
        d.said("a", "Understood, ignoring it.");
        d.done("a");
        assert_eq!(d.announce(), None, "its answer to the correction is no news");
    }

    #[test]
    fn after_a_correction_only_the_answer_to_the_mistake_is_hushed() {
        let answer = |d: &mut Desk, begun: Option<&str>, text: &str| {
            if let Some(prompt) = begun {
                d.began("a", prompt);
            }
            d.said("a", text);
            d.done("a");
            d.waiting.iter().any(|w| w.text.contains(text))
        };
        let corrected = |running: Option<&str>| {
            let mut d = desk();
            if let Some(prompt) = running {
                d.began("a", prompt);
            }
            d.route("Did the backup run?");
            d.began("a", "Did the backup run?");
            assert!(matches!(d.route("No, I meant Garden"), Route::TakenBack { .. }));
            d
        };

        let mut d = corrected(Some("Build the release."));
        d.began("a", TAKEN_BACK);
        assert!(answer(&mut d, None, "The release is built."));
        assert!(!answer(&mut d, Some(TAKEN_BACK), "Okay, ignoring it."));
        assert!(answer(&mut d, None, "The tests pass too."));

        let mut d = corrected(None);
        assert!(!answer(&mut d, None, "Okay, ignoring it."), "both came in one turn");
        assert!(!answer(&mut d, Some(TAKEN_BACK), "Okay, ignoring it."), "or in two");
        assert!(answer(&mut d, Some("Next job."), "Done."));

        let mut d = corrected(Some("Build the release."));
        d.said("a", "Still building.");
        assert_eq!(d.take("a").as_deref(), Some("Still building."), "heard on a visit too");
    }

    #[test]
    fn commands_answer_without_a_session() {
        let mut d = desk();
        assert_eq!(says(&d.route("Who am I talking to?")), "You are talking to cctui Android app.");
        d.route("switch to garden");
        assert_eq!(says(&d.route("Who's listening?")), "You are talking to Garden 4 upgrade.");
        assert_eq!(d.route("Go back."), Route::Moved);
        assert_eq!(d.focus().id, "a");
        assert!(says(&d.route("List sessions")).contains("conductor 2"));
    }

    #[test]
    fn answers_wait_for_their_turn_in_order() {
        let mut d = desk();
        d.route("switch to garden");
        d.route("switch to conductor 2");
        d.said("s", "Never spoken with.");
        d.done("s");
        d.said("a", "Let me look.");
        d.said("a", "It builds.");
        d.done("a");
        d.done("a");
        d.said("i", "Backup done.");
        d.done("i");
        let (from, line) = d.announce().unwrap();
        assert_eq!((from.id.as_str(), line.contains("Say next")), ("a", true));
        assert_eq!(d.announce().unwrap().1, "Garden 4 upgrade has an answer.");
        assert_eq!(d.announce(), None);
        assert_eq!(d.route("Next."), Route::Next);
        assert!(d.next_waiting());
        assert_eq!(d.focus().id, "a");
        assert_eq!(d.take("a").as_deref(), Some("It builds."));
        assert_eq!(d.route("switch to garden"), Route::Moved);
        assert_eq!(d.take("i").as_deref(), Some("Backup done."));
        assert!(!d.next_waiting());
    }

    #[test]
    fn each_session_has_its_own_lasting_voice() {
        let mut d = desk();
        assert_eq!(d.voice("a", None), None, "the first keeps the picked voice");
        let (t, s) = (d.voice("t", None), d.voice("s", None));
        assert!(t.is_some() && s.is_some() && t != s);
        assert_eq!(d.voice("t", None), t);
        assert_eq!(desk().voice("t", None), t);
        assert_ne!(desk().voice("t", t.as_deref()), t, "never the picked voice");
        assert_eq!(Desk::new(named("a", "A"), Vec::new()).voice("b", None), None);
        let all = ["af_heart", "bf_emma", "ff_siwis", "am_onyx"].map(str::to_owned).to_vec();
        assert_eq!(other_voices(all, "af_heart"), ["bf_emma", "am_onyx"]);
    }

    #[test]
    fn a_switch_is_understood_however_it_is_put() {
        for text in [
            "go to garden",
            "Go to the garden session please.",
            "okay now switch to garden please",
            "Can you switch to the garden upgrade?",
            "I want to talk to garden.",
            "let me talk to garden",
            "back to garden",
            "um switch to uh garden",
            "switch to conductor no wait garden",
            "Va sur garden.",
            "Je veux parler à garden",
            "passe à garden s'il te plaît",
            "retourne sur garden",
        ] {
            let mut d = desk();
            assert_eq!(d.route(text), Route::Moved, "{text}");
            assert_eq!(d.focus().id, "i", "{text}");
        }
        for (text, rest) in [
            ("switch to garden and ask if the backup finished", "if the backup finished"),
            ("Could you ask garden how long is left?", "how long is left?"),
            ("um ask uh garden if it is done", "if it is done"),
            ("garden can you check the logs", "can you check the logs"),
            ("Let garden know that I am going home.", "that I am going home."),
        ] {
            let mut d = desk();
            assert_eq!(d.route(text), sent(rest, true), "{text}");
            assert_eq!(d.focus().id, "i", "{text}");
        }
    }

    #[test]
    fn a_name_inside_something_else_is_no_name() {
        for text in [
            "tell the garden component to use hash mode",
            "ask the conductor api for the list of workers",
            "tell shipping companies they need an account",
            "go to the next step",
            "talk to the backend over websockets",
            "passe à la suite",
            "the garden is wet",
            "garden is a nice name",
            "ask me before you touch garden",
        ] {
            let mut d = desk();
            assert_eq!(d.route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn correcting_a_move_never_sends_an_older_message_again() {
        for reply in ["no I meant conductor", "wrong session, I meant conductor"] {
            let mut d = desk();
            d.route("delete the logs");
            d.route("switch to garden");
            assert_eq!(d.route(reply), Route::Moved, "{reply}");
            assert_eq!(d.focus().id, "o");
        }
        let mut d = desk();
        d.route("delete the logs");
        d.route("switch to garden");
        assert_eq!(says(&d.route("wrong session")), "Which session do you want?");
        assert_eq!(d.route("conductor"), Route::Moved);
    }

    #[test]
    fn a_message_behind_a_question_is_never_dropped_without_a_word() {
        let mut d = desk();
        d.route("Tell backlog to pause the release.");
        let route = d.route("the shipping address field is too small");
        assert!(
            says(&route)
                .starts_with("That was not sent. First \"Tell backlog to pause the…\": Which one:"),
            "{route:?}"
        );
        assert_eq!(d.route("the shipping one"), sent("to pause the release.", true));
        let mut d = desk();
        d.route("Tell backlog to pause the release.");
        d.route("fix the login button first");
        let line = "Nothing was sent. I dropped \"Tell backlog to pause the…\".";
        assert_eq!(says(&d.route("fix the login button first")), line, "no third question");
        assert_eq!(
            d.route("fix the login button first"),
            sent("fix the login button first", false)
        );
    }

    #[test]
    fn a_message_can_be_dropped_at_its_end() {
        let mut d = desk();
        assert_eq!(says(&d.route("ask garden to restart, actually never mind")), "Okay, not sent.");
        assert_eq!(d.focus().id, "a");
    }

    #[test]
    fn a_second_answer_keeps_the_first() {
        let mut d = desk();
        d.route("switch to garden");
        for text in ["Delete 400 files?", "Still waiting."] {
            d.said("a", text);
            d.done("a");
        }
        assert!(d.announce().is_some());
        assert_eq!(d.announce(), None);
        assert_eq!(d.route("any answers?"), Route::Next);
        assert_eq!(d.take("a").as_deref(), Some("Delete 400 files?\nStill waiting."));
        assert_eq!(says(&d.route("any answers?")), "Nobody has an answer waiting.");
    }

    #[test]
    fn hearing_an_answer_leaves_no_older_message_to_correct() {
        let mut d = desk();
        d.route("switch to garden");
        d.route("make the icon blue");
        d.said("a", "Finished. Delete the old one?");
        d.done("a");
        assert_eq!(d.route("next"), Route::Next);
        assert!(d.next_waiting());
        assert_eq!(d.route("no I meant conductor"), Route::Moved);
    }

    #[test]
    fn what_only_mentions_a_command_is_a_message() {
        for text in ["add a button that says never mind", "go to shipping and add a postcode field"]
        {
            let mut d = desk();
            assert_eq!(d.route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn a_message_for_another_session_ends_the_question_and_says_so() {
        let mut d = desk();
        d.route("Tell backlog to pause the release.");
        assert_eq!(d.route("ask garden if it is done"), sent("if it is done", true));
        assert_eq!(d.note().as_deref(), Some("\"Tell backlog to pause the…\" was not sent."));
        assert_eq!(d.asked(), None);
        assert_eq!(d.route("yes"), sent("yes", false), "an answer to nothing but Garden");
    }

    #[test]
    fn a_common_word_from_a_name_is_asked_about_before_anything_is_sent() {
        for (text, rest) in [
            ("tell the garden to be green", "to be green"),
            ("ask the upgrade to show a progress bar", "to show a progress bar"),
            ("tell triage to sort by date", "to sort by date"),
            ("let the garden know when the user logs out", "when the user logs out"),
            ("demande au garden de changer", "de changer"),
        ] {
            let mut d = desk();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
            assert_eq!(d.focus().id, "a");
            assert_eq!(d.route("No."), sent(text, false), "{text}");
            let mut d = desk();
            d.route(text);
            assert_eq!(d.route("Yes."), sent(rest, true), "{text}");
        }
        let mut d = desk();
        d.route("use the delivery label");
        assert!(says(&d.route("no I meant shipping")).ends_with("yes or no?"));
        assert_eq!(d.route("no"), sent("no I meant shipping", false));
        let mut d = desk();
        assert_eq!(d.route("ask the garden session if it ran"), sent("if it ran", true));
    }

    fn busy_desk() -> Desk {
        let mut d = desk();
        let mut roster = d.roster.clone();
        for (id, name, helper) in [
            ("m", "Immich 4 upgrade", false),
            ("c", "cctui 4", false),
            ("k", "Tonbo Desk: make it right", false),
            ("g", "tegata sign-in", false),
            ("h", "Review tegata access move", true),
            ("j", "Review tonbo send logic", true),
        ] {
            roster.push(Named { id: id.into(), name: name.into(), helper });
        }
        d.set_roster(roster);
        d
    }

    #[test]
    fn a_misheard_name_is_asked_about_once_and_then_known() {
        for (text, id) in [
            ("Ask a Mitch if it is done.", "m"),
            ("Ask imitch if it is done.", "m"),
            ("Ask Emechi if it is done.", "m"),
            ("Ask Tombow Desk if it is done.", "k"),
            ("Ask Tombodesk if it is done.", "k"),
            ("Ask CC2E4 if it is done.", "c"),
            ("Ask CCTUE4 if it is done.", "c"),
            ("Ask Teigato if it is done.", "g"),
        ] {
            let mut d = busy_desk();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
            assert_eq!(d.focus().id, "a", "{text}");
            assert_eq!(d.route("Yes."), sent("if it is done.", true), "{text}");
            assert_eq!(d.focus().id, id, "{text}");
            d.route("switch to conductor");
            assert_eq!(d.route(text), sent("if it is done.", true), "{text}");
        }
        let mut d = busy_desk();
        d.route("Switch to a Mitch.");
        assert_eq!(d.route("yes"), Route::Moved);
        assert_eq!(d.focus().id, "m");
        let mut d = busy_desk();
        d.route("Ask a Mitch if it is done.");
        assert_eq!(d.route("No, no."), sent("Ask a Mitch if it is done.", false));
    }

    #[test]
    fn a_name_nobody_has_never_goes_to_the_session_in_focus_unnoticed() {
        let mut d = desk();
        let route = d.route("Ask banana if it is done.");
        assert!(says(&route).starts_with("I don't know banana. Is this for cctui Android app"));
        assert_eq!(d.route("garden"), sent("if it is done.", true));
        let mut d = desk();
        d.route("Ask banana if it is done.");
        assert_eq!(says(&d.route("no")), "Which session is it for?");
        assert_eq!(d.route("conductor"), sent("if it is done.", true));
        let mut d = desk();
        d.route("Ask banana if it is done.");
        assert_eq!(d.route("yes"), sent("Ask banana if it is done.", false));
        for text in [
            "Tell me if it is done.",
            "Ask the user if it is fine.",
            "Ask me a question about it.",
            "Dis à l'utilisateur que c'est fini.",
        ] {
            assert_eq!(desk().route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn helpers_are_named_last() {
        let mut d = busy_desk();
        assert_eq!(d.route("ask tegata if it is up"), sent("if it is up", true));
        assert_eq!(d.focus().id, "g");
        assert_eq!(d.route("switch to review tonbo"), Route::Moved);
        assert_eq!(d.focus().id, "j");
    }

    #[test]
    fn a_message_that_would_close_a_question_waits_for_a_yes() {
        let mut d = desk();
        assert_eq!(d.route("What is left?"), sent("What is left?", false));
        let line = d.hold("What is left?", Some(false)).unwrap();
        assert!(line.contains("has a question open"), "{line}");
        assert_eq!(says(&d.route("no no")), "Okay, not sent.");
        d.hold("What is left?", Some(true)).unwrap();
        let route = d.route("hello there");
        assert!(says(&route).starts_with("That was not sent."), "{route:?}");
        assert_eq!(d.route("yes"), sent("What is left?", false));
        assert_eq!(d.hold("What is left?", Some(true)), None);
        assert!(d.hold("And now?", Some(true)).is_some());
    }

    #[test]
    fn a_session_can_be_picked_by_hand() {
        let mut d = desk();
        d.route("Ask banana if it is done.");
        assert!(d.pick("i"));
        assert_eq!(d.focus().id, "i");
        assert_eq!(d.route("Is it done?"), sent("Is it done?", false));
        assert!(!d.pick("nobody"));
    }

    #[test]
    fn what_begins_with_switch_switches_or_asks_and_is_never_a_message() {
        let roster = || {
            let mut roster = desk().roster;
            roster[3].name = "overlord 4".into();
            roster.push(named("w", "WORK OVERLORD 2"));
            roster
        };
        for (text, id) in [
            ("Switch to overload work", "w"),
            ("Switch work overload too", "w"),
            ("Switch overload four", "o"),
            ("switch garden", "i"),
        ] {
            let mut d = desk();
            d.set_roster(roster());
            assert_eq!(d.route(text), Route::Moved, "{text}");
            assert_eq!(d.focus().id, id, "{text}");
        }
        for text in [
            "Switch banana",
            "Switch to the dark theme when it is night.",
            "Switch garden lamps on",
        ] {
            let mut d = desk();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
            assert_eq!(d.focus().id, "a", "{text}");
        }
        let mut d = desk();
        assert_eq!(says(&d.route("switch to android")), "You are already with cctui Android app.");
    }

    #[test]
    fn a_number_that_is_gone_is_asked_about() {
        let mut d = desk();
        assert!(says(&d.route("Ask conductor 7 if it is done.")).ends_with("yes or no?"));
        assert_eq!(d.route("yes"), sent("if it is done.", true));
        let mut d = desk();
        assert!(says(&d.route("Ask backlog nine if it is done.")).starts_with("Which one"));
        assert_eq!(d.route("shipping"), sent("if it is done.", true));
    }

    #[test]
    fn a_follow_up_takes_the_place_and_voice_of_the_session_before() {
        let mut d = desk();
        d.route("switch to garden");
        let voice = d.voice("i", None);
        d.route("switch to conductor");
        d.said("i", "Watered.");
        d.done("i");
        let next = named("i2", "Garden 5");
        d.supersede("i", &next);
        assert_eq!(d.voice("i2", None), voice);
        assert_eq!(d.announce().unwrap().0, next);
        assert_eq!(d.route("go back"), Route::Moved);
        assert_eq!(d.focus(), &next);
        assert_eq!(d.take("i2").as_deref(), Some("Watered."));
        assert!(d.knows("i2") && !d.knows("i"));
    }

    fn bubbles() -> Desk {
        let mut d = Desk::new(named("w", "Work overlord, slack and the rest"), Vec::new());
        d.fix(vec![
            (named("w", "Work"), None),
            (named("h", "Home"), Some("juno".into())),
            (named("n", "Nova"), Some("milo".into())),
        ]);
        d
    }

    #[test]
    fn only_the_short_names_the_user_gave_can_be_called() {
        for (text, id, route) in [
            ("Switch to home.", "h", Route::Moved),
            ("Switch Nova", "n", Route::Moved),
            ("Home, what is left to do?", "h", sent("what is left to do?", true)),
            ("Nova: stop.", "n", sent("stop.", true)),
        ] {
            let mut d = bubbles();
            assert_eq!(d.route(text), route, "{text}");
            assert_eq!(d.focus().id, id, "{text}");
        }
        for text in [
            "Home page needs a new title.",
            "Work on the login page first.",
            "Home is where the backup runs.",
            "Open the home folder.",
            "I will be home at six.",
            "The rest can wait.",
        ] {
            let mut d = bubbles();
            assert_eq!(d.route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn a_name_without_a_pause_is_asked_about_and_can_be_answered_by_hand() {
        let text = "Home what is left to do?";
        let mut d = bubbles();
        assert!(says(&d.route(text)).ends_with("yes or no?"));
        assert_eq!(d.asked(), Some((text.into(), vec!["h".into(), "w".into()])));
        assert_eq!(d.choose("h"), Some(sent("what is left to do?", true)));
        assert_eq!(d.asked(), None);
        let mut d = bubbles();
        d.route(text);
        assert_eq!(d.choose("w"), Some(sent(text, false)));
        assert_eq!(d.choose("w"), None);
    }

    #[test]
    fn a_follow_up_keeps_the_short_name() {
        let mut d = bubbles();
        let known = d.supersede("h", &named("h2", "Home overlord 5, bubbles and more"));
        assert_eq!(known, named("h2", "Home"));
        assert_eq!(d.route("switch to home"), Route::Moved);
        assert_eq!(d.focus().id, "h2");
        assert_eq!(d.voice("h2", None).as_deref(), Some("juno"));
    }

    #[test]
    fn answers_of_called_sessions_wait_without_a_word() {
        let mut d = bubbles();
        d.said("h", "The backup is finished.");
        d.done("h");
        assert_eq!(d.announce(), None);
        assert_eq!(d.waiting(), ["h"]);
        d.route("switch to home");
        assert_eq!(d.take("h").as_deref(), Some("The backup is finished."));
        assert!(d.waiting().is_empty());
    }

    #[test]
    fn a_short_name_without_a_comma_never_goes_to_the_wrong_one_unnoticed() {
        for (text, to, rest) in [
            ("nova delete everything", "n", "delete everything"),
            ("home restart", "h", "restart"),
            ("home did it finish", "h", "did it finish"),
            ("nova I need the logs", "n", "I need the logs"),
            ("nova lance les tests", "n", "lance les tests"),
            ("can you run the tests, Nova?", "n", "can you run the tests"),
            ("Nora, run the tests", "n", "run the tests"),
            ("Novah, run the tests", "n", "run the tests"),
            ("Homme, run the tests", "h", "run the tests"),
            ("go to home and delete the logs", "h", "and delete the logs"),
            ("yes home delete it", "h", "delete it"),
            ("thank you home", "h", "thank you"),
        ] {
            let mut d = bubbles();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
            assert_eq!(d.asked().unwrap().1, [to, "w"], "{text}");
            assert_eq!(d.route("yes please do that"), sent(rest, true), "{text}");
            assert_eq!(d.focus().id, to, "{text}");
        }
        for text in [
            "Nova.",
            "Hey nova",
            "I want to speak with nova",
            "bascule sur nova",
            "parle avec nova",
            "can I talk to Nova please",
            "change to nova",
            "merci nova",
            "est-ce que je peux parler à nova",
            "retour à nova",
        ] {
            let mut d = bubbles();
            assert_eq!(d.route(text), Route::Moved, "{text}");
            assert_eq!(d.focus().id, "n", "{text}");
        }
        for text in ["hello home", "et toi home", "à home", "for home"] {
            assert!(says(&bubbles().route(text)).ends_with("yes or no?"), "{text}");
        }
        for text in [
            "Take me home.",
            "Let's go home",
            "I will be back home",
            "Yes, home page first.",
            "Notes, please.",
            "Work on the tests.",
            "Home page is slow.",
            "Thanks.",
            "Some, not all.",
        ] {
            assert_eq!(bubbles().route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn two_at_once_are_asked_about() {
        for text in [
            "Home, check the backup and Nova, run the tests",
            "Home and Nova, stop",
            "Everyone, stop",
            "ask home and nova for a status",
            "Nova, Home and Work are the three names",
            "tell home no wait tell nova to bump the version",
            "home non pardon nova relance le serveur",
        ] {
            let mut d = bubbles();
            assert!(matches!(d.route(text), Route::Say { understood: false, .. }), "{text}");
            assert_eq!(d.focus().id, "w");
            assert!(d.asked().unwrap().1.len() >= 2, "{text}");
        }
    }

    #[test]
    fn corrections_in_other_words() {
        for text in
            ["no, not you, nova", "I was talking to nova", "non, c'était pour nova", "no nova"]
        {
            let mut d = bubbles();
            d.route("Home, push the branch.");
            let route = d.route(text);
            assert!(
                matches!(&route, Route::TakenBack { from, .. } if from == "h"),
                "{text} {route:?}"
            );
            assert_eq!(d.focus().id, "n", "{text}");
        }
        let mut d = bubbles();
        d.route("Home, push the branch.");
        assert!(says(&d.route("no work")).ends_with("yes or no?"));
    }

    #[test]
    fn a_name_further_on_is_asked_about() {
        for text in [
            "I'm done here. Home, what's for dinner?",
            "enough of that. Nova, how are the logs?",
            "this is for Nova: restart the server",
            "I have a question for home, did my wife answer",
            "buy the tickets, that's for Home",
            "for Home, buy the tickets",
            "send this to home the doctor called",
            "give Nova the new password",
            "in the Home session, run the backup",
            "Work is done, Nova, what's next?",
            "envoie à Nova le numéro du médecin",
            "Alright Nova let's continue",
            "Tell Rome to run the backup",
            "Noah, check the logs",
        ] {
            let mut d = bubbles();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
        }
        let text = "I am done with the draft. Nova, how are the logs?";
        let mut d = bubbles();
        d.route(text);
        assert_eq!(d.route("Yes."), sent(text, true), "what came before the name too");
        for text in [
            "what did nova say",
            "the nova theme is broken",
            "In work, as in life, one learns.",
            "Work on the holiday plan",
        ] {
            assert_eq!(bubbles().route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn a_name_inside_a_sentence_calls_nobody_unless_something_is_handed_to_it() {
        for (from, text) in [
            ("w", "give home the list from this morning"),
            ("w", "thanks home and move the dentist to monday"),
            ("w", "demande à home à quelle heure est le dentiste"),
            ("w", "préviens home que je serai en retard"),
            ("w", "send nova a message saying the demo is at three"),
            ("h", "hey work is staging up again"),
            ("h", "wait let me ask work who's reviewing the change"),
        ] {
            let mut d = bubbles();
            d.pick(from);
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
        }
        for (from, text) in [
            ("w", "what's the weather tomorrow home"),
            ("w", "have home check the flight prices"),
            ("w", "no home not the red one"),
            ("w", "home ajoute du lait à la liste"),
            ("w", "s'il te plaît home réserve une table"),
            ("w", "the thing with the date picker nova is it fixed"),
            ("h", "this is for work rename the variable"),
            ("h", "question for work which version are we on"),
            ("h", "did you push it work"),
            ("h", "pour work utilise postgres"),
            ("w", "check with home if we still have paint left"),
            ("w", "find out from home whether the washing machine is under warranty"),
            ("w", "that was great home can you save that recipe"),
            ("w", "il faudrait que home annule la baby sitter"),
            ("w", "fais savoir à home que j'ai acheté le pain"),
            ("h", "make sure work knows the interview was moved"),
            ("w", "home on mange quoi ce soir"),
            ("h", "could work check whether the certificate expires"),
            ("w", "the light bulb is dead home order a new one"),
            ("h", "i'd like work to look at the login bug first"),
            ("w", "when I get home I'll look at the photos"),
            ("w", "is anybody home"),
            ("w", "home insurance is due"),
            ("w", "le bouton home ne s'affiche pas"),
            ("h", "did it work"),
            ("h", "make it work without the internet"),
            ("h", "good work now commit it"),
            ("h", "work out how much we spent"),
            ("h", "what time do I have to leave for work"),
            ("w", "I'll do it from home tomorrow"),
            ("w", "can you take me home"),
            ("h", "I'm leaving work now"),
            ("h", "does the new one work"),
        ] {
            let mut d = bubbles();
            d.pick(from);
            assert_eq!(d.route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn an_open_question_lets_nothing_through() {
        let mut d = bubbles();
        d.route("home did the backup finish");
        assert!(matches!(d.route("I lost my bank card"), Route::Say { understood: false, .. }));
        assert_eq!(d.route("yes I said Home"), sent("did the backup finish", true));
        assert_eq!(
            d.route("send that to Nova instead"),
            Route::TakenBack {
                from: "h".into(),
                note: TAKEN_BACK.into(),
                text: "did the backup finish".into(),
            }
        );
        let mut d = bubbles();
        d.route("nova check the logs");
        assert_eq!(d.route("no, Home"), sent("check the logs", true));
        assert_eq!(d.focus().id, "h");
    }

    #[test]
    fn thanks_is_no_answer() {
        let mut d = bubbles();
        d.route("home yes");
        assert!(matches!(d.route("thanks"), Route::Say { understood: false, .. }));
        assert_eq!(d.route("no thanks"), sent("home yes", false));
    }

    /// Overlord, Super and Nova are in the call; Garden is only open.
    fn call() -> Desk {
        let open = [
            ("o", "overlord 7: plan the week"),
            ("s", "super claude"),
            ("n", "Nova notes"),
            ("g", "Garden upgrade"),
        ];
        let mut d = Desk::new(named("o", "overlord 7: plan the week"), Vec::new());
        d.fix(vec![
            (named("o", "Overlord"), None),
            (named("s", "Super"), None),
            (named("n", "Nova"), None),
        ]);
        d.set_open(open.map(|(id, name)| named(id, name)).to_vec());
        d
    }

    #[test]
    fn a_misheard_name_after_switch_to_is_never_a_message() {
        for text in [
            "Switch to supercode. Yeah.",
            "Switch to supercode.",
            "Switch to super code. Yeah.",
            "Okay, switch to the soup or claude",
            "switch over to supper",
            "Switch supercode",
        ] {
            let mut d = call();
            let route = d.route(text);
            if route == Route::Moved {
                assert_eq!(d.focus().id, "s", "{text}");
                continue;
            }
            assert_eq!(says(&route), "Did you mean Super?", "{text}");
            assert_eq!(d.asked().unwrap().1, ["s", "o"], "{text}");
            assert_eq!(d.route("Yes."), Route::Moved, "{text}");
            assert_eq!(d.focus().id, "s", "{text}");
        }
        for text in [
            "Switch to super claude.",
            "Switch to super cloud. Yeah.",
            "Switch to Supercloud.",
            "Switch to Super, okay",
            "Super cloud.",
        ] {
            let mut d = call();
            assert_eq!(d.route(text), Route::Moved, "{text}");
            assert_eq!(d.focus().id, "s", "{text}");
        }
    }

    #[test]
    fn a_doubtful_switch_can_be_answered_in_many_ways() {
        let mut d = call();
        d.route("Switch to supercode. Yeah.");
        assert_eq!(d.route("Super cloud."), Route::Moved, "the name again");
        d.route("switch to overlord");
        assert_eq!(d.route("Switch to supercode"), Route::Moved, "asked once");
        let mut d = call();
        d.route("Switch to supercode. Yeah.");
        let line = "Which session do you want? Or shall I send it to Overlord?";
        assert_eq!(says(&d.route("No.")), line);
        assert_eq!(d.route("Nova."), Route::Moved);
        assert_eq!(d.focus().id, "n");
        let mut d = call();
        d.route("Switch to supercode. Yeah.");
        assert_eq!(d.choose("s"), Some(Route::Moved));
        for text in
            ["Switch to supercode and ask what is left", "Switch to supercode. What is left"]
        {
            let mut d = call();
            assert_eq!(says(&d.route(text)), "Did you mean Super?", "{text}");
            let Route::Send { text: rest, moved: true } = d.route("yes") else { panic!("{text}") };
            assert_eq!(rest.to_lowercase(), "what is left");
        }
    }

    #[test]
    fn a_switch_to_somebody_outside_the_call_or_nobody_says_so() {
        for text in ["Switch to Garden.", "Switch to gardn. Yeah.", "switch to the garden session"]
        {
            let mut d = call();
            assert!(
                says(&d.route(text)).starts_with("Garden upgrade is not in this call."),
                "{text}"
            );
            assert_eq!(d.focus().id, "o");
        }
        assert_eq!(says(&call().route("Switch to.")), "Which session do you want?");
        let mut d = call();
        let long = "Switch to the dark theme when it is night outside.";
        assert!(says(&d.route(long)).ends_with("Shall I send it to Overlord?"));
        assert_eq!(d.route("yes"), sent(long, false));
        for text in ["Switch it off.", "Go to the next step.", "Go to the settings page and look."]
        {
            assert_eq!(call().route(text), sent(text, false), "{text}");
        }
    }

    #[test]
    fn a_reply_to_the_session_that_spoke_up_goes_there_once() {
        let mut d = call();
        d.answering(Some("n".into()));
        assert_eq!(d.route("Yes, delete them."), sent("Yes, delete them.", true));
        assert_eq!(d.focus().id, "n");
        assert_eq!(d.route("go back"), Route::Moved);
        assert_eq!(d.route("What is next?"), sent("What is next?", false));
        d.answering(Some("n".into()));
        assert_eq!(d.route("Super, what is next?"), sent("what is next?", true), "a name wins");
        d.answering(Some("gone".into()));
        assert_eq!(says(&d.route("Delete them.")), "Which session is it for?", "never a guess");
        assert_eq!(d.route("Nova."), sent("Delete them.", true));
        d.answering(Some("s".into()));
        assert!(d.pick("o"), "picked by hand while talking");
        assert_eq!(d.route("Fine."), sent("Fine.", false));
    }

    #[test]
    fn what_follows_a_switch_is_never_lost() {
        let with_super = || {
            let mut d = call();
            assert!(d.pick("s"));
            d
        };
        for text in [
            "Switch to superuser mode and restart the daemon.",
            "Switch to super user mode, then restart the daemon.",
        ] {
            assert_eq!(with_super().route(text), sent(text, false), "{text}");
        }
        for text in ["Switch to Super and restart it.", "Switch to super cloud. Restart it."] {
            let Route::Send { text: rest, moved: false } = with_super().route(text) else {
                panic!("{text}")
            };
            assert_eq!(rest.to_lowercase(), "restart it.", "{text}");
        }
        let mut d = with_super();
        let line = "You are already with Super. Shall I send that to it?";
        assert_eq!(says(&d.route("Switch to superuser mode.")), line);
        assert_eq!(says(&with_super().route("Switch to super user mode.")), line);
        assert_eq!(d.route("Yes."), sent("Switch to superuser mode.", false));
        assert_eq!(says(&with_super().route("Switch to Super.")), "You are already with Super.");

        for (text, rest) in [
            ("Switch to supercode restart it", "restart it"),
            ("Switch to super user mode, restart it", "restart it"),
            (
                "Switch to supercode or whatever its name was now",
                "Switch to supercode or whatever its name was now",
            ),
        ] {
            let mut d = call();
            assert_eq!(says(&d.route(text)), "Did you mean Super?", "{text}");
            assert_eq!(d.route("Yes."), sent(rest, true), "{text}");
        }
        let text = "Switch to Garden and water the plants.";
        let mut d = call();
        let line = "Garden upgrade is not in this call. Shall I send it to Overlord?";
        assert_eq!(says(&d.route(text)), line);
        assert_eq!(d.route("Yes."), sent(text, false));
    }

    #[test]
    fn a_dictated_sentence_that_begins_with_switch_to_is_asked_about_once() {
        for (text, called) in [
            ("Switch to dark mode.", "dark mode"),
            ("Switch to focus mode and restart it.", "focus mode"),
        ] {
            let mut d = call();
            let line =
                format!("Nobody in this call is called {called}. Shall I send it to Overlord?");
            assert_eq!(says(&d.route(text)), line);
            assert_eq!(d.route("Yes."), sent(text, false));
        }
        let mut d = call();
        let text = "Switch to superuser mode and restart it.";
        assert_eq!(says(&d.route(text)), "Did you mean Super?");
        d.route("No.");
        assert_eq!(d.asked().unwrap().0, text);
        assert_eq!(d.route("Yes."), sent(text, false), "whole, not half of it");
        let mut d = call();
        d.route("Switch to dark mode.");
        assert_eq!(d.choose("o"), Some(sent("Switch to dark mode.", false)), "by hand");
    }

    /// Work, Home, Super and Main are in the call, with `focus` in focus.
    fn everyday(focus: &str) -> Desk {
        let names = ["Work", "Home", "Super", "Main"];
        let mut d = Desk::new(named("work", "Work"), Vec::new());
        d.fix(names.map(|n| (named(&n.to_lowercase(), n), None)).to_vec());
        d.pick(focus);
        d
    }

    #[test]
    fn everyday_sentences_with_a_name_in_them_go_where_the_talk_is() {
        for text in [
            "How do I get this to work?",
            "I need it to work.",
            "It has to work offline.",
            "Does it work now?",
            "That doesn't work.",
            "The tests work now.",
            "Both approaches work.",
            "It should work.",
            "Will this work on the phone?",
            "Continue to work on it.",
            "Works.",
            "Works, thanks.",
            "Worked, thanks.",
            "Can you get it to work?",
            "Let's see if that works.",
            "Nice work.",
            "Make it work.",
            "I want the login to work.",
            "What's left to work on?",
            "The links work but the icons don't.",
            "Now both work.",
            "It seems to work.",
        ] {
            assert_eq!(everyday("home").route(text), sent(text, false), "{text}");
        }
        for text in [
            "Push it to main.",
            "Push to main.",
            "Merge this into main.",
            "Rebase on main.",
            "Rebase onto main.",
            "Merge main into the branch.",
            "Is main green?",
            "Check out main and pull.",
            "Is that on main already?",
            "The main branch is broken.",
            "Main is red.",
            "Compare it with main.",
            "Create a branch from main.",
            "Create a branch from main and fix it.",
            "Merge it to main please.",
            "Has it landed on main?",
            "The main thing is speed.",
            "Pull main first.",
            "Diff against main.",
            "Write the start of the main section.",
            "Rewrite the main function.",
            "Go back to the home screen.",
            "Link it to home.",
            "The button goes home.",
            "Add a back to home button.",
            "Put it on home.",
            "Is it on the home page?",
            "The home screen is slow.",
            "Show home first.",
            "Redirect to home.",
            "It redirects to home after login.",
            "Good, home looks fine now.",
            "Open home.",
            "Home looks fine.",
            "I'm going home.",
            "Super idea.",
            "That's super helpful.",
            "C'est super.",
            "C'est super, continue.",
            "Oui super.",
            "It is super slow.",
            "Super user mode is on.",
        ] {
            assert_eq!(everyday("work").route(text), sent(text, false), "{text}");
        }
        for (text, to, rest) in [
            ("Switch to main.", "main", None),
            ("Switch to main and pull.", "main", Some("pull.")),
            ("Switch to home and restart it.", "home", Some("restart it.")),
            ("Go to home.", "home", None),
            ("Go over to home.", "home", None),
            ("Switch to main pull it.", "main", Some("pull it.")),
            ("Super.", "super", None),
            ("Super!", "super", None),
            ("Super, continue.", "super", Some("continue.")),
            ("Super, thanks.", "super", Some("thanks.")),
            ("Super, merci, tu peux déployer.", "super", Some("merci, tu peux déployer.")),
            ("Okay super, deploy it.", "super", Some("deploy it.")),
        ] {
            let mut d = everyday("work");
            let route = rest.map_or(Route::Moved, |rest| sent(rest, true));
            assert_eq!(d.route(text), route, "{text}");
            assert_eq!(d.focus().id, to, "{text}");
        }
        let line = "For Main, yes or no?";
        assert_eq!(says(&everyday("work").route("Go to main and pull.")), line);
    }

    #[test]
    fn a_refused_name_is_never_the_answer() {
        let which = "Which session is it for?";
        let (sure, here) = ("Nova delete everything", "Switch to dark mode.");
        for (text, reply, to) in [
            (sure, "Not for Nova.", Ok("o")),
            (sure, "That's not for Nova.", Ok("o")),
            (sure, "That is not for Nova.", Ok("o")),
            (sure, "Pas pour Nova.", Ok("o")),
            (sure, "No, not for Nova.", Ok("o")),
            (sure, "Non, c'est pas pour Nova.", Ok("o")),
            (sure, "No, not Nova.", Ok("o")),
            (sure, "Not, uh, Nova.", Ok("o")),
            (sure, "Don't send it to Nova.", Ok("o")),
            (sure, "Not Nova, Super.", Ok("s")),
            (sure, "No, not to Nova, to Super please.", Ok("s")),
            (sure, "Super, not Nova.", Ok("s")),
            (sure, "Not that one, Super.", Ok("s")),
            (sure, "Not Overlord, Nova.", Ok("n")),
            (sure, "Not Overlord.", Err(which)),
            (sure, "Not Nova or Overlord.", Err(which)),
            (here, "Not to Overlord.", Err(which)),
            (here, "No, not to Overlord.", Err(which)),
            (here, "No, that's not for Overlord.", Err(which)),
            (here, "Not Overlord, Super.", Ok("s")),
            ("Super and Nova, stop.", "Not for Nova.", Err("Okay, not sent.")),
            ("Super and Nova, stop.", "No, not for Nova.", Err("Okay, not sent.")),
            ("Super and Nova, stop.", "Not Nova, Super.", Ok("s")),
            ("Switch to supercode.", "Not Super, Nova.", Ok("n")),
        ] {
            let mut d = call();
            assert!(matches!(d.route(text), Route::Say { .. }), "{text}");
            let route = d.route(reply);
            match to {
                Ok(to) => {
                    assert!(matches!(route, Route::Send { .. } | Route::Moved), "{text} {reply}");
                    assert_eq!(d.focus().id, to, "{text} {reply}");
                }
                Err(line) => assert_eq!(says(&route), line, "{text} {reply}"),
            }
            assert_eq!(d.note(), None, "{text} {reply}");
        }
        let mut d = everyday("work");
        d.route("Home delete everything");
        let again = says(&d.route("No, not for Home, that's wrong.")).to_owned();
        assert!(
            again.starts_with("That was not sent. First \"Home delete everything\""),
            "{again}"
        );
        let mut d = call();
        d.route(sure);
        assert!(says(&d.route("No, Nova.")).ends_with("For Nova, yes or no? Or say never mind."));
        for text in ["No, not for Nova.", "It's not for Nova.", "No, not Nova."] {
            let mut d = call();
            d.route("Push it.");
            assert_eq!(d.route(text), sent(text, false), "nothing was asked: {text}");
        }
    }

    #[test]
    fn a_plain_answer_is_for_the_session_that_has_asked_since() {
        let refusals = ["No, don't.", "Not now.", "Don't do that.", "No, it's not."];
        let plain = ["Yes.", "No.", "Yes please.", "Yes, push it and tag it."];
        for text in plain.into_iter().chain(refusals) {
            let mut d = call();
            d.route("Nova delete everything");
            d.overtaken("o");
            assert_eq!(d.route(text), sent(text, false), "{text}");
            assert_eq!(d.note().as_deref(), Some("\"Nova delete everything\" was not sent."));
            assert_eq!((d.asked(), d.focus().id.as_str()), (None, "o"));
        }
        let mut d = call();
        d.route("Nova delete everything");
        d.overtaken("o");
        assert_eq!(d.route("Nova."), sent("delete everything", true), "that names ours");
        let mut d = call();
        d.route("Nova delete everything");
        d.overtaken("o");
        assert_eq!(d.choose("n"), Some(sent("delete everything", true)), "so does a tap");
        let mut d = call();
        d.route("Switch to supercode and restart it.");
        d.overtaken("o");
        d.route("Super and Nova, stop.");
        assert!(says(&d.route("Yes.")).starts_with("That was not sent."), "a newer question");
    }

    const GONE: &str = "Switch to Garden and delete the old copies.";

    #[test]
    fn a_question_ends_when_the_talk_moves_and_a_later_yes_is_a_message() {
        for hand in [false, true] {
            let mut d = call();
            assert!(says(&d.route(GONE)).ends_with("Shall I send it to Overlord?"));
            if hand {
                assert!(d.pick("s"));
            } else {
                assert_eq!(d.route("Switch to Super."), Route::Moved);
            }
            let note = "\"Switch to Garden and delete…\" was not sent.";
            assert_eq!((d.note().as_deref(), d.asked()), (Some(note), None));
            assert_eq!(d.route("Restart the server."), sent("Restart the server.", false));
            assert_eq!(d.route("Yes."), sent("Yes.", false));
        }
        let mut d = call();
        d.route("Switch to supercode.");
        assert_eq!(d.route("Switch to Nova."), Route::Moved);
        assert_eq!(d.note(), None, "no words were waiting");
        let mut d = call();
        d.route(GONE);
        let route = d.route("Super and Nova, stop.");
        let line = "\"Switch to Garden and delete…\" was not sent. Which one: Super, or Nova?";
        assert_eq!(says(&route), line);
        assert_eq!(d.route("Nova."), sent("Super and Nova, stop.", true));
    }

    #[test]
    fn whoever_is_named_gets_the_whole_sentence() {
        let text = "Switch to superuser mode and restart it.";
        for (reply, id) in [
            ("Send it to Overlord.", "o"),
            ("Overlord.", "o"),
            ("To Overlord, please.", "o"),
            ("Yes, send it.", "o"),
            ("Send it.", "o"),
            ("Go ahead.", "o"),
            ("Yes, send it to Overlord.", "o"),
            ("No, send it to Nova.", "n"),
            ("Send that to Nova please.", "n"),
            ("To Nova.", "n"),
            ("Nova.", "n"),
        ] {
            let mut d = call();
            assert_eq!(says(&d.route(text)), "Did you mean Super?");
            let line = "Which session do you want? Or shall I send it to Overlord?";
            assert_eq!(says(&d.route("No.")), line);
            assert_eq!(d.route(reply), sent(text, id != "o"), "{reply}");
            assert_eq!(d.focus().id, id, "{reply}");
        }
        let mut d = call();
        d.route(text);
        assert_eq!(d.route("Yes, send it."), sent(text, true), "to Super, all of it");
        for reply in ["Send it to Overlord.", "Overlord.", "Yes, send it."] {
            let mut d = call();
            d.route("Switch to dark mode.");
            assert_eq!(d.route(reply), sent("Switch to dark mode.", false), "{reply}");
        }
    }

    #[test]
    fn what_only_sounds_like_a_session_not_asked_about_is_no_answer() {
        for reply in ["Imitch.", "Tombow desk."] {
            let mut d = busy_desk();
            assert!(d.by_sound(&["imitch"], 1).is_some());
            d.route("Ask banana if it is done.");
            assert!(says(&d.route(reply)).starts_with("That was not sent."), "{reply}");
            assert_eq!(d.focus().id, "a");
        }
    }

    #[test]
    fn a_no_or_the_users_own_word_ends_it() {
        let mut d = call();
        d.route("Switch to dark mode.");
        assert_eq!(says(&d.route("No.")), "Which session is it for?");
        assert_eq!(says(&d.route("No.")), "Okay, not sent.");
        assert_eq!(d.route("No."), sent("No.", false), "the question is over");
        for reply in [
            "Never mind.",
            "No, never mind.",
            "Cancel that, please.",
            "Don't send it.",
            "No, do not send it.",
            "Hmm, forget it.",
            "Non, laisse tomber.",
        ] {
            for text in ["Nova delete everything", GONE, "Super and Nova, stop."] {
                let mut d = call();
                d.route(text);
                assert_eq!(says(&d.route(reply)), "Okay, not sent.", "{reply}");
                assert_eq!(d.asked(), None);
            }
        }
    }

    #[test]
    fn a_session_that_leaves_while_it_is_asked_about_gets_nothing() {
        let leave = |d: &mut Desk| {
            d.fix(vec![(named("o", "Overlord"), None), (named("s", "Super"), None)]);
        };
        for reply in ["Yes.", "Nova.", "What is next?"] {
            let mut d = call();
            d.route("Nova restart it");
            leave(&mut d);
            let line = "Nova is not in this call any more. Shall I send it to Overlord?";
            assert_eq!(says(&d.route(reply)), line, "{reply}");
            assert_eq!(d.route("Yes."), sent("Nova restart it", false));
        }
        let mut d = call();
        d.route("Nova restart it");
        leave(&mut d);
        assert!(says(&d.choose("n").unwrap()).starts_with("Nova is not in this call"));
        assert_eq!(d.choose("n"), None, "and no longer offered");
    }

    #[test]
    fn a_plan_on_screen_is_asked_about_only_within_the_two_questions() {
        let mut d = call();
        d.route("Nova restart it");
        assert_eq!(d.route("Yes."), sent("restart it", true));
        assert!(d.hold("restart it", Some(true)).unwrap().ends_with("yes or no?"));
        assert!(says(&d.route("What is next?")).starts_with("Nothing was sent."));
        let mut d = call();
        d.route("Switch to supercode and restart it.");
        d.route("No.");
        let Route::Send { text, .. } = d.route("Nova.") else { panic!() };
        assert!(d.hold(&text, Some(true)).unwrap().ends_with("It is not sent."));
        assert_eq!(d.asked(), None);
    }

    #[test]
    fn with_one_session_left_nothing_is_asked() {
        for text in [
            GONE,
            "Switch to dark mode.",
            "Switch to supercode and restart it.",
            "Nova delete everything",
            "Super and Nova, stop.",
            "Everyone, stop",
            "Wrong session.",
        ] {
            let mut d = call();
            d.fix(vec![(named("o", "Overlord"), None)]);
            assert_eq!(d.route(text), sent(text, false), "{text}");
            assert_eq!(d.hold(text, Some(false)), None);
            let mut d = call();
            assert!(matches!(d.route(text), Route::Say { .. }), "{text}");
            d.fix(vec![(named("o", "Overlord"), None)]);
            assert_eq!(d.route("What is next?"), sent("What is next?", false));
            assert_eq!(d.asked(), None);
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Does {
        Says(&'static str),
        Taps(&'static str),
        Picks(&'static str),
        Loses(&'static str),
        Cancels,
        IsSilent,
        /// The session in focus reads out a question.
        Asks,
    }

    /// Every way to a question, then every two events after it: the sentence is
    /// sent once, or the user is told or said so.
    #[test]
    fn whatever_follows_a_question_the_sentence_is_accounted_for() {
        use Does::{Asks, Cancels, IsSilent, Loses, Picks, Says, Taps};
        let first = [
            ("Nova delete everything", "delete everything"),
            ("Switch to supercode and restart it.", "restart it"),
            ("Switch to dark mode and dim it.", "dim it"),
            (GONE, "delete the old copies"),
            ("Super and Nova, stop the tests.", "stop the tests"),
            ("Everyone, take a break.", "take a break"),
        ];
        let events = [
            Says("Yes."),
            Says("Yes, send it."),
            Says("No."),
            Says("Never mind."),
            Says("Super."),
            Says("Send it to Nova."),
            Says("Overlord."),
            Says("Not for Nova."),
            Says("No, not to Overlord."),
            Says("Switch to Super."),
            Says("Nova, what is left?"),
            Says("The weather is nice."),
            Says("Who am I talking to?"),
            Taps("s"),
            Taps("o"),
            Picks("s"),
            Loses("n"),
            Cancels,
            IsSilent,
            Asks,
        ];
        for (text, core) in first {
            for one in events {
                for two in events {
                    follow(text, core, &[one, two]);
                }
            }
        }
    }

    fn follow(text: &'static str, core: &str, events: &[Does]) {
        let why = format!("{text} {events:?}");
        let mut d = call();
        let route = d.route(text);
        assert!(matches!(route, Route::Say { understood: false, .. }), "{why}");
        let quote =
            "\"".to_owned() + &text.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
        let (mut open, mut questions, mut asked) = (true, 1, false);
        for event in events {
            let route = match *event {
                Does::Says(text) => Some(d.route(text)),
                Does::Taps(id) => d.choose(id),
                Does::Picks(id) => d.pick(id).then_some(Route::Moved),
                Does::Cancels => {
                    open &= !d.forget();
                    None
                }
                Does::Loses(id) => {
                    let left = d.roster.iter().filter(|s| s.id != id).cloned();
                    d.fix(left.map(|s| (s, None)).collect());
                    None
                }
                Does::IsSilent => None,
                Does::Asks => {
                    let focus = d.focus().id.clone();
                    d.overtaken(&focus);
                    asked = true;
                    continue;
                }
            };
            if asked && open && matches!(event, Does::Says("Yes." | "No.")) {
                assert!(
                    matches!(&route, Some(Route::Send { text, .. }) if text.len() < 5),
                    "{why}"
                );
            }
            let mut line = d.note().unwrap_or_default();
            match route {
                Some(Route::Send { text: sent, .. }) if sent.to_lowercase().contains(core) => {
                    assert!(open, "sent twice, or after it was dropped: {why}");
                    assert!(d.roster.contains(d.focus()), "{why}");
                    if let Does::Says(text) = event {
                        let refused = |name, id| text.contains(name) && d.focus().id == id;
                        assert!(!refused("Not for Nova", "n"), "{why}");
                        assert!(!refused("not to Overlord", "o"), "{why}");
                        assert!(!text.contains("weather") && !text.contains("Who"), "{why}");
                    }
                    open = false;
                }
                Some(Route::Say { line: said, .. }) => line += &said,
                _ => {}
            }
            questions += usize::from(open && line.contains('?') && d.asked().is_some());
            if open && d.asked().is_none_or(|(about, _)| about != text) {
                let own = matches!(event, Does::Says(said) if said.starts_with("No") || said.starts_with("Never"))
                    && line == "Okay, not sent.";
                assert!(own || line.contains(&quote), "gone without a word: {why} {line}");
                open = false;
            }
        }
        assert!(questions <= usize::from(TIMES), "{why}");
    }
}
