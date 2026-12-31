//! The net under the permission hooks: a question that no hook reported and the
//! roster does not know (a session older than its hook, a hook that timed out,
//! a tool nobody thought of) is read off the screen.
//!
//! Only a call that waits without having begun makes the driver look, so a
//! session that works costs a read of what its transcript grew by.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::ask_dialog::{Dialog, Screen};
use super::super::{Asked, PendingPermHooks};
use super::open_calls::{Call, OpenCalls};
use super::{Driver, LiveSnapshot, socket};

/// How long a call waits before its screen is looked at: a hook, a rule or the
/// classifier of auto mode mostly decides sooner.
const WAITS: Duration = Duration::from_millis(if cfg!(test) { 60 } else { 4000 });
const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 5000 });
const AGAIN_MAX: Duration = Duration::from_mins(1);

/// Tools with a card of their own way.
const OWN_WAY: [&str; 5] = ["Agent", "AskUserQuestion", "ExitPlanMode", "EnterPlanMode", "Task"];

/// `PendingPerm::needs` prefix of a question read off the screen.
pub(super) const NEEDS_PREFIX: &str = "screen ";

fn has_own_way(tool: &str) -> bool {
    OWN_WAY.contains(&tool)
}

/// The question a card stands for.
#[derive(Debug, Clone)]
pub(super) struct Ask {
    needs: String,
    /// The waiting call it was matched to.
    call: Option<String>,
    pub(super) dialog: Dialog,
    pub(super) tool: String,
    pub(super) input: Value,
}

#[derive(Debug, Default)]
enum Look {
    #[default]
    None,
    Running,
    Done(Screen),
}

#[derive(Debug, Default)]
struct Session {
    files: HashMap<PathBuf, OpenCalls>,
    look: Arc<Mutex<Look>>,
    /// The calls that waited when the running look began.
    looked_for: Vec<String>,
    next: Option<Instant>,
    misses: u32,
    parked: usize,
    up: Option<Ask>,
}

impl Session {
    fn scan(&mut self, paths: &[PathBuf]) {
        self.files.retain(|path, _| paths.contains(path));
        for path in paths {
            self.files.entry(path.clone()).or_default().scan(path);
        }
    }

    fn waiting(&self) -> impl Iterator<Item = &Call> {
        self.files.values().flat_map(|calls| &calls.waiting)
    }

    fn waits(&self, id: &str) -> bool {
        self.waiting().any(|call| call.id == id)
    }

    /// Whether the call a hook asks about was decided after it asked.
    fn decided(&self, asked: &Asked) -> bool {
        let settled = self.files.values().flat_map(|calls| &calls.settled);
        let mut settled = settled.filter(|s| s.tool == asked.tool && s.input == asked.input);
        settled.any(|s| s.at > asked.at) && !self.waiting().any(|call| asked.is(call))
    }

    fn take_look(&self) -> Option<Screen> {
        let mut look = self.look.lock().ok()?;
        match std::mem::take(&mut *look) {
            Look::Done(screen) => Some(screen),
            other => {
                *look = other;
                None
            }
        }
    }

    fn judge(&mut self, screen: Screen, parked: &[Asked], seq: &mut u64) {
        let now = Instant::now();
        // One of the calls went on meanwhile, so this may be the question before.
        if !self.looked_for.iter().all(|id| self.waits(id)) {
            self.next = Some(now);
            return;
        }
        let found = match screen {
            Screen::Unreadable => {
                self.next = Some(now + AGAIN);
                return;
            }
            Screen::Other => None,
            Screen::Dialog(dialog) => self.ask(dialog, parked, seq),
        };
        self.misses = if found.is_some() { 0 } else { self.misses + 1 };
        self.next = Some(now + (AGAIN * 2_u32.pow(self.misses.min(6))).min(AGAIN_MAX));
        self.up = found;
    }

    fn ask(&self, dialog: Dialog, parked: &[Asked], seq: &mut u64) -> Option<Ask> {
        // Two different calls can fit by their letters: then the card says what the screen says.
        let mut fitting = self.waiting().filter(|call| dialog.is_for(&call.tool, &call.input));
        let call = fitting
            .next()
            .filter(|call| fitting.all(|c| c.tool == call.tool && c.input == call.input));
        let known = match call {
            Some(call) => parked.iter().any(|asked| asked.is(call)),
            None if dialog.is_mcp() => !parked.is_empty(),
            None => self.waiting().any(|call| has_own_way(&call.tool)),
        };
        if known {
            return None;
        }
        let id = call.map(|call| call.id.clone());
        if let Some(up) = &self.up
            && up.call == id
            && up.dialog.asks_the_same(&dialog)
        {
            return Some(up.clone());
        }
        *seq += 1;
        let (tool, input) = call.map_or_else(
            || (dialog.title.clone(), json!({ "description": dialog.body })),
            |call| (call.tool.clone(), call.input.clone()),
        );
        Some(Ask { needs: format!("{NEEDS_PREFIX}{seq}: {tool}"), call: id, dialog, tool, input })
    }
}

#[derive(Debug, Default)]
pub(super) struct Watch {
    sessions: HashMap<String, Session>,
    seq: u64,
}

impl Watch {
    pub(super) fn forget(&mut self, short: &str) {
        self.sessions.remove(short);
    }

    pub(super) fn ask(&self, short: &str, needs: &str) -> Option<&Ask> {
        self.sessions.get(short)?.up.as_ref().filter(|ask| ask.needs == needs)
    }

    pub(super) fn can_answer(&self, short: &str, needs: &str) -> bool {
        self.sessions.get(short).is_some_and(|session| {
            self.ask(short, needs).is_some_and(|ask| uniquely_waiting(session, ask))
        })
    }

    /// The question `needs` as long as its call still waits, by the transcript of this moment.
    pub(super) fn still_open(&mut self, short: &str, needs: &str) -> Option<Ask> {
        let ask = self.ask(short, needs)?.clone();
        let session = self.sessions.get_mut(short)?;
        for (path, calls) in &mut session.files {
            calls.scan(path);
        }
        uniquely_waiting(session, &ask).then_some(ask)
    }

    /// Its keys were sent: the next look waits until the terminal took them.
    pub(super) fn answered(&mut self, short: &str) {
        if let Some(session) = self.sessions.get_mut(short) {
            session.up = None;
            session.look = Arc::default();
            session.next = Some(Instant::now() + super::ANSWER_SETTLES);
        }
    }

    /// As after many looks that found nothing.
    #[cfg(test)]
    pub(super) fn postpone(&mut self) {
        let later = Instant::now() + AGAIN_MAX;
        self.sessions.values_mut().for_each(|s| s.next = Some(later));
    }

    #[cfg(test)]
    pub(super) fn looks_running(&self) -> bool {
        self.sessions.values().any(|s| s.look.lock().is_ok_and(|l| matches!(*l, Look::Running)))
    }
}

/// Questions of `ids` that hooks hold, without those that were decided in the terminal: Claude
/// Code lets the hook of an answered dialog run on, so its card is closed here.
fn parked(hooks: &PendingPermHooks, ids: &[&str], decided: impl Fn(&Asked) -> bool) -> Vec<Asked> {
    let Ok(mut hooks) = hooks.lock() else { return Vec::new() };
    hooks.retain(|(id, _), hook| {
        !(ids.contains(&id.as_str()) && hook.dialog && decided(&hook.asked))
    });
    let ours = hooks.iter().filter(|((id, _), _)| ids.contains(&id.as_str()));
    ours.map(|(_, hook)| hook.asked.clone()).collect()
}

impl Driver {
    /// Whether an unanswered card stands for a question that only the screen shows.
    pub(super) fn asks_on_screen(&self, short: &str) -> bool {
        self.pending_perms
            .get(short)
            .is_some_and(|p| p.answered.is_none() && p.needs.starts_with(NEEDS_PREFIX))
    }

    /// The `needs` of a question on `job`'s screen that has no other card.
    pub(super) fn screen_question(&mut self, job: &LiveSnapshot, local_id: &str) -> Option<String> {
        let short = job.short.as_str();
        let loc = self.transcript_locations.get(short)?;
        if self.foreign_shorts.contains(short) {
            return None;
        }
        let mut paths = vec![loc.path.clone()];
        let ours = |parent: &str| parent == loc.offset_key || parent == loc.local_id;
        let subagents = self.subagents.values().filter(|sub| ours(&sub.parent_local_id));
        paths.extend(subagents.map(|sub| sub.path.clone()));

        let session = self.screen_asks.sessions.entry(short.to_owned()).or_default();
        session.scan(&paths);
        let ids: Vec<&str> = [Some(local_id), job.session_id(), Some(loc.offset_key.as_str())]
            .into_iter()
            .flatten()
            .collect();
        let parked = parked(&self.pending_perm_hooks, &ids, |asked| session.decided(asked));

        // A hook gave up: its dialog has no card from now on.
        if parked.len() < std::mem::replace(&mut session.parked, parked.len()) {
            session.next = None;
        }

        if let Some(screen) = session.take_look() {
            session.judge(screen, &parked, &mut self.screen_asks.seq);
        }
        let mine =
            |call: &&Call| !has_own_way(&call.tool) && !parked.iter().any(|asked| asked.is(call));
        let oldest = session.waiting().filter(mine).map(|call| call.seen).min();
        let waits = |id: &String| session.waiting().filter(mine).any(|call| call.id == *id);
        let gone = session
            .up
            .as_ref()
            .is_some_and(|up| !up.call.as_ref().map_or_else(|| oldest.is_some(), waits));
        if gone {
            session.up = None;
            session.next = None;
            session.misses = 0;
        }
        let Some(oldest) = oldest else {
            session.next = None;
            session.misses = 0;
            return None;
        };
        let due = session.next.is_none_or(|next| next <= Instant::now());
        if due && oldest.elapsed() >= WAITS {
            session.looked_for = session.waiting().map(|call| call.id.clone()).collect();
            look(self.cfg.discovery.clone(), short, &session.look);
        }
        session.up.as_ref().map(|up| up.needs.clone())
    }
}

fn look(discovery: super::Discovery, short: &str, slot: &Arc<Mutex<Look>>) {
    {
        let Ok(mut look) = slot.lock() else { return };
        if !matches!(*look, Look::None) {
            return;
        }
        *look = Look::Running;
    }
    let (short, slot) = (short.to_owned(), Arc::clone(slot));
    tokio::spawn(async move {
        let screen = match discovery.locate_live().await {
            Some(sock) => socket::ask_on_screen(&sock, &short).await,
            None => Screen::Unreadable,
        };
        if let Ok(mut look) = slot.lock() {
            *look = Look::Done(screen);
        }
    });
}

/// Press the answer into `short`'s dialog if it still asks `ask`.
pub(super) async fn answer(
    sock: &Path,
    short: &str,
    ask: &Ask,
    allow: bool,
) -> anyhow::Result<bool> {
    socket::answer_ask_dialog(sock, short, &ask.dialog, allow).await
}

fn uniquely_waiting(session: &Session, ask: &Ask) -> bool {
    let Some(id) = &ask.call else { return false };
    let mut matching = session.waiting().filter(|call| ask.dialog.is_for(&call.tool, &call.input));
    matching.next().is_some_and(|call| &call.id == id) && matching.next().is_none()
}

impl Asked {
    fn is(&self, call: &Call) -> bool {
        self.tool == call.tool && self.input == call.input
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::ask_dialog::tests::MCP;
    use super::super::super::ask_dialog::{self};
    use super::*;

    const OTHER: &str = "mcp__zz__other";

    fn session(waiting: &[(&str, &str)]) -> Session {
        let call = |(id, say): &(&str, &str)| Call {
            id: (*id).to_owned(),
            tool: OTHER.to_owned(),
            input: json!({ "say": say }),
            seen: Instant::now(),
        };
        let mut calls = OpenCalls::default();
        calls.waiting = waiting.iter().map(call).collect();
        let looked_for = waiting.iter().map(|(id, _)| (*id).to_owned()).collect();
        Session {
            files: HashMap::from([(PathBuf::new(), calls)]),
            looked_for,
            ..Session::default()
        }
    }

    #[test]
    fn a_look_that_a_decision_overtook_says_nothing() {
        let mut s = session(&[("a", "two"), ("b", "six")]);
        s.files.values_mut().for_each(|calls| calls.waiting.retain(|call| call.id == "b"));
        s.judge(ask_dialog::read(MCP), &[], &mut 0);
        assert!(s.up.is_none(), "{:?}", s.up);
        assert!(s.next.is_some_and(|next| next <= Instant::now()), "it looks again at once");
    }

    #[test]
    fn a_question_that_may_be_a_hooks_own_has_no_second_card() {
        let two = Asked::new(OTHER, &json!({ "say": "two" }));
        let mut s = session(&[("a", "two"), ("b", "six")]);
        s.judge(ask_dialog::read(MCP), &[two], &mut 0);
        assert!(s.up.is_none(), "{:?}", s.up);

        let mut s = session(&[("b", "six")]);
        s.judge(ask_dialog::read(MCP), &[Asked::new(OTHER, &json!({ "say": "2" }))], &mut 0);
        assert!(s.up.is_none(), "{:?}", s.up);
        s.judge(ask_dialog::read(MCP), &[], &mut 0);
        assert_eq!(s.up.unwrap().tool, "Tool use");
    }

    #[test]
    fn of_two_calls_that_fit_the_card_names_neither() {
        let mut s = session(&[("a", "owt"), ("b", "two")]);
        s.judge(ask_dialog::read(MCP), &[], &mut 0);
        let up = s.up.unwrap();
        assert_eq!((up.call, up.tool.as_str()), (None, "Tool use"));
        assert!(up.input["description"].as_str().unwrap().contains("two"), "{}", up.input);
    }

    #[test]
    fn an_unreadable_look_keeps_the_card() {
        let mut s = session(&[("a", "two")]);
        s.judge(ask_dialog::read(MCP), &[], &mut 0);
        s.judge(Screen::Unreadable, &[], &mut 1);
        assert!(s.up.is_some());
        s.judge(Screen::Other, &[], &mut 1);
        assert!(s.up.is_none());
    }
}
