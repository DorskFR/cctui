//! Who gets what the user says when one voice conversation covers several
//! sessions: names and switching, taking a message back, and the answers of
//! the other sessions waiting to be heard.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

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
    "office", "maison", "travail", "bureau",
];
/// A name that is also an everyday word is asked about wherever it stands,
/// except in the ordinary uses below: those are few, the ways to call someone
/// are not. These follow it as part of one thing: "home page", "work laptop".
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
/// The same at the start of a sentence only, where they tell of it.
const TOLD_AFTER: &[&str] = &[
    "a", "and", "are", "at", "by", "day", "days", "done", "for", "from", "has", "in", "is", "isn",
    "on", "out", "said", "says", "starts", "that", "through", "tomorrow", "was", "with", "without",
    "work", "working", "est", "etait", "dit", "en",
];
/// Before any such name they make it a thing: "the work", "a good home".
const PLAIN_BEFORE: &[&str] = &[
    "a", "about", "after", "all", "an", "any", "around", "at", "before", "best", "care", "during",
    "every", "first", "good", "great", "half", "hard", "her", "his", "in", "into", "its", "last",
    "less", "more", "much", "my", "near", "new", "nice", "of", "off", "old", "on", "or", "our",
    "own", "some", "than", "the", "their", "these", "those", "until", "your", "au", "aux",
    "bouton", "ces", "cette", "de", "des", "du", "ecran", "en", "icone", "la", "le", "les", "leur",
    "lien", "ma", "mes", "mode", "mon", "notre", "page", "sa", "ses", "son", "ton", "un", "une",
    "version", "votre",
];
/// One is or gets home.
const HOMEWARD: &[&str] = &[
    "alone",
    "always",
    "anybody",
    "anyone",
    "are",
    "arrive",
    "arrived",
    "back",
    "be",
    "been",
    "being",
    "bring",
    "bringing",
    "brought",
    "call",
    "came",
    "come",
    "comes",
    "coming",
    "drive",
    "driving",
    "drove",
    "everybody",
    "everyone",
    "finally",
    "fly",
    "flying",
    "get",
    "gets",
    "getting",
    "go",
    "goes",
    "going",
    "got",
    "head",
    "headed",
    "heading",
    "is",
    "just",
    "leave",
    "leaving",
    "left",
    "m",
    "nobody",
    "not",
    "phone",
    "re",
    "reach",
    "return",
    "ride",
    "safely",
    "someone",
    "stay",
    "staying",
    "still",
    "take",
    "taking",
    "them",
    "took",
    "walk",
    "walked",
    "walking",
    "was",
    "way",
    "went",
    "were",
];
/// Before the verb "work", by themselves or with a subject in between.
const HELPS: &[&str] = &[
    "can", "cannot", "could", "couldn", "did", "didn", "do", "does", "doesn", "don", "help",
    "helps", "let", "lets", "make", "makes", "making", "may", "might", "must", "see", "should",
    "shouldn", "will", "won", "would", "wouldn",
];
const SUBJECTS: &[&str] = &[
    "i", "we", "they", "people", "both", "always", "never", "still", "t", "leave", "leaving",
    "start",
];
/// "Go to work", "have to work".
const TO_WORK: &[&str] = &[
    "able", "back", "bike", "commute", "drive", "driving", "get", "gets", "getting", "go", "goes",
    "going", "got", "had", "hard", "has", "have", "how", "like", "need", "needs", "route", "ride",
    "start", "supposed", "train", "trying", "try", "used", "walk", "want", "wants", "way", "went",
    "due", "bus", "late", "nice", "easier", "wear",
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
    "instead", "send", "give", "this", "s", "one", "yes", "yeah", "yep", "oui", "plutot", "ai",
    "dit",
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
/// Before a name nobody is called by it: "the nova", "what did nova say".
const ABOUT: &[&str] = &[
    "the", "an", "my", "our", "this", "as", "like", "did", "does", "is", "has", "was", "from",
    "by", "of", "le", "la", "les", "un", "une", "du", "de", "comme", "dit", "fait",
];
/// After a name they tell of it.
const TELLS_OF: &[&str] = &[
    "said", "says", "is", "was", "has", "had", "thinks", "wants", "did", "does", "a", "est",
    "etait", "dit", "va",
];
/// What is handed to someone, with "to" or "for".
const HANDED: &[&str] = &[
    "send",
    "give",
    "tell",
    "pass",
    "forward",
    "message",
    "question",
    "thing",
    "note",
    "something",
    "s",
    "is",
    "that",
    "thats",
    "est",
    "it",
    "this",
    "envoie",
    "donne",
];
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
const YES: &[&str] =
    &["yes", "yeah", "yep", "yup", "correct", "right", "sure", "ok", "okay", "oui", "ouais"];
const NO: &[&str] = &["no", "nope", "nah", "non"];
/// Said along with either.
const POLITE: &[&str] = &[
    "please", "do", "that", "it", "go", "ahead", "thanks", "thank", "you", "merci", "for", "s",
    "il", "te", "plait",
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
/// More sessions than this are not read out as a choice.
const CHOICES: usize = 4;
/// So many that the user has named none.
const MANY: usize = 15;
const CANCEL: &[&str] =
    &["cancel", "never mind", "nevermind", "forget it", "annule", "laisse tomber"];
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub from: Named,
    pub text: String,
}

#[derive(Debug)]
enum Question {
    /// Which of these; `text` is for the one named.
    Which(Vec<Named>, Option<String>),
    /// Who the message `from` got by mistake was for.
    Meant { from: Named, text: String },
    /// Whether what was said is for `to`, of which only a common word was
    /// heard: then it gets `yes`, taken back from `from` if set. If not, `no`
    /// goes to the session in focus. `near`: they asked to switch, and the name
    /// was not quite that of `to`.
    Sure { to: Named, from: Option<Named>, yes: Option<String>, no: String, near: bool },
    /// `rest` was for a session called something nobody is called. If not,
    /// `text` goes to the session in focus.
    Nobody { rest: Option<String>, text: String },
    /// The session in focus waits for an answer on screen, which `text` closes.
    Open { text: String },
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
    /// Spoke up just now: what the user says next is an answer to it.
    answering: Option<String>,
    question: Option<Question>,
    /// The question was already put twice.
    insisted: bool,
    /// The last answer of each session out of focus, until its turn ends.
    drafts: HashMap<String, String>,
    /// Told to ignore a message: what they answer to that is no news.
    hushed: HashSet<String>,
    waiting: VecDeque<Waiting>,
    unannounced: VecDeque<Named>,
    hinted: bool,
    voices: Vec<String>,
    given: HashMap<String, Option<String>>,
    /// Misheard names the user confirmed, by session.
    learned: HashMap<String, String>,
    /// The one the question in progress is about.
    learning: Option<String>,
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

fn held(to: &Named, plan: bool) -> String {
    let what = if plan { "a plan" } else { "a question" };
    format!(
        "{} has {what} open on screen. Your message would close it. Send it, yes or no?",
        spoken_name(&to.name)
    )
}

fn sure(to: &Named) -> String {
    format!("For {}, yes or no?", spoken_name(&to.name))
}

fn mean(to: &Named) -> String {
    format!("Did you mean {}?", spoken_name(&to.name))
}

/// Whether `heard`, which names `to`, may as well be about something else:
/// "the router", or a single word from the middle of the name.
fn vague(to: &Named, heard: &[&str]) -> bool {
    let article = heard.first().is_some_and(|w| ARTICLES.contains(w));
    let first = name_words(&to.name).first().is_some_and(|w| alike(heard[0], w));
    !heard.contains(&"session") && (article || (heard.len() == 1 && !first))
}

fn which(names: &[Named]) -> String {
    if names.len() > MANY {
        return "Which session is it for?".to_owned();
    }
    if names.len() > CHOICES {
        return format!("{} sessions match. Say more of the name.", names.len());
    }
    format!("Which one: {}?", or_list(names))
}

fn or_list(names: &[Named]) -> String {
    let spoken: Vec<String> = names.iter().take(LISTED).map(|n| spoken_name(&n.name)).collect();
    spoken.join(", or ")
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
            answering: None,
            question: None,
            insisted: false,
            drafts: HashMap::new(),
            hushed: HashSet::new(),
            waiting: VecDeque::new(),
            unannounced: VecDeque::new(),
            hinted: false,
            voices,
            learned: HashMap::new(),
            learning: None,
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

    /// The question in progress: the message it is about, and the sessions it
    /// may be for.
    #[must_use]
    pub fn asked(&self) -> Option<(String, Vec<String>)> {
        let ids = |names: &[Named]| names.iter().map(|s| s.id.clone()).collect();
        Some(match self.question.as_ref()? {
            Question::Which(names, text) => (text.clone().unwrap_or_default(), ids(names)),
            Question::Sure { to, no, .. } => {
                (no.clone(), vec![to.id.clone(), self.focus.id.clone()])
            }
            Question::Meant { text, .. } | Question::Nobody { text, .. } => {
                (text.clone(), ids(&self.roster))
            }
            Question::Open { text } => (text.clone(), vec![self.focus.id.clone()]),
        })
    }

    /// The user wants neither: nothing is sent.
    pub fn forget(&mut self) -> bool {
        self.insisted = false;
        self.learning = None;
        self.question.take().is_some()
    }

    /// The user answered it by hand.
    pub fn choose(&mut self, id: &str) -> Option<Route> {
        let to = self.roster.iter().find(|s| s.id == id).cloned()?;
        self.insisted = false;
        self.learning = None;
        Some(match self.question.take()? {
            Question::Which(_, text) => self.deliver(to, text),
            Question::Meant { from, text } => self.take_back(from, text, to),
            Question::Sure { to: asked, from, yes, .. } if asked.id == to.id => match (from, yes) {
                (Some(from), Some(text)) => self.take_back(from, text, to),
                (_, yes) => self.deliver(to, yes),
            },
            Question::Sure { no, .. } => self.deliver(to, Some(no)),
            Question::Nobody { rest, text } => {
                let text = if to.id == self.focus.id { Some(text) } else { rest };
                self.deliver(to, text)
            }
            Question::Open { text } => {
                self.closing = true;
                self.deliver(to, Some(text))
            }
        })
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
        match &mut self.question {
            Some(Question::Which(names, _)) => names.iter_mut().for_each(swap),
            Some(Question::Meant { from, .. }) => swap(from),
            Some(Question::Sure { to, from, .. }) => {
                swap(to);
                from.iter_mut().for_each(swap);
            }
            Some(Question::Nobody { .. } | Question::Open { .. }) | None => {}
        }
        if let Some(voice) = self.given.remove(from) {
            self.given.insert(to.id.clone(), voice);
        }
        self.answering.iter_mut().filter(|id| *id == from).for_each(|id| id.clone_from(&to.id));
        if let Some(draft) = self.drafts.remove(from) {
            self.drafts.insert(to.id.clone(), draft);
        }
        self.learned.values_mut().filter(|id| *id == from).for_each(|id| id.clone_from(&to.id));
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
            return self.resolve(Found::Many(hits), rest);
        }
        let to = hits.pop()?;
        let name = spelled(name);
        if self.learned.contains_key(&name) {
            return Some(self.deliver(to, rest));
        }
        let route = self.make_sure(to, None, rest, text);
        self.learning = Some(name);
        Some(route)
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
        self.question = Some(Question::Nobody { rest, text: text.to_owned() });
        Route::Say { line, understood: false }
    }

    /// Asks with `line` whether `text` is a message for the session in focus;
    /// the one named instead gets `rest`.
    fn offer(&mut self, line: String, rest: Option<String>, text: &str) -> Route {
        self.question = Some(Question::Nobody { rest, text: text.to_owned() });
        Route::Say { line, understood: false }
    }

    /// What a switch to the session in focus is answered with.
    fn already(&self) -> Route {
        let line = format!("You are already with {}.", spoken_name(&self.focus.name));
        Route::Say { line, understood: true }
    }

    /// `open` is the plan (`true`) or question the session in focus waits with
    /// on screen: `text` is held, and this is what to ask. `None` when nothing
    /// is open or the user has already said to send it.
    pub fn hold(&mut self, text: &str, open: Option<bool>) -> Option<String> {
        let closing = std::mem::take(&mut self.closing);
        let plan = open?;
        if closing {
            return None;
        }
        self.last_sent = None;
        self.question = Some(Question::Open { text: text.to_owned() });
        Some(held(&self.focus, plan))
    }

    /// The user picked a session by hand.
    pub fn pick(&mut self, id: &str) -> bool {
        let Some(to) = self.roster.iter().find(|s| s.id == id).cloned() else { return false };
        self.question = None;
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

    fn resolve(&mut self, found: Found, text: Option<String>) -> Option<Route> {
        match found {
            Found::None => None,
            Found::One(to) => Some(self.deliver(to, text)),
            Found::Many(names) => {
                let line = which(&names);
                self.question = Some(Question::Which(names, text));
                Some(Route::Say { line, understood: false })
            }
        }
    }

    fn take_back(&mut self, from: Named, text: String, to: Named) -> Route {
        if to.id == from.id {
            return Route::Say {
                line: format!("{} already has it.", spoken_name(&to.name)),
                understood: true,
            };
        }
        self.drafts.remove(&from.id);
        self.hushed.insert(from.id.clone());
        self.move_to(to.clone());
        self.last_sent = Some((to, text.clone()));
        Route::TakenBack { from: from.id, note: TAKEN_BACK.to_owned(), text }
    }

    #[allow(clippy::too_many_lines)]
    fn answer(
        &mut self,
        question: &Question,
        learning: Option<String>,
        heard: &[&str],
    ) -> Option<Route> {
        if CANCEL.contains(&heard.join(" ").as_str()) {
            return Some(Route::Say { line: "Okay, not sent.".to_owned(), understood: true });
        }
        let (yes, no) = (only(heard, YES), only(heard, NO));
        match question {
            Question::Open { text } if yes => {
                self.closing = true;
                return Some(self.send(text.clone(), false));
            }
            Question::Open { .. } if no => {
                return Some(Route::Say { line: "Okay, not sent.".to_owned(), understood: true });
            }
            Question::Open { .. } => return None,
            Question::Nobody { text, .. } if yes => return Some(self.send(text.clone(), false)),
            Question::Nobody { rest, .. } if no => {
                self.question = Some(Question::Which(self.roster.clone(), rest.clone()));
                let line = "Which session is it for?".to_owned();
                return Some(Route::Say { line, understood: true });
            }
            Question::Sure { no: text, near: false, .. } if no => {
                return Some(self.send(text.clone(), false));
            }
            // Another session, or no switch at all: then the whole sentence.
            Question::Sure { yes: rest, no: text, .. } if no => {
                let here = spoken_name(&self.focus.name);
                let line = format!("Which session do you want? Or shall I send it to {here}?");
                return Some(self.offer(line, rest.clone(), text));
            }
            Question::Sure { to, from, yes: text, no: whole, near } => {
                let named = self.just_named(heard).filter(|_| self.fixed);
                if let Some(other) = named.clone().filter(|s| s.id != to.id) {
                    return Some(match (from, text) {
                        (Some(from), Some(text)) => {
                            self.take_back(from.clone(), text.clone(), other)
                        }
                        _ => {
                            let whole = (!near).then(|| whole.clone());
                            self.deliver(other, text.clone().or(whole))
                        }
                    });
                }
                let again = self.fixed
                    && heard.len() <= SOUND_WORDS
                    && self.likeness(to, &spelled(heard)) >= CLOSE;
                let yes =
                    yes || again || named.is_some_and(|_| !heard.iter().any(|w| only(&[w], NO)));
                let (_, used) = Self::find_first(std::slice::from_ref(to), heard);
                if !yes && (used == 0 || used < heard.len()) {
                    return None;
                }
                if let Some(name) = learning {
                    self.learned.insert(name, to.id.clone());
                }
                return Some(match (from, text) {
                    (Some(from), Some(text)) => {
                        self.take_back(from.clone(), text.clone(), to.clone())
                    }
                    _ => self.deliver(to.clone(), text.clone()),
                });
            }
            _ => {}
        }
        let heard = &heard[run_of(heard, MEANT)..];
        let among = match question {
            Question::Which(names, _) => names,
            _ => &self.roster,
        };
        let (mut found, mut used) = match question {
            Question::Which(names, _) if names.len() <= CHOICES => Self::find_first(among, heard),
            _ => self.look(heard),
        };
        if used == 0
            && let Some((mut hits, n)) = self.by_sound(heard, SOUND_WORDS)
        {
            hits.retain(|s| among.iter().any(|a| a.id == s.id));
            (found, used) = match hits.len() {
                0 => (Found::None, 0),
                1 => (Found::One(hits.remove(0)), n),
                _ => (Found::Many(hits), n),
            };
        }
        let named = heard.iter().take_while(|w| ARTICLES.contains(w)).count();
        let nth = match heard.get(named) {
            Some(&("first" | "premier" | "premiere")) => among.first(),
            Some(&("second" | "deuxieme")) => among.get(1),
            Some(&("third" | "troisieme")) => among.get(2),
            _ => None,
        };
        if let (Some(nth), Question::Which(..)) = (nth, question) {
            (found, used) = (Found::One(nth.clone()), named + 1);
        }
        if used == 0 || used + run_of(&heard[used..], TAIL) < heard.len() {
            return None;
        }
        match (question, found) {
            (_, Found::None) | (Question::Sure { .. } | Question::Open { .. }, _) => None,
            (Question::Which(_, text) | Question::Nobody { rest: text, .. }, found) => {
                self.resolve(found, text.clone())
            }
            (Question::Meant { from, text }, Found::One(to)) => {
                Some(self.take_back(from.clone(), text.clone(), to))
            }
            (Question::Meant { from, text }, Found::Many(several)) => {
                let line = which(&several);
                self.question = Some(Question::Meant { from: from.clone(), text: text.clone() });
                Some(Route::Say { line, understood: false })
            }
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
        self.question = Some(Question::Sure { to, from, yes, no: no.to_owned(), near: false });
        Route::Say { line, understood: true }
    }

    /// The question once more: what waits for its answer is not dropped
    /// without a word.
    fn insist(&mut self, question: Question) -> Route {
        let ask = match &question {
            Question::Which(names, _) => which(names),
            Question::Meant { .. } => "Who was it for?".to_owned(),
            Question::Sure { to, near: true, .. } => mean(to),
            Question::Sure { to, .. } => sure(to),
            Question::Nobody { .. } => {
                format!("Is it for {}, yes or no?", spoken_name(&self.focus.name))
            }
            Question::Open { .. } => "Close what is open and send it, yes or no?".to_owned(),
        };
        self.question = Some(question);
        self.insisted = true;
        Route::Say { line: format!("Not sent. {ask} Or say never mind."), understood: false }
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
                self.question = Some(Question::Which(self.roster.clone(), None));
                let line = "Which session do you want?".to_owned();
                return Some(Route::Say { line, understood: true });
            }
            return self.resolve(found, None);
        };
        if let Found::One(to) = found {
            // "No, I meant shipping" may be about a word, not a session.
            if wrong == 0 && plain == 0 && vague(&to, &rest[..used]) {
                return Some(self.make_sure(to, Some(from), Some(text), said.text));
            }
            return Some(self.take_back(from, text, to));
        }
        self.question = Some(Question::Meant { from, text });
        Some(Route::Say { line: "Sorry. Who was it for?".to_owned(), understood: true })
    }

    /// `text` is for the one named.
    fn which_one(&mut self, text: Option<String>) -> Route {
        self.question = Some(Question::Which(self.roster.clone(), text));
        Route::Say { line: "Which session do you want?".to_owned(), understood: true }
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
            return only.then(|| self.which_one(None));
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
                return Some(self.offer(line, None, said.text));
            }
            let line = format!("{line} Start voice in it first.");
            return Some(Route::Say { line, understood: false });
        }
        near.retain(|(score, _)| score + 10 >= best);
        if near.len() > 1 {
            let names = near.into_iter().map(|(_, s)| s).collect();
            return self.resolve(Found::Many(names), rest);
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
                        self.offer(line, None, said.text)
                    }
                });
            }
            if best >= SAME {
                return Some(self.deliver(to, rest));
            }
            let line = mean(&to);
            self.learning = Some(name);
            let no = said.text.to_owned();
            self.question = Some(Question::Sure { to, from: None, yes: rest, no, near: true });
            return Some(Route::Say { line, understood: false });
        }
        if !must {
            return None;
        }
        let called = heard[at..at + n].join(" ");
        let line = format!("Nobody in this call is called {called}. Shall I send it to {here}?");
        Some(self.offer(line, rest, said.text))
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
        if !sure && (self.in_focus(&found) || said.told_after(end).is_some()) {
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
            return self.resolve(found, None);
        }
        let asked = usize::from(matches!(heard.get(end + 1), Some(&("ask" | "tell"))));
        // "Go to shipping and add a field" is about a page as likely as not.
        let clear = asked > 0 || starts(&heard[start..], SWITCH_ONLY) > 0;
        if clear && matches!(heard[end], "and" | "et") {
            let it = usize::from(asked > 0 && matches!(heard.get(end + 2), Some(&("it" | "them"))));
            return self.resolve(found, said.after(end + 1 + asked + it));
        }
        if said.pause_after(end) {
            return self.resolve(found, said.after(end));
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
                self.resolve(found, said.after(end))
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

    /// Whether the everyday word at `i` may be the name of someone called.
    fn may_call(said: &Said<'_>, i: usize) -> bool {
        let heard = &said.heard;
        let next = heard.get(i + 1).copied();
        let last = next.is_none();
        if next.is_some_and(|w| PLAIN_AFTER.contains(&w)) {
            return false;
        }
        let Some(before) = i.checked_sub(1).map(|b| heard[b]) else {
            // "Home on mange quoi", but "work on it".
            let on = heard[i] == "home" && next == Some("on");
            return on || next.is_some_and(|w| !TOLD_AFTER.contains(&w));
        };
        if heard[..i].iter().all(|w| GREETS.contains(w)) {
            if heard[..i].iter().any(|w| HAILS.contains(w)) {
                return true;
            }
            let bare = last && matches!(before, "in" | "no");
            return !bare && next.is_none_or(|w| !TOLD_AFTER.contains(&w) || w == "and");
        }
        let earlier = &heard[..i - 1];
        let near = |n: usize, of: &[&str]| {
            earlier[earlier.len().saturating_sub(n)..].iter().any(|w| of.contains(w))
        };
        if GIVES.contains(&before) {
            return true;
        }
        // "Can work check …", "get home to plan …".
        let opens = earlier.iter().all(|w| GREETS.contains(w));
        let modal = HELPS.contains(&before) || (before == "get" && next == Some("to"));
        if opens && modal && next.is_some_and(|w| w == "to" || !TOLD_AFTER.contains(&w)) {
            return true;
        }
        let sentence = said.stop_after(i) || said.pause_after(i);
        if sentence {
            return last || next.is_some_and(|w| !TOLD_AFTER.contains(&w));
        }
        if before == "de" && near(1, &["aupres"]) {
            return true;
        }
        let praise = heard[i] == "home" && matches!(before, "good" | "great" | "nice");
        let french = before == "a" && said.text.contains("à ");
        if PLAIN_BEFORE.contains(&before) && !praise && !french {
            return false;
        }
        match (heard[i], before) {
            (_, "from") => {
                let there = near(4, &["work", "working", "works", "worked", "away", "someone"]);
                !last && !there && !matches!(next, Some("today" | "tomorrow" | "on" | "this"))
            }
            (_, "for" | "with") => !last,
            ("work", "to") => near(1, &["over"]) || !near(2, TO_WORK),
            ("home", "me" | "you" | "us" | "it") if last => {
                !near(4, &["take", "bring", "drive", "are", "get"])
            }
            ("home", w) => !HOMEWARD.contains(&w),
            ("work", "sure" | "if" | "that") if !last => true,
            ("work", w) if HELPS.contains(&w) || SUBJECTS.contains(&w) => false,
            ("work", w) => {
                let helped = near(4, HELPS);
                let yours = earlier.windows(2).any(|p| HELPS.contains(&p[0]) && p[1] == "you");
                !helped || (yours && w != "you")
            }
            _ => true,
        }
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

    /// Someone called by a short name. With a pause after it at the start it is
    /// a call. Anywhere else it is asked about, unless the sentence is plainly
    /// an ordinary one: words must not reach the session in focus because of a
    /// comma nobody heard.
    fn call_of(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
        let start = heard.iter().take_while(|w| GREETS.contains(w)).count();
        if heard.get(start).is_some_and(|w| EVERYONE.contains(w)) && said.pause_after(start + 1) {
            self.question = Some(Question::Which(self.roster.clone(), said.after(start + 1)));
            let line = "One at a time. Who is it for?".to_owned();
            return Some(Route::Say { line, understood: false });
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
            let unsure = heard[..start].iter().any(|w| matches!(*w, "for" | "pour" | "in"));
            if end == heard.len() {
                let opener = Self::opener(&to);
                if opener && start > 0 && heard[..start].iter().any(|w| !AGREES.contains(w)) {
                    return Some(self.make_sure(to, None, None, said.text));
                }
                let agrees = heard[..start].iter().any(|w| AGREES.contains(w));
                let before = &said.text[..start.checked_sub(1).map_or(0, |i| said.ends[i])];
                return Some(self.deliver(to, agrees.then(|| before.trim().to_owned())));
            }
            let rest = said.after(end);
            if unsure && pause(end) {
                return Some(self.make_sure(to, None, rest, said.text));
            }
            if pause(end) && rest.is_some() {
                return Some(self.deliver(to, rest));
            }
            let request = starts(&heard[end..], REQUEST) > 0;
            let asks = heard.get(end + 1).is_some_and(|w| matches!(*w, "it" | "that" | "you"));
            let call = if Self::opener(&to) {
                Self::may_call(said, end - 1)
            } else {
                asks || !TELLS_OF.contains(&heard[end])
            };
            if request || call {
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
        self.question = Some(Question::Which(named, Some(said.text.to_owned())));
        Some(Route::Say { line, understood: false })
    }

    /// A name further on in what was said.
    fn mentioned(&mut self, said: &Said<'_>) -> Option<Route> {
        let heard = &said.heard;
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
            let handed = to_them
                && (last || pause || starts(next, REQUEST) > 0)
                && heard[..i].iter().any(|w| HANDED.contains(w));
            let session = next.first() == Some(&"session");
            let ends_it = last && said.pause_after(i);
            let call = if Self::opener(&to) {
                (sentence && (pause || last || starts(&heard[i + 1..], REQUEST) > 0))
                    || (only_around && (pause || last))
                    || handed
                    || session
                    || ends_it
                    || Self::may_call(said, i)
            } else {
                session
                    || GIVES.contains(&before)
                    || starts(next, REQUEST) > 0 && !ABOUT.contains(&before)
                    || to_them
                    || (!ABOUT.contains(&before)
                        && (last || sentence || pause || !TELLS_OF.contains(&next[0])))
            };
            if !call {
                continue;
            }
            let text = if sentence && !last {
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
        let called = pause
            || (verb > 0 && next.first().is_none_or(|w| ASKED.contains(w)))
            || (starts(next, REQUEST) > 0 && !inflected);
        called.then(|| self.make_sure(to, None, said.after(at + 1), said.text))
    }

    /// The one session `heard` names, when it says little else.
    fn just_named(&self, heard: &[&str]) -> Option<Named> {
        let mut names = heard
            .iter()
            .enumerate()
            .filter(|(i, w)| {
                !(AROUND.contains(w) || *i > 0 && matches!(heard[i - 1], "not" | "pas"))
            })
            .map(|(_, w)| w);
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
        let to = self.just_named(heard)?;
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
                return self.resolve(Found::Many(vec![to.clone(), other]), said.after(end + 2));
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
                    found => self.resolve(found, rest),
                };
            }
            if !goes_on {
                return match found {
                    Found::One(to)
                        if self.fixed
                            && (!Self::opener(&to)
                                || starts(&heard[end..], REQUEST) > 0
                                || Self::may_call(said, end - 1)) =>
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
                found => self.resolve(found, rest),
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
        self.resolve(found, said.after(end))
    }

    /// Decides who `text` is for.
    pub fn route(&mut self, text: &str) -> Route {
        if !self.several {
            return self.send(text.to_owned(), false);
        }
        let mut spans = words(text);
        spans.retain(|(w, _)| !FILLERS.contains(&w.as_str()));
        let said = Said::new(text, &spans);
        let heard = &said.heard;
        let question = self.question.take();
        let insisted = std::mem::take(&mut self.insisted);
        let answering = self.answering.take();
        let learning = self.learning.take();
        self.closing = false;
        if let Some(route) = question.as_ref().and_then(|q| self.answer(q, learning.clone(), heard))
        {
            return route;
        }
        if said.dropped() {
            return Route::Say { line: "Okay, not sent.".to_owned(), understood: true };
        }
        let route = self
            .command(&heard.join(" "))
            .or_else(|| self.wrong(&said))
            .or_else(|| if self.fixed { self.corrected(&said) } else { None })
            .or_else(|| self.addressed(&said))
            .or_else(|| if self.fixed { self.mentioned(&said) } else { None })
            .or_else(|| if self.fixed { self.nearly(&said) } else { None });
        if let Some(route) = route {
            let open = !insisted || (self.fixed && matches!(route, Route::Say { .. }));
            if self.question.is_none() && open {
                (self.question, self.insisted) = (question, true);
            }
            return route;
        }
        match question {
            Some(question) if !insisted || self.fixed => {
                self.learning = learning;
                self.insist(question)
            }
            _ => {
                let Some(id) = answering.filter(|id| *id != self.focus.id) else {
                    return self.send(text.to_owned(), false);
                };
                if let Some(to) = self.roster.iter().find(|s| s.id == id).cloned() {
                    return self.deliver(to, Some(text.to_owned()));
                }
                self.question = Some(Question::Which(self.roster.clone(), Some(text.to_owned())));
                let line = "Which session is it for?".to_owned();
                Route::Say { line, understood: false }
            }
        }
    }

    /// A session out of focus said something; its last words are its answer.
    pub fn said(&mut self, id: &str, text: &str) {
        if !text.trim().is_empty() && self.knows(id) {
            self.drafts.insert(id.to_owned(), text.to_owned());
        }
    }

    /// Its turn is over: the answer waits, after an older one.
    pub fn done(&mut self, id: &str) {
        let Some(text) = self.drafts.remove(id) else { return };
        if self.hushed.remove(id) {
            return;
        }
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

    /// The waiting answer of `id`, which is about to be heard.
    pub fn take(&mut self, id: &str) -> Option<String> {
        self.unannounced.retain(|s| s.id != id);
        self.drafts.remove(id);
        let at = self.waiting.iter().position(|w| w.from.id == id)?;
        self.waiting.remove(at).map(|w| w.text)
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
        d.said("a", "Understood, ignoring it.");
        d.done("a");
        assert_eq!(d.announce(), None, "its answer to the correction is no news");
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
        assert!(says(&route).starts_with("Not sent. Which one"), "{route:?}");
        assert_eq!(d.route("the shipping one"), sent("to pause the release.", true));
        let mut d = desk();
        d.route("Tell backlog to pause the release.");
        d.route("fix the login button first");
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
    fn a_question_outlives_a_message_for_another_session() {
        let mut d = desk();
        d.route("Tell backlog to pause the release.");
        assert_eq!(d.route("ask garden if it is done"), sent("if it is done", true));
        assert_eq!(d.route("shipping"), sent("to pause the release.", true));
        assert_eq!(d.focus().id, "s");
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
        assert!(says(&d.route("hello there")).starts_with("Not sent."));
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
            ("can you restart the server nova", "n", "can you restart the server"),
            ("thank you home", "h", "thank you"),
            ("home tu as fini", "h", "tu as fini"),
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
            "home we need more milk",
            "Alright Nova let's continue",
            "Tell Rome to run the backup",
            "Noah, check the logs",
        ] {
            let mut d = bubbles();
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
        }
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
    fn an_everyday_word_as_a_name_is_asked_about_unless_plainly_ordinary() {
        for (from, text) in [
            ("w", "give home the list from this morning"),
            ("w", "thanks home and move the dentist to monday"),
            ("w", "what's the weather tomorrow home"),
            ("w", "have home check the flight prices"),
            ("w", "no home not the red one"),
            ("w", "home ajoute du lait à la liste"),
            ("w", "demande à home à quelle heure est le dentiste"),
            ("w", "s'il te plaît home réserve une table"),
            ("w", "préviens home que je serai en retard"),
            ("w", "send nova a message saying the demo is at three"),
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
            ("h", "hey work is staging up again"),
            ("h", "go over to work"),
            ("w", "home on mange quoi ce soir"),
            ("h", "wait let me ask work who's reviewing the change"),
            ("h", "could work check whether the certificate expires"),
            ("w", "the light bulb is dead home order a new one"),
            ("h", "i'd like work to look at the login bug first"),
        ] {
            let mut d = bubbles();
            d.pick(from);
            assert!(says(&d.route(text)).ends_with("yes or no?"), "{text}");
        }
        for (from, text) in [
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
        for text in ["I lost my bank card", "I lost my bank card", "what is going on"] {
            assert!(matches!(d.route(text), Route::Say { understood: false, .. }), "{text}");
        }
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
}
