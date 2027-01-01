//! An app on a person's computer that sees or controls something there, lent to one
//! session of theirs.
//!
//! Every pod holds the same state in memory, told over the bus. A pod that starts
//! knows of no loan. The app that still has one names it, and only then the pod
//! takes it from the database; an app ends one that no pod and no row knows. The
//! person's words are kept for [`WORDS_COUNT`] and written nowhere.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cctui_proto::ws::{DaemonFrameDown, LentTicket, ServerEvent};
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

/// The app asks at least every [`ASKS`]; silent for this long, it isn't running.
const HERE: Duration = Duration::from_mins(1);
/// How long one question of the app's waits for something new.
pub const ASKS: Duration = Duration::from_secs(20);
/// How long the person's words can allow something.
const WORDS_COUNT: Duration = Duration::from_mins(2);
/// A loan lasts until the person takes it back. One they forgot ends this long after
/// their last word to its session, in a call too.
pub const SILENT: Duration = Duration::from_hours(24);
const MOST_WORDS: usize = 20;
const LONGEST_WORDS: usize = 4000;

/// One app on one machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct At {
    pub machine: Uuid,
    /// The id of the app's plugin.
    pub app: String,
}

/// What proves to an app that a call comes from the session it is lent to. Only the
/// app and the daemon of its machine get it, and no log may show it.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ticket(Uuid);

impl Ticket {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Ticket {
    /// For the database. `None` without a vault key: it is never written in the open.
    #[must_use]
    pub fn sealed(self, key: &[u8]) -> Option<String> {
        (!key.is_empty()).then(|| crate::crypto::encrypt(&self.0.to_string(), key))
    }

    #[must_use]
    pub fn unsealed(sealed: &str, key: &[u8]) -> Option<Self> {
        if key.is_empty() {
            return None;
        }
        crate::crypto::decrypt(sealed, key)?.parse().ok().map(Self)
    }
}

impl Default for Ticket {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(..)")
    }
}

/// The right of one session to use an app of its machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loan {
    pub id: Uuid,
    pub ticket: Ticket,
    pub user_id: Uuid,
    pub session_id: String,
    /// What the person calls the session: the app shows it on the screen.
    pub name: String,
    /// Never set. A server before 0.37.0-beta.61 can't read a loan without it, and ends one that
    /// has it set together with the call.
    #[serde(default)]
    pub call: bool,
}

/// What pods tell each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum News {
    Here {
        at: At,
        user_id: Uuid,
    },
    Lent {
        at: At,
        loan: Loan,
    },
    /// The app still has this loan and a pod that started anew read it again. A pod
    /// before this news skips it alone, and tells an app that asks there "nobody".
    Back {
        at: At,
        loan: Loan,
        /// How long ago the person last gave a sign of life in its session.
        quiet_secs: u64,
    },
    /// This loan is over; a newer one stays.
    Over {
        at: At,
        loan: Uuid,
    },
    /// The app itself has heard of this loan.
    Told {
        at: At,
        loan: Uuid,
    },
    /// `n` grows with each of them; the same `key` is the same message again.
    /// Empty words: the person said something that isn't known to be their own.
    Words {
        at: At,
        loan: Uuid,
        n: i64,
        key: String,
        text: String,
        /// The person is surely there: the loan goes on.
        #[serde(default)]
        there: bool,
    },
    /// This command brings somebody else's message to the session, and may wait at
    /// the daemon until long after it was sent.
    Waits {
        session_id: String,
        command: Uuid,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Words {
    pub n: i64,
    pub text: String,
}

struct Place {
    user_id: Uuid,
    seen: Instant,
    loan: Option<Loan>,
    /// The loan the app has heard of.
    told: Option<Uuid>,
    /// When the person lent it, or last said something to its session.
    spoken: Instant,
    /// How long they had been silent when this pod learned of the loan.
    quiet: Duration,
    words: VecDeque<Heard>,
}

struct Heard {
    at: Instant,
    key: String,
    words: Words,
}

/// Who has an app from now on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub user_id: Uuid,
    pub at: At,
    pub session_id: Option<String>,
    ticket: Option<Ticket>,
}

impl Change {
    /// For the daemon of the machine: it vouches to the app for the session's calls.
    #[must_use]
    pub fn ticket(&self) -> DaemonFrameDown {
        let ticket = |(session_id, Ticket(ticket))| LentTicket { session_id, ticket };
        let loan = self.session_id.clone().zip(self.ticket).map(ticket);
        DaemonFrameDown::Lent { app: self.at.app.clone(), loan }
    }

    #[must_use]
    pub fn told(self) -> ServerEvent {
        let Self { user_id, at: At { machine, app }, session_id, .. } = self;
        ServerEvent::LendingChanged { user_id, app, machine_id: machine, session_id }
    }
}

pub struct Lending {
    places: DashMap<At, Place>,
    changed: watch::Sender<u64>,
    /// As in [`News::Waits`], of every session: a loan may begin meanwhile.
    waits: DashMap<Uuid, (String, Instant)>,
    /// Loans that are over: the database may learn of it a moment later.
    over: DashMap<Uuid, Instant>,
}

/// How many ends are remembered, and how long the database may take to have them.
const MOST_OVER: usize = 2000;
const WRITTEN_BY_THEN: Duration = Duration::from_hours(1);

/// More than ever wait at once, and longer than any does.
const MOST_WAITS: usize = 2000;
const LONGEST_WAIT: Duration = Duration::from_hours(48);

impl Default for Lending {
    fn default() -> Self {
        Self {
            places: DashMap::new(),
            changed: watch::Sender::new(0),
            waits: DashMap::new(),
            over: DashMap::new(),
        }
    }
}

impl Lending {
    pub(crate) fn note(&self, news: &News, now: Instant) -> Option<Change> {
        let change = self.apply(news, now);
        if change.is_some() || matches!(news, News::Words { .. }) {
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
        }
        change
    }

    fn apply(&self, news: &News, now: Instant) -> Option<Change> {
        match news {
            News::Here { at, user_id } => {
                let new = || Place {
                    user_id: *user_id,
                    seen: now,
                    loan: None,
                    told: None,
                    spoken: now,
                    quiet: Duration::ZERO,
                    words: VecDeque::new(),
                };
                let mut place = self.places.entry(at.clone()).or_insert_with(new);
                let back = now.duration_since(place.seen) > HERE;
                let first = place.seen == now && place.loan.is_none() && place.words.is_empty();
                if place.user_id != *user_id {
                    *place = new();
                }
                place.seen = now;
                let change = (first || back).then(|| Self::holder(at, &place));
                drop(place);
                change
            }
            News::Lent { at, loan } => {
                let mut place = self.places.get_mut(at)?;
                if place.user_id != loan.user_id {
                    return None;
                }
                place.words.clear();
                place.spoken = now;
                place.quiet = Duration::ZERO;
                place.loan = Some(loan.clone());
                let change = Self::holder(at, &place);
                drop(place);
                Some(change)
            }
            News::Back { at, loan, quiet_secs } => {
                if self.is_known_over(loan.id) {
                    return None;
                }
                let mut place = self.places.get_mut(at)?;
                // One that is here already goes on with its words, or is newer.
                if place.user_id != loan.user_id || place.loan.is_some() {
                    return None;
                }
                place.words.clear();
                place.spoken = now;
                place.quiet = Duration::from_secs(*quiet_secs);
                place.told = Some(loan.id);
                place.loan = Some(loan.clone());
                let change = Self::holder(at, &place);
                drop(place);
                Some(change)
            }
            News::Over { at, loan } => {
                if self.over.len() >= MOST_OVER {
                    self.over.retain(|_, since| now.duration_since(*since) < WRITTEN_BY_THEN);
                }
                self.over.insert(*loan, now);
                let mut place = self.places.get_mut(at)?;
                place.loan.take_if(|l| l.id == *loan)?;
                place.words.clear();
                let change = Self::holder(at, &place);
                drop(place);
                Some(change)
            }
            News::Waits { session_id, command } => {
                if self.waits.len() >= MOST_WAITS {
                    self.waits.retain(|_, (_, since)| now.duration_since(*since) < LONGEST_WAIT);
                }
                self.waits.insert(*command, (session_id.clone(), now));
                None
            }
            News::Told { at, loan } => {
                self.places.get_mut(at)?.told = Some(*loan);
                None
            }
            News::Words { at, loan, n, key, text, there } => {
                let mut place = self.places.get_mut(at)?;
                let again = place.words.iter().any(|h| h.key == *key);
                if !again && place.loan.as_ref().is_some_and(|l| l.id == *loan) {
                    if *there {
                        place.spoken = now;
                        place.quiet = Duration::ZERO;
                    }
                    // Each pod numbers by its own clock. What comes out of order still has to
                    // be heard, and as its place is unknown it allows nothing.
                    let last = place.words.back().map_or(i64::MIN, |h| h.words.n);
                    let words = if *n > last {
                        Words { n: *n, text: text.clone() }
                    } else {
                        Words { n: last + 1, text: String::new() }
                    };
                    place.words.push_back(Heard { at: now, key: key.clone(), words });
                    if place.words.len() > MOST_WORDS {
                        place.words.pop_front();
                    }
                }
                None
            }
        }
    }

    /// The session that somebody else's message has just reached by `command`.
    #[must_use]
    pub fn waited(&self, command: Uuid) -> Option<String> {
        self.waits.remove(&command).map(|(_, (session_id, _))| session_id)
    }

    fn holder(at: &At, place: &Place) -> Change {
        let session_id = place.loan.as_ref().map(|l| l.session_id.clone());
        let ticket = place.loan.as_ref().map(|l| l.ticket);
        Change { user_id: place.user_id, at: at.clone(), session_id, ticket }
    }

    /// The running apps of `user`, and who has each.
    #[must_use]
    pub fn of(&self, user: Uuid) -> Vec<Change> {
        let now = Instant::now();
        let runs = |p: &Place| p.user_id == user && now.duration_since(p.seen) <= HERE;
        self.places.iter().filter(|p| runs(p)).map(|p| Self::holder(p.key(), &p)).collect()
    }

    /// The apps of a machine, and who has each.
    #[must_use]
    pub fn at_machine(&self, machine: Uuid) -> Vec<Change> {
        let here = self.places.iter().filter(|p| p.key().machine == machine);
        here.map(|p| Self::holder(p.key(), &p)).collect()
    }

    /// The apps that `session` has, and with which loan.
    #[must_use]
    pub fn loans_of(&self, session: &str) -> Vec<(At, Loan)> {
        self.loans(|l| l.session_id == session)
    }

    #[must_use]
    pub fn lent_by(&self, user: Uuid) -> Vec<String> {
        let given = self.loans(|l| l.user_id == user);
        given.into_iter().map(|(_, l)| l.session_id).collect()
    }

    fn loans(&self, which: impl Fn(&Loan) -> bool) -> Vec<(At, Loan)> {
        let of = |p: &Place| p.loan.clone().filter(|l| which(l));
        self.places.iter().filter_map(|p| Some((p.key().clone(), of(&p)?))).collect()
    }

    /// Every loan this server knows of.
    #[must_use]
    pub fn all(&self) -> Vec<(At, Loan)> {
        self.loans(|_| true)
    }

    /// Every loan of the app, on whatever machine and by whomever.
    #[must_use]
    pub fn of_app(&self, app: &str) -> Vec<(At, Loan)> {
        let mut all = self.loans(|_| true);
        all.retain(|(at, _)| at.app == app);
        all
    }

    /// The loan of the app and the words that came after `after`.
    #[must_use]
    pub fn orders(&self, at: &At, after: i64) -> (Option<Loan>, Vec<Words>) {
        let now = Instant::now();
        let Some(place) = self.places.get(at) else { return (None, vec![]) };
        let fresh = |h: &&Heard| h.words.n > after && now.duration_since(h.at) <= WORDS_COUNT;
        (place.loan.clone(), place.words.iter().filter(fresh).map(|h| h.words.clone()).collect())
    }

    /// Whether the app asks for a loan it had been told of already. It has started
    /// anew, and what was said before must not count twice.
    #[must_use]
    pub fn had(&self, at: &At, loan: Uuid) -> bool {
        self.places.get(at).is_some_and(|p| p.told == Some(loan))
    }

    #[must_use]
    pub fn silent(&self, at: &At) -> bool {
        self.silent_at(at, Instant::now())
    }

    fn silent_at(&self, at: &At, now: Instant) -> bool {
        self.places.get(at).is_some_and(|p| now.duration_since(p.spoken) + p.quiet > SILENT)
    }

    /// Whether this pod has heard that the loan is over.
    #[must_use]
    pub fn is_known_over(&self, loan: Uuid) -> bool {
        self.over.contains_key(&loan)
    }

    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

/// `text` cut to what an app looks at.
#[must_use]
pub fn words(text: &str) -> String {
    text.chars().take(LONGEST_WORDS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Desk {
        lending: Lending,
        at: At,
        user_id: Uuid,
        now: Instant,
    }

    impl Desk {
        fn new() -> Self {
            let at = At { machine: Uuid::new_v4(), app: "demo".into() };
            let user_id = Uuid::new_v4();
            let desk =
                Self { lending: Lending::default(), at: at.clone(), user_id, now: Instant::now() };
            desk.note(&News::Here { at, user_id });
            desk
        }

        fn note(&self, news: &News) -> Option<Change> {
            self.lending.note(news, self.now)
        }

        fn lend(&self, session: &str) -> Uuid {
            let (id, user_id) = (Uuid::new_v4(), self.user_id);
            let (session_id, name) = (session.to_owned(), session.to_uppercase());
            let loan = Loan { id, ticket: Ticket::new(), user_id, session_id, name, call: false };
            self.note(&News::Lent { at: self.at.clone(), loan });
            id
        }

        fn say(&self, loan: Uuid, n: i64, text: &str) {
            self.comes(loan, n, text, true);
        }

        fn comes(&self, loan: Uuid, n: i64, text: &str, there: bool) {
            let (key, text) = (format!("m-{text}"), text.to_owned());
            self.note(&News::Words { at: self.at.clone(), loan, n, key, text, there });
        }

        fn heard(&self, after: i64) -> Vec<String> {
            let (_, words) = self.lending.orders(&self.at, after);
            words.into_iter().map(|w| w.text).collect()
        }
    }

    #[test]
    fn a_loan_that_comes_back_ends_when_it_would_have_ended() {
        let d = Desk::new();
        let id = d.lend("a");
        d.say(id, 1, "open the mail");
        let loan = d.lending.orders(&d.at, 0).0.unwrap();
        let back = |quiet_secs| News::Back { at: d.at.clone(), loan: loan.clone(), quiet_secs };
        assert!(d.note(&back(5)).is_none(), "it is here");
        assert_eq!(d.heard(0), ["open the mail"], "and keeps its words");

        let mut anew = Desk::new();
        anew.at = d.at.clone();
        anew.note(&News::Here { at: d.at.clone(), user_id: d.user_id });
        assert!(anew.note(&back(SILENT.as_secs() - 60)).is_some());
        assert!(anew.lending.had(&d.at, id), "the app has heard of it");
        let later = |minutes| anew.now + Duration::from_mins(minutes);
        assert!(!anew.lending.silent_at(&d.at, later(0)));
        assert!(anew.lending.silent_at(&d.at, later(2)), "the time before counts");

        anew.note(&News::Over { at: d.at.clone(), loan: id });
        assert!(anew.note(&back(5)).is_none(), "over stays over");
        assert!(anew.lending.orders(&d.at, 0).0.is_none());
    }

    #[test]
    fn a_ticket_is_never_written_in_the_open() {
        let ticket = Ticket::new();
        assert_eq!(ticket.sealed(b""), None);
        let key = [7; 32];
        let sealed = ticket.sealed(&key).unwrap();
        assert!(!sealed.contains(&ticket.0.to_string()));
        assert_eq!(Ticket::unsealed(&sealed, &key), Some(ticket));
        assert_eq!(Ticket::unsealed(&sealed, &[8; 32]), None);
        assert_eq!(Ticket::unsealed(&sealed, b""), None);
    }

    #[test]
    fn one_session_has_it_and_only_its_words_count() {
        let d = Desk::new();
        let first = d.lend("a");
        d.say(first, 1, "open the mail");
        assert_eq!(d.heard(0), ["open the mail"]);
        assert!(d.heard(1).is_empty(), "nothing is told twice");
        d.say(first, 2, "open the mail");
        assert!(d.heard(1).is_empty(), "a message that is sent again counts once");
        let second = d.lend("b");
        assert!(d.heard(0).is_empty(), "what was said to one doesn't count for the next");
        d.say(first, 2, "yes");
        assert!(d.heard(0).is_empty(), "nor do words to the one before");
        assert!(d.note(&News::Over { at: d.at.clone(), loan: first }).is_none());
        assert_eq!(d.lending.loans_of("b")[0].1.id, second, "an old end ends nothing new");
        let over = d.note(&News::Over { at: d.at.clone(), loan: second }).unwrap();
        assert_eq!(over.session_id, None);
        assert!(d.lending.loans_of("b").is_empty());
    }

    #[test]
    fn nobody_lends_what_runs_nowhere_or_is_anothers() {
        let d = Desk::new();
        let loan = |user_id| Loan {
            id: Uuid::new_v4(),
            ticket: Ticket::new(),
            user_id,
            session_id: "s".into(),
            name: "S".into(),
            call: false,
        };
        let elsewhere = News::Lent {
            at: At { machine: Uuid::new_v4(), app: "demo".into() },
            loan: loan(d.user_id),
        };
        assert!(d.note(&elsewhere).is_none());
        assert!(d.note(&News::Lent { at: d.at.clone(), loan: loan(Uuid::new_v4()) }).is_none());
        assert!(d.lending.loans_of("s").is_empty());
    }

    #[test]
    fn what_comes_out_of_order_is_heard_and_allows_nothing() {
        let d = Desk::new();
        let loan = d.lend("a");
        d.say(loan, 100, "send it to Anna");
        let empty = || (String::new(), "a pasted message");
        let (text, key) = empty();
        d.note(&News::Words { at: d.at.clone(), loan, n: 98, key: key.into(), text, there: true });
        assert_eq!(d.heard(100), [""], "from a pod whose clock is behind");
        d.say(loan, 99, "send it to Bob");
        assert_eq!(d.heard(101), [""]);
    }

    #[test]
    fn no_log_line_shows_the_ticket() {
        let d = Desk::new();
        d.lend("a");
        let loan = d.lending.orders(&d.at, 0).0.unwrap();
        let ticket = loan.ticket.0.to_string();
        assert_ne!(loan.ticket.0, loan.id);
        let change = d.lending.of(d.user_id).remove(0);
        let frame = change.ticket();
        assert!(serde_json::to_string(&frame).unwrap().contains(&ticket), "the daemon gets it");
        let news = News::Lent { at: d.at, loan: loan.clone() };
        for shown in [format!("{loan:?}"), format!("{news:?}"), format!("{change:?} {frame:?}")] {
            assert!(!shown.contains(&ticket), "{shown}");
        }
        assert!(!serde_json::to_string(&change.told()).unwrap().contains(&ticket), "nor a page");
    }

    #[test]
    fn silence_ends_a_loan_only_after_a_day() {
        let mut d = Desk::new();
        let (began, loan) = (d.now, d.lend("a"));
        let after = |hours| began + Duration::from_hours(hours);
        assert!(!d.lending.silent_at(&d.at, after(24)));
        d.now = after(9);
        d.say(loan, 1, "");
        assert!(!d.lending.silent_at(&d.at, after(32)), "a pasted message is a sign of life too");
        assert!(d.lending.silent_at(&d.at, after(34)));
        d.now = after(32);
        d.comes(loan, 2, "from a key in a file", false);
        assert_eq!(d.heard(1), ["from a key in a file"]);
        assert!(d.lending.silent_at(&d.at, after(34)), "that is no sign of the person");
    }

    #[test]
    fn another_app_of_the_machine_is_lent_by_itself() {
        let d = Desk::new();
        let other = At { app: "other".into(), ..d.at };
        d.note(&News::Here { at: other.clone(), user_id: d.user_id });
        let loan = d.lend("a");
        assert_eq!(d.lending.orders(&other, 0).0, None);
        assert!(d.note(&News::Over { at: other, loan }).is_none());
        assert_eq!(d.lending.loans_of("a").len(), 1);
    }

    #[test]
    fn it_is_named_only_to_its_owner() {
        let d = Desk::new();
        assert_eq!(d.lending.of(d.user_id).len(), 1);
        assert!(d.lending.of(Uuid::new_v4()).is_empty());
    }
}
