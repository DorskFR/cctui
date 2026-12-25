//! The one question the desk may have open about something the user said, and
//! what every event makes of it: all of that is [`step`].
//!
//! What holds in every case: the words are sent once, to a session the user
//! named or confirmed, or it is said that they are not sent; "yes" is an answer
//! to the question asked last; at most [`TIMES`] questions are about one
//! sentence; and with one session in the call nothing is asked.

use crate::desk::{Named, spoken_name};

/// Questions about one sentence.
pub const TIMES: u8 = 2;
/// More sessions than this are not read out as a choice.
pub const CHOICES: usize = 4;
/// So many that the user has named none.
const MANY: usize = 15;
const LISTED: usize = 5;
/// Words that tell one sentence from another.
const QUOTED: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// Whether it is for this one, whose name may only have been a word. If
    /// not, it is for the session in focus.
    Sure(Named),
    /// Whether this one is meant: the user asked to switch to a name near its.
    Near(Named),
    /// Which of these.
    Which(Vec<Named>),
    /// Whether it is for the session in focus, as nobody has the name heard.
    Here,
    /// Whether to close what waits on screen in the session in focus.
    Open,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub ask: Ask,
    /// All that was said.
    pub whole: String,
    /// The same without the words that call the session; `None` when nothing
    /// is left, so that the talk only moves there.
    pub rest: Option<String>,
    /// This one got `rest` by mistake.
    pub from: Option<Named>,
    /// Questions so far about these words.
    pub times: u8,
    /// How the name was misheard: known once the user confirms it.
    pub name: Option<String>,
    /// This one has read out a question of its own since.
    pub overtaken: Option<Named>,
}

/// What the user does while a question is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `send`: they said to send it, so all of it.
    Yes {
        send: bool,
    },
    No,
    /// These are refused, and nobody is named instead.
    Not(Vec<Named>),
    Never,
    /// Named or tapped, maybe one that has left the call.
    To {
        to: Named,
        send: bool,
    },
    /// A name several have.
    Several(Vec<Named>),
    /// Something that is no answer and calls nobody.
    Else,
    /// The talk moved, or something else was sent or asked.
    Elsewhere,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Send {
        to: Named,
        text: String,
    },
    /// There is nothing to send.
    Move(Named),
    TakeBack {
        from: Named,
        to: Named,
        text: String,
    },
    Ask(Question, String),
    /// Nothing is sent; `understood` when that is what the user wants.
    Over {
        line: Option<String>,
        understood: bool,
    },
}

/// Who is in the call.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub focus: &'a Named,
    pub roster: &'a [Named],
}

impl Call<'_> {
    fn has(&self, id: &str) -> bool {
        self.focus.id == id || self.roster.iter().any(|s| s.id == id)
    }

    pub fn alone(&self) -> bool {
        self.roster.iter().all(|s| s.id == self.focus.id)
    }
}

impl Question {
    pub fn new(ask: Ask, whole: &str, rest: Option<String>) -> Self {
        Self {
            ask,
            whole: whole.to_owned(),
            rest,
            from: None,
            times: 1,
            name: None,
            overtaken: None,
        }
    }

    /// The one it is about.
    pub const fn asked(&self) -> Option<&Named> {
        match &self.ask {
            Ask::Sure(to) | Ask::Near(to) => Some(to),
            _ => None,
        }
    }

    pub fn sessions(&mut self) -> impl Iterator<Item = &mut Named> {
        let of: &mut [Named] = match &mut self.ask {
            Ask::Sure(to) | Ask::Near(to) => std::slice::from_mut(to),
            Ask::Which(names) => names,
            Ask::Here | Ask::Open => &mut [],
        };
        of.iter_mut().chain(&mut self.from).chain(&mut self.overtaken)
    }

    /// Whose question a plain answer is for, if not this one.
    pub fn since(&self, call: Call<'_>) -> Option<Named> {
        self.overtaken.clone().filter(|s| call.has(&s.id))
    }

    /// The words it is about, and who they may be for.
    pub fn choices(&self, call: Call<'_>) -> (String, Vec<String>) {
        let ids = |names: &[Named]| -> Vec<String> {
            names.iter().filter(|s| call.has(&s.id)).map(|s| s.id.clone()).collect()
        };
        let ids = match &self.ask {
            Ask::Sure(to) | Ask::Near(to) => ids(&[to.clone(), call.focus.clone()]),
            Ask::Which(names) => ids(names),
            Ask::Here => ids(call.roster),
            Ask::Open => vec![call.focus.id.clone()],
        };
        let sent = self.rest.as_ref().filter(|_| self.from.is_some() && self.asked().is_none());
        (sent.unwrap_or(&self.whole).clone(), ids)
    }

    /// Whether the user said more than where to go, and nobody has it yet.
    const fn waits(&self) -> bool {
        let goes = self.rest.is_none() && matches!(self.ask, Ask::Near(_) | Ask::Which(_));
        self.from.is_none() && !self.whole.is_empty() && !goes
    }

    fn quote(&self) -> String {
        let words: Vec<&str> = self.whole.split_whitespace().collect();
        let more = if words.len() > QUOTED { "…" } else { "" };
        let said = words[..words.len().min(QUOTED)].join(" ");
        format!("\"{}{more}\"", said.trim_end_matches(|c: char| !c.is_alphanumeric()))
    }

    fn line(&self, call: Call<'_>) -> String {
        match &self.ask {
            Ask::Which(_) if self.from.is_some() => "Who was it for?".to_owned(),
            Ask::Which(names) => which(names),
            Ask::Sure(to) => sure(to),
            Ask::Near(to) => mean(to),
            Ask::Here => format!("Shall I send it to {}?", spoken_name(&call.focus.name)),
            Ask::Open => "Close what is open on screen and send it, yes or no?".to_owned(),
        }
    }

    /// What ends it when nobody gets the words.
    fn lost(&self) -> String {
        match &self.from {
            Some(from) => format!("Nothing was sent. It stays with {}.", spoken_name(&from.name)),
            None if self.waits() => format!("Nothing was sent. I dropped {}.", self.quote()),
            None => "Nothing was sent.".to_owned(),
        }
    }

    /// One more question about the words, unless there were enough.
    fn next(mut self, ask: Ask, line: String, call: Call<'_>) -> Step {
        if self.times >= TIMES || call.alone() {
            return Step::Over { line: Some(self.lost()), understood: false };
        }
        self.times += 1;
        self.overtaken = None;
        self.ask = ask;
        Step::Ask(self, line)
    }

    /// The question again. It says what it is about, as something else was said
    /// in between.
    fn again(self, call: Call<'_>) -> Step {
        let about = if self.waits() { format!("First {}: ", self.quote()) } else { String::new() };
        let line = format!("That was not sent. {about}{} Or say never mind.", self.line(call));
        let ask = self.ask.clone();
        self.next(ask, line, call)
    }

    fn give(self, to: Named, send: bool, call: Call<'_>) -> Step {
        if !call.has(&to.id) {
            return self.gone(&to, call);
        }
        if let Some(from) = self.from {
            if from.id == to.id {
                let line = Some(format!("{} already has it.", spoken_name(&to.name)));
                return Step::Over { line, understood: true };
            }
            return match self.rest {
                Some(text) => Step::TakeBack { from, to, text },
                None => Step::Move(to),
            };
        }
        let here = to.id == call.focus.id;
        let all = match &self.ask {
            Ask::Which(_) => false,
            Ask::Sure(_) | Ask::Here => here,
            // Another one than that: the name heard may be no name at all.
            Ask::Near(near) => here || send || (near.id != to.id && self.rest.is_some()),
            Ask::Open => true,
        };
        let text = if all || (send && self.rest.is_none()) { Some(self.whole) } else { self.rest };
        match text.filter(|text| !text.is_empty()) {
            Some(text) => Step::Send { to, text },
            None => Step::Move(to),
        }
    }

    /// The one they want has left the call.
    fn gone(mut self, to: &Named, call: Call<'_>) -> Step {
        let left = format!("{} is not in this call any more.", spoken_name(&to.name));
        if !self.waits() {
            return Step::Over { line: Some(left), understood: false };
        }
        let line = format!("{left} Shall I send it to {}?", spoken_name(&call.focus.name));
        self.rest = Some(self.whole.clone());
        match self.next(Ask::Here, line, call) {
            Step::Over { line, understood } => {
                let line = Some(format!("{left} {}", line.unwrap_or_default()));
                Step::Over { line, understood }
            }
            step => step,
        }
    }
}

/// What `reply` makes of the open question.
pub fn step(mut question: Question, reply: Reply, call: Call<'_>) -> Step {
    if let Ask::Which(names) = &mut question.ask {
        names.retain(|s| call.has(&s.id));
        if names.is_empty() {
            *names = call.roster.to_vec();
        }
    }
    let here = spoken_name(&call.focus.name);
    match (reply, &question.ask) {
        (Reply::To { to, send }, _) => question.give(to, send, call),
        (Reply::Yes { send }, Ask::Sure(to) | Ask::Near(to)) => {
            let to = to.clone();
            question.give(to, send, call)
        }
        (Reply::Yes { send }, Ask::Here | Ask::Open) => {
            question.give(call.focus.clone(), send, call)
        }
        // Neither the one asked about nor the one in focus.
        (Reply::Not(names), Ask::Sure(_)) if names.iter().any(|s| s.id == call.focus.id) => {
            let left = call.roster.iter().filter(|s| !names.contains(s)).cloned().collect();
            question.next(Ask::Which(left), "Which session is it for?".to_owned(), call)
        }
        (Reply::No | Reply::Not(_), Ask::Sure(_)) => {
            Step::Send { to: call.focus.clone(), text: question.whole }
        }
        (Reply::No | Reply::Not(_), Ask::Near(_)) if question.times < TIMES => {
            // The name may still be one, or the whole a message.
            question.rest = question.rest.map(|_| question.whole.clone());
            let line = format!("Which session do you want? Or shall I send it to {here}?");
            question.next(Ask::Here, line, call)
        }
        (Reply::No | Reply::Not(_), Ask::Here) if question.times < TIMES => {
            let line = "Which session is it for?".to_owned();
            question.next(Ask::Which(call.roster.to_vec()), line, call)
        }
        (Reply::No | Reply::Not(_) | Reply::Never, _) => {
            let line = question.from.as_ref().map_or_else(
                || "Okay, not sent.".to_owned(),
                |from| format!("Okay, it stays with {}.", spoken_name(&from.name)),
            );
            Step::Over { line: Some(line), understood: true }
        }
        (Reply::Several(names), _) => {
            let line = which(&names);
            question.next(Ask::Which(names), line, call)
        }
        (Reply::Elsewhere, _) => {
            let line = question.waits().then(|| format!("{} was not sent.", question.quote()));
            Step::Over { line, understood: false }
        }
        (Reply::Else, Ask::Sure(to) | Ask::Near(to)) if !call.has(&to.id) => {
            let to = to.clone();
            question.gone(&to, call)
        }
        (Reply::Else, _) | (Reply::Yes { .. }, Ask::Which(_)) => question.again(call),
    }
}

pub fn sure(to: &Named) -> String {
    format!("For {}, yes or no?", spoken_name(&to.name))
}

pub fn mean(to: &Named) -> String {
    format!("Did you mean {}?", spoken_name(&to.name))
}

pub fn which(names: &[Named]) -> String {
    if names.len() > MANY {
        return "Which session is it for?".to_owned();
    }
    if names.len() > CHOICES {
        return format!("{} sessions match. Say more of the name.", names.len());
    }
    let spoken: Vec<String> = names.iter().take(LISTED).map(|n| spoken_name(&n.name)).collect();
    format!("Which one: {}?", spoken.join(", or "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Named {
        Named { id: name.to_lowercase(), name: name.into(), helper: false }
    }

    fn names(names: &[&str]) -> Vec<Named> {
        names.iter().map(|n| named(n)).collect()
    }

    const WHOLE: &str = "Switch to supper and stop.";
    const REST: &str = "stop.";

    fn asks() -> [Ask; 5] {
        let which = Ask::Which(names(&["Home", "Super"]));
        [Ask::Sure(named("Home")), Ask::Near(named("Home")), which, Ask::Here, Ask::Open]
    }

    fn replies() -> Vec<Reply> {
        let mut all = vec![
            Reply::Yes { send: false },
            Reply::Yes { send: true },
            Reply::No,
            Reply::Not(names(&["Home"])),
            Reply::Not(names(&["Work"])),
            Reply::Never,
            Reply::Several(names(&["Home", "Super"])),
            Reply::Else,
            Reply::Elsewhere,
        ];
        for to in names(&["Home", "Nova", "Work"]) {
            all.push(Reply::To { to: to.clone(), send: false });
            all.push(Reply::To { to, send: true });
        }
        all
    }

    fn question(ask: Ask, rest: Option<&str>, times: u8) -> Question {
        Question { times, ..Question::new(ask, WHOLE, rest.map(str::to_owned)) }
    }

    /// What the step comes to, in a word or two.
    fn told(step: &Step) -> String {
        let what = |text: &str| if text == WHOLE { "all" } else { "rest" };
        match step {
            Step::Send { to, text } => format!("{} to {}", what(text), to.name),
            Step::Move(to) => format!("go to {}", to.name),
            Step::TakeBack { to, .. } => format!("from Nova to {}", to.name),
            Step::Ask(q, _) => match &q.ask {
                Ask::Sure(_) => "Sure?",
                Ask::Near(_) => "Near?",
                Ask::Which(_) => "Which?",
                Ask::Here => "Here?",
                Ask::Open => "Open?",
            }
            .to_owned(),
            Step::Over { line: None, .. } => "over".to_owned(),
            Step::Over { understood: true, .. } => "not sent".to_owned(),
            Step::Over { .. } => "dropped".to_owned(),
        }
    }

    /// Every event for every question, asked once, about "Switch to supper and
    /// stop." with Work in focus, and Home, Super and Nova in the call.
    #[test]
    fn the_table_of_all_questions_and_events() {
        #[rustfmt::skip]
        let table = [
            //  Sure            Near            Which           Here            Open
            ["rest to Home", "rest to Home", "Which?",       "all to Work",  "all to Work"],  // yes
            ["rest to Home", "all to Home",  "Which?",       "all to Work",  "all to Work"],  // yes, send it
            ["all to Work",  "Here?",        "not sent",     "Which?",       "not sent"],     // no
            ["all to Work",  "Here?",        "not sent",     "Which?",       "not sent"],     // not Home
            ["Which?",       "Here?",        "not sent",     "Which?",       "not sent"],     // not Work
            ["not sent",     "not sent",     "not sent",     "not sent",     "not sent"],     // never mind
            ["Which?",       "Which?",       "Which?",       "Which?",       "Which?"],       // a name two have
            ["Sure?",        "Near?",        "Which?",       "Here?",        "Open?"],        // a new sentence
            ["dropped",      "dropped",      "dropped",      "dropped",      "dropped"],      // a switch
            ["rest to Home", "rest to Home", "rest to Home", "rest to Home", "all to Home"],  // Home, or a tap
            ["rest to Home", "all to Home",  "rest to Home", "rest to Home", "all to Home"],  // send it to Home
            ["rest to Nova", "all to Nova",  "rest to Nova", "rest to Nova", "all to Nova"],  // Nova
            ["rest to Nova", "all to Nova",  "rest to Nova", "rest to Nova", "all to Nova"],  // send it to Nova
            ["all to Work",  "all to Work",  "rest to Work", "all to Work",  "all to Work"],  // Work
            ["all to Work",  "all to Work",  "rest to Work", "all to Work",  "all to Work"],  // send it to Work
        ];
        let (focus, roster) = (named("Work"), names(&["Work", "Home", "Super", "Nova"]));
        let call = Call { focus: &focus, roster: &roster };
        assert_eq!(table.len(), replies().len());
        for (reply, row) in replies().into_iter().zip(table) {
            for (ask, expected) in asks().into_iter().zip(row) {
                let q = question(ask.clone(), Some(REST), 1);
                assert_eq!(told(&step(q, reply.clone(), call)), expected, "{ask:?} {reply:?}");
                // The second question is the last one, whatever the answer.
                let q = question(ask.clone(), Some(REST), TIMES);
                let last = match expected {
                    "Which?" if matches!(ask, Ask::Sure(_)) => "dropped",
                    "Here?" | "Which?" if matches!(reply, Reply::No | Reply::Not(_)) => "not sent",
                    e if e.ends_with('?') => "dropped",
                    e => e,
                };
                assert_eq!(told(&step(q, reply.clone(), call)), last, "{ask:?} {reply:?}");
            }
        }
    }

    /// What must hold for every question, event and call, whatever the table.
    #[test]
    fn no_words_are_lost_doubled_or_sent_to_somebody_not_meant() {
        let focus = named("Work");
        let mut seen = 0;
        for roster in [&["Work", "Home", "Super", "Nova"][..], &["Work", "Nova"], &["Work"]] {
            let roster = names(roster);
            let call = Call { focus: &focus, roster: &roster };
            for ask in asks() {
                for rest in [None, Some(REST), Some(WHOLE)] {
                    for from in [None, Some(named("Nova"))] {
                        for times in 1..=TIMES {
                            for reply in replies() {
                                let q = Question {
                                    from: from.clone(),
                                    ..question(ask.clone(), rest, times)
                                };
                                holds(&q, &reply, call);
                                seen += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(seen, 3 * 5 * 3 * 2 * 2 * 15);
    }

    fn holds(q: &Question, reply: &Reply, call: Call<'_>) {
        let next = step(q.clone(), reply.clone(), call);
        let why = format!("{q:?} {reply:?} in {:?} gives {next:?}", call.roster);
        let meant = match reply {
            Reply::To { to, .. } => Some(to),
            Reply::Yes { .. } => q.asked().or(Some(call.focus)),
            Reply::Not(names) if names.contains(call.focus) => None,
            Reply::No | Reply::Not(_) if matches!(q.ask, Ask::Sure(_)) => Some(call.focus),
            _ => None,
        };
        if let Step::Send { to, .. } | Step::Move(to) | Step::TakeBack { to, .. } = &next {
            assert_eq!(Some(to), meant, "{why}");
            assert!(call.has(&to.id), "{why}");
        }
        match &next {
            Step::Send { to, text } => {
                assert!(q.whole == *text || q.rest.as_ref() == Some(text), "{why}");
                if to == call.focus && !matches!(q.ask, Ask::Which(_)) {
                    assert_eq!(*text, q.whole, "{why}");
                }
            }
            Step::Move(_) => assert_eq!(q.rest, None, "{why}"),
            Step::TakeBack { from, to, text } => {
                assert_eq!(Some(text), q.rest.as_ref(), "{why}");
                assert_eq!(Some(from), q.from.as_ref(), "{why}");
                assert_ne!(from, to, "{why}");
            }
            Step::Ask(asked, line) => {
                assert!(!call.alone(), "one session is never asked about: {why}");
                assert_eq!(asked.times, q.times + 1, "{why}");
                assert!(asked.times <= TIMES && line.contains('?'), "{why}");
                assert_eq!((&asked.whole, &asked.from), (&q.whole, &q.from), "{why}");
                if *reply == Reply::Else && q.waits() {
                    assert!(line.contains(&q.quote()) || line.contains("any more"), "{why}");
                }
            }
            Step::Over { line, understood } => {
                let wanted = matches!(reply, Reply::No | Reply::Not(_) | Reply::Never);
                assert!(line.is_some() || !q.waits(), "{why}");
                assert!(!understood || wanted || q.from.is_some(), "{why}");
                if q.waits() && !wanted {
                    assert!(line.as_ref().is_some_and(|l| l.contains(&q.quote())), "{why}");
                }
            }
        }
        if matches!(reply, Reply::Never | Reply::Elsewhere) {
            assert!(matches!(next, Step::Over { .. }), "{why}");
        }
    }
}
