use super::*;
use crate::testsupport::session;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Type,
    Erase,
    Send,
    /// Escape, and on to the other session.
    Switch,
    /// The first read of all drafts arrives, as they were at the start.
    Index,
    /// The read of one session's draft arrives, as it was when it was asked for.
    Read,
    /// Another device writes, or sends, the draft of the session on screen.
    WrittenElsewhere,
    SentElsewhere,
}

const EVENTS: [Event; 8] = [
    Event::Type,
    Event::Erase,
    Event::Send,
    Event::Switch,
    Event::Index,
    Event::Read,
    Event::WrittenElsewhere,
    Event::SentElsewhere,
];
const NAMES: [&str; 2] = ["s-a", "s-b"];

/// What the rule needs to know: the server's drafts, the reads on their way, and per session what
/// the user left here and what was read last.
#[derive(Default)]
struct World {
    at: usize,
    server: [String; 2],
    asked: Vec<(usize, String)>,
    indexed: bool,
    own: [Option<String>; 2],
    read: [String; 2],
}

impl World {
    fn shown(&self, at: usize) -> &str {
        self.own[at].as_deref().unwrap_or(&self.read[at])
    }

    fn can(&self, event: Event) -> bool {
        match event {
            Event::Erase | Event::Send => !self.shown(self.at).is_empty(),
            Event::Index => !self.indexed,
            Event::Read => !self.asked.is_empty(),
            _ => true,
        }
    }

    fn effects(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::LoadDrafts { session_id } => {
                    let at = usize::from(session_id == NAMES[1]);
                    self.asked.push((at, self.server[at].clone()));
                }
                Effect::SaveDraft { key, text } => {
                    if let Some(id) = draft_session_id(&key) {
                        self.server[usize::from(id == NAMES[1])] = text;
                    }
                }
                Effect::DiscardDraft { .. } => self.server[self.at].clear(),
                _ => {}
            }
        }
    }

    fn act(&mut self, app: &mut App, event: Event) {
        let typed = app.message_input.lines().join("\n");
        let effects = match event {
            Event::Type | Event::Erase => {
                let text = if event == Event::Type { typed + "x" } else { String::new() };
                app.input_active = true;
                app.set_input_text(&text);
                self.own[self.at] = Some(text);
                on_input(app)
            }
            Event::Send => {
                app.reset_input();
                app.input_active = false;
                self.own[self.at] = Some(String::new());
                on_send(app, NAMES[self.at], &typed)
            }
            Event::Switch => {
                app.input_active = false;
                self.at = 1 - self.at;
                assert!(app.select_session_id(NAMES[self.at]));
                Vec::new()
            }
            Event::Index => {
                self.indexed = true;
                self.read[0] = "old".to_owned();
                let key = composer_draft_key(NAMES[0]);
                let list = serde_json::json!({"drafts": [
                    {"key": key, "text": "old", "updated_at": "2026-01-01T00:00:00Z"}
                ]});
                index_loaded(app, &serde_json::from_value(list).unwrap());
                Vec::new()
            }
            Event::Read => {
                let (at, text) = self.asked.remove(0);
                self.read[at].clone_from(&text);
                loaded(app, NAMES[at], Some(text), None)
            }
            Event::WrittenElsewhere => {
                self.server[self.at] = "phone".to_owned();
                Vec::new()
            }
            Event::SentElsewhere => {
                self.server[self.at].clear();
                Vec::new()
            }
        };
        self.effects(effects);
        let effects = sync_composer(app);
        self.effects(effects);
    }
}

/// The composer shows what the user last typed, erased or sent in that very session; as long as
/// they did nothing there, what the server was last read to hold, also when another device wrote or
/// sent it since. So a sent or erased text never comes back, and none shows up in another session.
/// Bound: every history of five events over two sessions. Assumed: reads arrive in order.
#[test]
fn the_composer_shows_the_newest_text_of_its_own_session() {
    let mut app = App::new();
    app.sessions = NAMES.map(|id| session(id, id, "active", "working")).to_vec();
    app.update_aggregates();
    let mut cases = 0;
    let mut open: Vec<Vec<Event>> = vec![vec![]];
    while let Some(history) = open.pop() {
        for next in EVENTS {
            app.drafts = DraftState::default();
            app.reset_input();
            app.input_active = false;
            assert!(app.select_session_id(NAMES[0]));
            let mut world = World { server: ["old".into(), String::new()], ..World::default() };
            let effects = sync_composer(&mut app);
            world.effects(effects);
            for event in &history {
                world.act(&mut app, *event);
            }
            if !world.can(next) {
                continue;
            }
            cases += 1;
            world.act(&mut app, next);
            let mut history = history.clone();
            history.push(next);
            let composer = app.message_input.lines().join("\n");
            assert_eq!(composer, world.shown(world.at), "{history:?}");
            let other = 1 - world.at;
            assert_eq!(app.drafts.text(NAMES[other]), world.shown(other), "{history:?}");
            if history.len() < 5 {
                open.push(history);
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
