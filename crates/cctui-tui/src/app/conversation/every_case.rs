use super::*;
use crate::app::conversation_store::PageRequest;
use crate::app::state::LineKind;
use crate::testsupport::session;

/// Rows on the newest page and on an older one.
const PAGE: usize = 1;
const ID: &str = "s-a";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// A new row, received, whether the conversation is open or not.
    Arrives,
    /// A new row, lost on the way. Nothing is received until the client is told or connects anew.
    Lost,
    Told,
    Reconnected,
    Opened,
    Left,
    /// The reader is at the top.
    Older,
    /// The oldest rows go, as when a transcript is full.
    Trimmed,
    /// The oldest request in flight is answered, with what the server had when it was asked, or
    /// with what it has now.
    Answered,
    AnsweredNow,
    /// The youngest request overtakes the others.
    Overtaken,
    Failed,
}

const EVENTS: [Event; 12] = {
    use Event::*;
    [
        Arrives,
        Lost,
        Told,
        Reconnected,
        Opened,
        Left,
        Older,
        Trimmed,
        Answered,
        AnsweredNow,
        Overtaken,
        Failed,
    ]
};

type Asked = (PageKind, Option<u64>, PageRequest, usize);

/// The server has `rows` rows; the client is told of a loss before it receives more.
#[derive(Clone)]
struct World {
    store: ConversationStore,
    open: bool,
    rows: usize,
    deaf: bool,
    asked: Vec<Asked>,
}

/// The numbers of the rows have holes of their own: other sessions count along.
fn seq(row: usize) -> i64 {
    i64::try_from(row + row / 3).unwrap_or_default()
}

fn line() -> ConversationLine {
    ConversationLine::new(LineKind::Assistant, "", 0)
}

impl World {
    fn can(&self, event: Event) -> bool {
        match event {
            Event::Arrives => !self.deaf,
            Event::Opened => !self.open,
            Event::Left => self.open,
            Event::Older => self.open && self.store.clone().begin_older().is_some(),
            Event::Trimmed => self.store.len() > 1,
            Event::Answered | Event::Failed => !self.asked.is_empty(),
            Event::AnsweredNow => self.asked.first().is_some_and(|asked| asked.3 < self.rows),
            Event::Overtaken => self.asked.len() > 1,
            Event::Lost | Event::Told | Event::Reconnected => true,
        }
    }

    /// The event, through the app, with the cursor on the newest row before it.
    fn act(&mut self, app: &mut App, event: Event) {
        app.conversations.clear();
        app.conversations.insert(ID.to_owned(), std::mem::take(&mut self.store));
        app.subscribed = self.open.then(|| ID.to_owned());
        app.router.reset(if self.open { View::Conversation } else { View::SessionList });
        (app.follow_tail, app.scroll_offset, app.pending_seq_anchor) = (false, 0, None);
        app.line_cursor = app.conversation_mut(ID).len().checked_sub(1).filter(|_| self.open);
        let marked = app.line_cursor.map(|at| app.conversation_mut(ID).entries()[at].seq);

        let effects = match event {
            Event::Arrives => {
                self.rows += 1;
                stream(app, ID, Some(seq(self.rows)), line());
                Vec::new()
            }
            Event::Lost => {
                self.rows += 1;
                self.deaf = true;
                Vec::new()
            }
            Event::Told => {
                self.deaf = false;
                reduce(app, ConversationAction::Resync { session_id: None })
            }
            Event::Reconnected => {
                self.deaf = false;
                reconnect(app)
            }
            Event::Opened => {
                self.open = true;
                open(app, ID.to_owned())
            }
            Event::Left => {
                self.open = false;
                leave(app)
            }
            Event::Older => load_older(app),
            Event::Trimmed => keep_place(app, ID, |store| {
                store.trim(store.len() - 1);
                Vec::new()
            }),
            Event::Answered => self.answer(app, 0, false),
            Event::AnsweredNow => self.answer(app, 0, true),
            Event::Overtaken => self.answer(app, self.asked.len() - 1, false),
            Event::Failed => {
                let (kind, claim, ..) = self.asked.remove(0);
                reduce(app, ConversationAction::Failed { session_id: ID.to_owned(), kind, claim })
            }
        };
        for effect in effects {
            if let Effect::LoadConversationPage { kind, claim, page, .. } = effect {
                self.asked.push((kind, claim, page, self.rows));
            }
        }

        let cursor = app.line_cursor;
        self.store = app.conversations.remove(ID).unwrap_or_default();
        let entries = self.store.entries();
        if let Some(marked) =
            marked.filter(|_| self.open && entries.iter().any(|e| Some(e.seq) == marked))
        {
            assert_eq!(cursor.map(|at| entries[at].seq), Some(marked), "the cursor left its line");
        }
    }

    fn answer(&mut self, app: &mut App, which: usize, now: bool) -> Vec<Effect> {
        let (kind, claim, page, then) = self.asked.remove(which);
        let mut rows: Vec<_> = (1..=if now { self.rows } else { then })
            .map(|row| (seq(row), line()))
            .filter(|(seq, _)| page.after.is_none_or(|after| *seq > after))
            .filter(|(seq, _)| page.before.is_none_or(|before| *seq < before))
            .collect();
        let more = page.after.is_none() && rows.len() > PAGE;
        if more {
            rows.drain(..rows.len() - PAGE);
        }
        let (session_id, etag, has_more) = (ID.to_owned(), None, more);
        reduce(app, ConversationAction::Loaded { session_id, kind, claim, rows, etag, has_more })
    }

    fn settle(&mut self, app: &mut App) {
        while !self.asked.is_empty() {
            self.act(app, Event::Answered);
        }
    }

    /// The rows held are whole from the oldest to the newest, and scrolling back finds the rest.
    fn check(mut self, app: &mut App, history: &[Event]) {
        self.settle(app);
        let all: Vec<_> = (1..=self.rows).map(seq).collect();
        let held = |world: &Self| world.store.entries().iter().map(|e| e.seq).collect::<Vec<_>>();
        let now = held(&self);
        let some = !now.is_empty() || all.is_empty();
        assert!(some && all.ends_with(&now), "{now:?} of {all:?} after {history:?}");
        let next = self.store.gap_request().after;
        assert_eq!(next, now.last().copied(), "the next catch-up after {history:?}");
        while self.can(Event::Older) {
            self.act(app, Event::Older);
            self.settle(app);
        }
        assert_eq!(held(&self), all, "scrolled back after {history:?}");
    }
}

/// Whatever was lost, answered late, out of order or not at all, the open conversation ends whole:
/// at once, unless an answer failed since the client was last told or connected, and then after the
/// next opening. The next catch-up starts at the newest row, what was cut off can be paged back to,
/// and the cursor stays on its line. Bound: every history of five events from a conversation just
/// opened, with rows and still empty, and of four from one never opened; one row on a page. Assumed: the client learns of a
/// loss before it receives anything newer.
#[test]
fn no_hole_stays_in_a_transcript() {
    let mut app = App::new();
    app.sessions = vec![session(ID, "alpha", "active", "working")];
    app.update_aggregates();
    let closed =
        World { store: ConversationStore::new(), open: false, rows: 5, deaf: false, asked: vec![] };
    let opened = [closed.clone(), World { rows: 0, ..closed.clone() }].map(|mut world| {
        world.act(&mut app, Event::Opened);
        world.act(&mut app, Event::Answered);
        (world, vec![Event::Opened, Event::Answered])
    });
    let mut cases = 0;
    let mut open = vec![(closed, vec![])];
    open.extend(opened);
    let bounds = [4, 2 + 5];
    while let Some((before, history)) = open.pop() {
        for event in EVENTS {
            if !before.can(event) {
                continue;
            }
            cases += 1;
            let mut world = before.clone();
            world.act(&mut app, event);
            let mut history = history.clone();
            history.push(event);
            let mut end = world.clone();
            if end.deaf {
                end.act(&mut app, Event::Told);
            }
            let caught_up = |e: &&Event| matches!(e, Event::Told | Event::Reconnected);
            let mut since = history.iter().rev().take_while(|e| !caught_up(e));
            if end.open && !world.deaf && since.any(|e| *e == Event::Failed) {
                end.act(&mut app, Event::Left);
            }
            if !end.open {
                end.act(&mut app, Event::Opened);
            }
            end.check(&mut app, &history);
            let from = usize::from(history.starts_with(&[Event::Opened, Event::Answered]));
            if history.len() < bounds[from] {
                open.push((world, history));
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
