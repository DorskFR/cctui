//! Every short course of a call with several sessions: what they answer while the user is with
//! another is heard once, and words behind a question go once to whoever was meant, or it is said
//! that they do not.

use super::*;

fn session(id: &str, name: &str) -> Named {
    Named { id: id.into(), name: name.into(), helper: false }
}

/// The same desk once more, so that every course goes on from one that has been walked already.
fn copy(d: &Desk) -> Desk {
    Desk {
        several: d.several,
        fixed: d.fixed,
        focus: d.focus.clone(),
        previous: d.previous.clone(),
        roster: d.roster.clone(),
        open: d.open.clone(),
        known: d.known.clone(),
        last_sent: d.last_sent.clone(),
        held_back: d.held_back,
        answering: d.answering.clone(),
        question: d.question.clone(),
        asks: d.asks,
        asked: d.asked,
        note: d.note.clone(),
        drafts: d.drafts.clone(),
        begun: d.begun.clone(),
        hushed: d.hushed.clone(),
        waiting: d.waiting.clone(),
        unannounced: d.unannounced.clone(),
        hinted: d.hinted,
        voices: d.voices.clone(),
        given: d.given.clone(),
        learned: d.learned.clone(),
        closing: d.closing,
    }
}

/// How many courses were walked, and what went wrong in which.
struct Walked<E> {
    cases: usize,
    wrong: Vec<String>,
    path: Vec<E>,
}

impl<E: std::fmt::Debug> Walked<E> {
    const fn new() -> Self {
        Self { cases: 0, wrong: Vec::new(), path: Vec::new() }
    }

    fn end(&self) {
        let shown = &self.wrong[..self.wrong.len().min(10)];
        assert!(shown.is_empty(), "{} of {}: {shown:#?}", self.wrong.len(), self.cases);
        println!("akashi: {{\"cases\": {}, \"complete\": true}}", self.cases);
    }
}

const NAMES: [&str; 3] = ["Conductor", "Nova", "Garden"];

#[derive(Clone, Copy, Debug)]
enum Event {
    /// A session the user is not with says something.
    Speaks(usize),
    /// Its turn is over.
    Ends(usize),
    /// The word to ignore a message reaches it.
    Told(usize),
    /// The user picks it.
    Goes(usize),
    /// The user says something for the session they are with.
    Message,
    /// "No, that was for …", the next one.
    Corrects,
    Next,
    /// There is silence for "… has an answer".
    Announces,
    /// Nova goes on in a new session.
    Renews,
}

use Event::{Announces, Corrects, Ends, Goes, Message, Next, Renews, Speaks, Told};

const EVENTS: [Event; 15] = [
    Speaks(0),
    Speaks(1),
    Speaks(2),
    Ends(0),
    Ends(1),
    Ends(2),
    Told(0),
    Goes(0),
    Goes(1),
    Goes(2),
    Message,
    Corrects,
    Next,
    Announces,
    Renews,
];

/// What is true of the call, kept apart from the desk.
#[derive(Clone)]
struct Truth {
    fixed: bool,
    ids: [&'static str; 3],
    with: usize,
    /// The user has spoken with it.
    known: [bool; 3],
    /// Its last words in a turn that goes on.
    words: [Option<String>; 3],
    /// Its answers the user has not heard.
    unheard: [Vec<String>; 3],
    /// Who has such answers, the first to have one first.
    queue: Vec<usize>,
    /// Of these, whom nothing was said of yet.
    news: Vec<usize>,
    /// Told to ignore a message: the answer to that is no news.
    told_off: [bool; 3],
    /// Whether the running turn began with that word.
    ignoring: [Option<bool>; 3],
    last: Option<&'static str>,
    hinted: bool,
    said: usize,
}

impl Truth {
    fn applies(&self, event: Event) -> bool {
        match event {
            Speaks(who) | Ends(who) | Told(who) | Goes(who) => who != self.with,
            Announces => !self.fixed,
            Renews => self.ids[1] == "n" && self.with != 1,
            Message | Corrects | Next => true,
        }
    }

    /// The user is with `to` from now on and hears all it has said meanwhile.
    fn go(&mut self, to: usize) -> Vec<String> {
        self.with = to;
        self.known[to] = true;
        self.queue.retain(|who| *who != to);
        self.news.retain(|who| *who != to);
        let mut heard = std::mem::take(&mut self.unheard[to]);
        let words = self.words[to].take();
        let told_off = std::mem::take(&mut self.told_off[to]);
        if !(told_off && self.ignoring[to] == Some(true)) {
            heard.extend(words);
        }
        heard
    }

    fn ends(&mut self, who: usize) {
        let words = self.words[who].take();
        if self.ignoring[who].take() == Some(true) && std::mem::take(&mut self.told_off[who]) {
            return;
        }
        let Some(words) = words else { return };
        if self.unheard[who].is_empty() {
            self.queue.push(who);
            if !self.fixed {
                self.news.push(who);
            }
        }
        self.unheard[who].push(words);
    }
}

/// The user moved to `to`: the engine reads out what `take` gives.
fn arrive(desk: &mut Desk, truth: &mut Truth, to: usize) -> Option<String> {
    let want = truth.go(to).join("\n");
    let got = desk.take(truth.ids[to]).unwrap_or_default();
    (got != want).then(|| format!("heard {got:?}, not {want:?}"))
}

fn routed(got: &Route, want: &Route) -> Option<String> {
    (got != want).then(|| format!("{got:?}, not {want:?}"))
}

fn correct(desk: &mut Desk, truth: &mut Truth) -> Option<String> {
    let (from, to) = (truth.with, (truth.with + 1) % 3);
    let got = desk.route(&format!("No, that was for {}.", NAMES[to]));
    let want = truth.last.map_or(Route::Moved, |text| Route::TakenBack {
        from: truth.ids[from].into(),
        note: TAKEN_BACK.into(),
        text: text.into(),
    });
    if truth.last.is_some() {
        truth.words[from] = None;
        truth.told_off[from] = true;
    }
    routed(&got, &want).or_else(|| arrive(desk, truth, to))
}

fn next(desk: &mut Desk, truth: &mut Truth) -> Option<String> {
    let got = desk.route("Next.");
    let Some(first) = truth.queue.first().copied() else {
        truth.last = Some("Next.");
        return routed(&got, &Route::Send { text: "Next.".into(), moved: false });
    };
    desk.next_waiting();
    truth.last = None;
    routed(&got, &Route::Next).or_else(|| arrive(desk, truth, first))
}

/// Does `event` to both; what is wrong then.
fn play(desk: &mut Desk, truth: &mut Truth, event: Event) -> Option<String> {
    let wrong = match event {
        Speaks(who) => {
            truth.said += 1;
            let words = format!("{} {}", NAMES[who], truth.said);
            desk.said(truth.ids[who], &words);
            truth.words[who] = truth.known[who].then_some(words);
            if truth.known[who] {
                truth.ignoring[who].get_or_insert(false);
            }
            None
        }
        Told(who) => {
            desk.began(truth.ids[who], TAKEN_BACK);
            truth.ignoring[who].get_or_insert(true);
            None
        }
        Ends(who) => {
            desk.done(truth.ids[who]);
            truth.ends(who);
            None
        }
        Goes(to) => {
            desk.pick(truth.ids[to]);
            truth.last = None;
            arrive(desk, truth, to)
        }
        Message => {
            truth.last = Some("Restart it.");
            let want = Route::Send { text: "Restart it.".into(), moved: false };
            routed(&desk.route("Restart it."), &want)
        }
        Corrects => correct(desk, truth),
        Next => next(desk, truth),
        Announces => {
            let hint = if truth.hinted { "" } else { " Say next to hear it." };
            let who = (!truth.news.is_empty()).then(|| truth.news.remove(0));
            truth.hinted |= who.is_some();
            let want = who.map(|who| {
                (truth.ids[who].to_owned(), format!("{} has an answer.{hint}", NAMES[who]))
            });
            let got = desk.announce().map(|(from, line)| (from.id, line));
            (got != want).then(|| format!("announces {got:?}, not {want:?}"))
        }
        Renews => {
            desk.supersede("n", &session("n2", NAMES[1]));
            truth.ids[1] = "n2";
            truth.told_off[1] = false;
            truth.ignoring[1] = None;
            None
        }
    };
    let queue: Vec<&str> = truth.queue.iter().map(|who| truth.ids[*who]).collect();
    wrong.or_else(|| {
        let (with, waiting) = (&desk.focus().id, desk.waiting());
        (with != truth.ids[truth.with] || waiting != queue)
            .then(|| format!("with {with}, {waiting:?} waiting, not {queue:?}"))
    })
}

fn start(fixed: bool) -> (Desk, Truth) {
    let ids = ["c", "n", "g"];
    let all: Vec<Named> = ids.iter().zip(NAMES).map(|(id, name)| session(id, name)).collect();
    let mut desk = Desk::new(all[0].clone(), Vec::new());
    if fixed {
        desk.fix(all.into_iter().map(|s| (s, None)).collect());
    } else {
        desk.set_roster(all);
    }
    let truth = Truth {
        fixed,
        ids,
        with: 0,
        known: [true, fixed, fixed],
        words: [None, None, None],
        unheard: [Vec::new(), Vec::new(), Vec::new()],
        queue: Vec::new(),
        news: Vec::new(),
        told_off: [false; 3],
        ignoring: [None; 3],
        last: None,
        hinted: false,
        said: 0,
    };
    (desk, truth)
}

fn walk(walked: &mut Walked<Event>, desk: &Desk, truth: &Truth, left: usize) {
    for event in EVENTS.into_iter().filter(|event| truth.applies(*event)) {
        let (mut desk, mut truth) = (copy(desk), truth.clone());
        walked.cases += 1;
        walked.path.push(event);
        if let Some(wrong) = play(&mut desk, &mut truth, event) {
            walked.wrong.push(format!("{:?}: {wrong}", walked.path));
        } else if left > 1 {
            walk(walked, &desk, &truth, left - 1);
        }
        walked.path.pop();
    }
}

/// What a session of the call answers while the user is with another waits in order, is announced
/// once and heard once, when the user goes there; only the answer to "ignore my message" is not
/// kept, in the turn that word began, and that ends with the turn or when the user goes there. A correction takes back only what
/// was said last, and only from who got it. Every course of up to four events (three among named
/// sessions) after each of three beginnings, the calls made as the engine makes them. Assumed: what
/// the session in focus says is read out by the engine.
#[test]
fn answers_of_the_others_are_kept_and_heard_once() {
    let mut walked = Walked::new();
    for (fixed, before, left) in [
        (false, &[Message, Corrects][..], 4),
        (false, &[Goes(1), Goes(2), Goes(0), Speaks(1), Ends(1), Speaks(2)][..], 4),
        (true, &[Message, Corrects, Speaks(2)][..], 3),
    ] {
        let (mut desk, mut truth) = start(fixed);
        walked.path.clear();
        for event in before {
            assert_eq!(play(&mut desk, &mut truth, *event), None, "{before:?}");
            walked.path.push(*event);
        }
        walk(&mut walked, &desk, &truth, left);
    }
    walked.end();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Says(&'static str),
    /// Speech that answers Nova, which spoke up before.
    Answers,
    Taps(&'static str),
    Picks(&'static str),
    Leaves(&'static str),
    /// Only the session in focus stays.
    AllLeave,
    /// The session in focus reads out a question of its own.
    Asks,
    Cancels,
}

use Does::{AllLeave, Answers, Asks, Cancels, Leaves, Picks, Says, Taps};

const DOES: [Does; 14] = [
    Says("Yes."),
    Says("No."),
    Says("Never mind."),
    Says("Nova."),
    Says("Overlord."),
    Says("Switch to Super."),
    Says("What is next?"),
    Answers,
    Taps("n"),
    Picks("s"),
    Leaves("n"),
    AllLeave,
    Asks,
    Cancels,
];

/// Where the talk about one sentence stands.
#[derive(Clone)]
struct Talk {
    sentence: &'static str,
    /// Every session has a plan open on screen.
    screen: bool,
    /// The last question about it, without what it quotes.
    heard: String,
    /// The session in focus has asked something since.
    overtaken: bool,
}

/// What reached whom, and what the user was told.
type Outcome = (Option<(String, String)>, String);

/// Follows `route` as the engine does.
fn follow(desk: &mut Desk, route: Route, screen: bool) -> Outcome {
    let text = match route {
        Route::Say { line, .. } => return (None, line),
        Route::Send { text, .. } | Route::TakenBack { text, .. } => Some(text),
        Route::Moved | Route::Next => None,
    };
    let note = desk.note().unwrap_or_default();
    let Some(text) = text else { return (None, note) };
    if let Some(line) = desk.hold(&text, screen.then_some(true)) {
        return (None, format!("{note} {line}"));
    }
    (Some((desk.focus().id.clone(), text)), note)
}

fn stay(desk: &mut Desk, stays: impl Fn(&Named) -> bool) {
    let left = desk.roster.iter().filter(|s| stays(s)).cloned();
    let left = left.map(|s| (s, None)).collect();
    desk.fix(left);
}

fn act(desk: &mut Desk, does: Does, screen: bool) -> Outcome {
    let focus = desk.focus().id.clone();
    let route = match does {
        Says(text) => Some(desk.route(text)),
        Answers => {
            desk.answering(Some("n".into()));
            Some(desk.route("Retry the backup."))
        }
        Taps(id) => desk.choose(id),
        Picks(id) => desk.pick(id).then_some(Route::Moved),
        Leaves(id) => {
            stay(desk, |s| s.id != id);
            None
        }
        AllLeave => {
            stay(desk, |s| s.id == focus);
            None
        }
        Asks => {
            desk.overtaken(&focus);
            None
        }
        Cancels => {
            desk.forget();
            None
        }
    };
    route.map_or_else(Outcome::default, |route| follow(desk, route, screen))
}

fn is_ours(text: &str) -> bool {
    text.to_lowercase().contains("restart it")
}

/// A line without what it quotes of the user.
fn unquoted(line: &str) -> String {
    line.split('"').step_by(2).collect()
}

impl Talk {
    fn applies(&self, desk: &Desk, does: Does) -> bool {
        match does {
            Answers | Asks => !self.overtaken,
            Leaves(id) => desk.focus().id != id && desk.roster.iter().any(|s| s.id == id),
            Picks(id) => desk.roster.iter().any(|s| s.id == id),
            AllLeave => !desk.call().alone(),
            _ => true,
        }
    }

    /// Whether the user meant `to` to get the sentence, `focus` having been in focus.
    fn meant(&self, does: Does, to: &str, focus: &str) -> bool {
        let name = match to {
            "o" => "Overlord",
            "s" => "Super",
            _ => "Nova",
        };
        match does {
            Says("Yes.") => {
                let closes = to == focus && self.heard.contains("Close what is open");
                !self.overtaken && (closes || self.heard.contains(name))
            }
            Says("No.") => !self.overtaken && to == focus && self.heard.contains("For Nova"),
            Says("Nova.") | Taps("n") => to == "n",
            Says("Overlord.") => to == "o",
            Says("Switch to Super.") => to == "s",
            _ => false,
        }
    }

    /// Whether `line`, or the user, says that nobody gets the sentence.
    fn told(&self, does: Does, line: &str) -> bool {
        let refused = matches!(does, Cancels | Says("Never mind."))
            || (does == Says("No.") && !self.overtaken);
        let begins: Vec<&str> = self.sentence.split_whitespace().take(2).collect();
        let quoted =
            |words: &str| line.to_lowercase().contains(&format!("\"{}", words.to_lowercase()));
        refused
            || line.contains("It is not sent.")
            || quoted(&begins.join(" "))
            || quoted("restart it")
    }

    /// What is wrong with what `does` led to, and whether the sentence still waits.
    fn check(&self, before: &Desk, desk: &Desk, does: Does, outcome: &Outcome) -> (String, bool) {
        let (given, line) = outcome;
        let open = desk.asked().is_some_and(|(about, _)| is_ours(&about));
        let focus = before.focus().id.as_str();
        let alone = before.call().alone();
        let ours = given.as_ref().filter(|(_, text)| is_ours(text));
        let mut wrong = Vec::new();
        if let Some((to, _)) = ours {
            if open {
                wrong.push("sent and still asked about");
            }
            if !self.meant(does, to, focus) {
                wrong.push("sent to somebody not meant");
            }
            if self.screen && !alone && !self.heard.contains("on screen") {
                wrong.push("closes a plan nobody was told of");
            }
            if to != focus && !before.roster.iter().any(|s| s.id == *to) {
                wrong.push("sent to somebody who has left");
            }
        } else if !open && !self.told(does, line) {
            wrong.push("gone without a word");
        }
        if open && matches!(does, Cancels | Picks(_)) {
            wrong.push("still asked about");
        }
        if let Says(text @ ("Yes." | "No.")) = does
            && self.overtaken
            && !given.as_ref().is_some_and(|(to, got)| to == focus && got == text)
            && !(self.screen && line.contains("on screen"))
        {
            wrong.push("the session that asked last gets no answer");
        }
        if matches!(does, Answers | Says("What is next?")) {
            let known = ["ot sent", "othing was sent", "any more", "on screen"];
            if given.is_none() && !known.iter().any(|told| line.contains(told)) {
                wrong.push("the message is gone without a word");
            }
        }
        if does == Answers && given.as_ref().is_some_and(|(to, _)| to != "n") {
            wrong.push("an answer to Nova goes to another");
        }
        (wrong.join(", "), open)
    }
}

fn talk_on(walked: &mut Walked<Does>, before: &Desk, talk: &Talk, left: usize) {
    for does in DOES.into_iter().filter(|does| talk.applies(before, *does)) {
        let mut desk = copy(before);
        let outcome = act(&mut desk, does, talk.screen);
        let (wrong, open) = talk.check(before, &desk, does, &outcome);
        walked.cases += 1;
        walked.path.push(does);
        if !wrong.is_empty() {
            let (sentence, path) = (talk.sentence, &walked.path);
            let line = format!("{sentence} {path:?}: {wrong}, {outcome:?}, screen {}", talk.screen);
            walked.wrong.push(line);
        } else if open && left > 1 {
            let mut talk = talk.clone();
            talk.overtaken |= does == Asks;
            let line = unquoted(&outcome.1);
            if line.contains('?') {
                talk.heard = line;
                talk.overtaken = false;
            }
            talk_on(walked, &desk, &talk, left - 1);
        }
        walked.path.pop();
    }
}

/// Overlord, in focus, Super and Nova are in the call.
fn call() -> Desk {
    let names = [("o", "Overlord"), ("s", "Super"), ("n", "Nova")];
    let titles = [("o", "overlord 7: plan the week"), ("s", "super claude"), ("n", "Nova notes")];
    let mut desk = Desk::new(session("o", "Overlord"), Vec::new());
    desk.fix(names.map(|(id, name)| (session(id, name), None)).to_vec());
    desk.set_open(titles.map(|(id, name)| session(id, name)).to_vec());
    desk
}

/// A sentence behind a question reaches once whom the user named or said yes to, a yes being for
/// the question heard last, and never closes a plan unsaid; else the user is told or said so. Each
/// kind of question, with and without a plan on every screen, and all that happens in three further
/// steps, followed as the engine does. Assumed: nobody speaks up while a question is open, which
/// the browser sees to.
#[test]
fn a_sentence_behind_a_question_is_sent_once_or_accounted_for() {
    let mut walked = Walked::new();
    for sentence in [
        "Nova restart it",
        "Switch to supercode and restart it.",
        "Switch to dark mode and restart it.",
        "Super and Nova, restart it.",
        "Restart it.",
    ] {
        for screen in [false, true] {
            let mut desk = call();
            let route = desk.route(sentence);
            let (given, line) = follow(&mut desk, route, screen);
            if given.is_some() {
                assert_eq!((sentence, screen), ("Restart it.", false), "sent without a question");
                continue;
            }
            let talk = Talk { sentence, screen, heard: unquoted(&line), overtaken: false };
            talk_on(&mut walked, &desk, &talk, 3);
        }
    }
    walked.end();
}
