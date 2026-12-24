use super::*;

const COMMAND: Uuid = Uuid::from_u128(7);
const TURN: Uuid = Uuid::from_u128(9);

/// What can happen to one message. The server names it `c` whichever attempt it gets, and hands
/// it to the agent once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// The attempt handed over last is written to the socket, or there is no socket.
    Written,
    NotWritten,
    /// The server answers one attempt: taken, taken and on its way to the agent, or refused.
    Taken,
    OnItsWay,
    Refused,
    /// The agent's own answer, once.
    Accepted,
    Rejected,
    /// Nothing happens until the next deadline.
    Wait,
    /// A new socket.
    Reconnected,
}

const EVENTS: [Event; 9] = [
    Event::Written,
    Event::NotWritten,
    Event::Taken,
    Event::OnItsWay,
    Event::Refused,
    Event::Accepted,
    Event::Rejected,
    Event::Wait,
    Event::Reconnected,
];

fn copy(outbox: &Outbox) -> Outbox {
    let send = |s: &TrackedSend| TrackedSend {
        session_id: s.session_id.clone(),
        content: s.content.clone(),
        ask_picks: s.ask_picks.clone(),
        client_msg_id: s.client_msg_id.clone(),
        reason: s.reason.clone(),
        ..*s
    };
    let orphan = |o: &Orphan| Orphan {
        client_msg_id: o.client_msg_id.clone(),
        error: o.error.clone(),
        ..*o
    };
    let early = |r: &EarlyResult| EarlyResult { error: r.error.clone(), ..*r };
    Outbox {
        sends: outbox.sends.iter().map(send).collect(),
        next_id: outbox.next_id,
        orphans: outbox.orphans.iter().map(orphan).collect(),
        early_results: outbox.early_results.iter().map(early).collect(),
    }
}

/// One message sent, and what the world around the terminal knows.
#[allow(clippy::struct_excessive_bools, reason = "separate facts, in any combination")]
#[derive(Default)]
struct World {
    outbox: Outbox,
    clock_ms: i64,
    /// Attempts handed over, and whether the last one has not been reported on yet.
    attempts: usize,
    unreported: bool,
    answers: usize,
    agent_answered: bool,
    /// Whether the message goes to an agent that answers itself, once that is known.
    to_agent: Option<bool>,
    /// The terminal has heard that the message arrived, or that the server has it.
    arrived: bool,
    taken: bool,
}

impl Clone for World {
    fn clone(&self) -> Self {
        Self { outbox: copy(&self.outbox), ..*self }
    }
}

impl World {
    fn new(app: &mut App) -> Self {
        let mut world = Self::default();
        let effects = world.with(app, |app| submit(app, "s-a".to_owned(), "hi".to_owned(), None));
        world.handed_over(&effects, false);
        world
    }

    /// Runs the code under test on this world's outbox; one app serves all of them.
    fn with(&mut self, app: &mut App, run: impl FnOnce(&mut App) -> Vec<Effect>) -> Vec<Effect> {
        std::mem::swap(&mut app.outbox, &mut self.outbox);
        app.clock_ms = self.clock_ms;
        let effects = run(app);
        std::mem::swap(&mut app.outbox, &mut self.outbox);
        effects
    }

    /// Every attempt carries the same message, once named under the same name.
    fn handed_over(&mut self, effects: &[Effect], named: bool) {
        for effect in effects {
            let Effect::SendMessage { session_id, content, client_msg_id, turn_id, .. } = effect
            else {
                panic!("another effect")
            };
            assert!(!self.arrived, "sent again after it arrived");
            assert_eq!((session_id.as_str(), content.as_str()), ("s-a", "hi"));
            assert_eq!(client_msg_id.as_deref(), named.then_some("c"));
            assert_eq!(*turn_id, named.then_some(TURN));
            self.attempts += 1;
            self.unreported = true;
        }
    }

    /// Whether `event` can happen now.
    fn can(&self, event: Event) -> bool {
        match event {
            Event::Written | Event::NotWritten => self.unreported,
            Event::Refused => self.answers < self.attempts,
            Event::Taken => self.answers < self.attempts && self.to_agent != Some(true),
            Event::OnItsWay => self.answers < self.attempts && self.to_agent != Some(false),
            Event::Accepted | Event::Rejected => {
                !self.agent_answered && self.to_agent != Some(false)
            }
            Event::Wait | Event::Reconnected => true,
        }
    }

    fn act(&mut self, app: &mut App, event: Event) {
        let send_id = 1;
        let named = self.outbox.tracked().any(|s| s.client_msg_id.is_some());
        let ack = |ok, command_id| SendAction::Acked {
            client_msg_id: "c".to_owned(),
            ok,
            error: None,
            command_id,
        };
        let result = |ok| SendAction::DeliveryResult { command_id: COMMAND, ok, error: None };
        let action = match event {
            Event::Written => {
                self.unreported = false;
                let client_msg_id = "c".to_owned();
                SendAction::Dispatched { send_id, client_msg_id, turn_id: TURN }
            }
            Event::NotWritten => {
                self.unreported = false;
                SendAction::DispatchFailed { send_id, reason: String::new() }
            }
            Event::Taken => ack(true, None),
            Event::OnItsWay => ack(true, Some(COMMAND)),
            Event::Refused => ack(false, None),
            Event::Accepted => result(true),
            Event::Rejected => result(false),
            Event::Wait => {
                let next = self.outbox.tracked().map(|s| s.deadline_ms).max();
                self.clock_ms = self.clock_ms.max(next.unwrap_or_default());
                let effects = self.with(app, tick);
                return self.handed_over(&effects, named);
            }
            Event::Reconnected => {
                let effects = self.with(app, redispatch_parked);
                return self.handed_over(&effects, named);
            }
        };
        self.answers +=
            usize::from(matches!(event, Event::Taken | Event::OnItsWay | Event::Refused));
        self.agent_answered |= matches!(event, Event::Accepted | Event::Rejected);
        match event {
            Event::Taken => self.to_agent = Some(false),
            Event::OnItsWay | Event::Accepted | Event::Rejected => self.to_agent = Some(true),
            _ => {}
        }
        assert!(self.with(app, |app| reduce_send(app, action)).is_empty());
        let phase = self.outbox.tracked().next().map(|s| s.phase);
        self.arrived |= phase == Some(Phase::Delivered);
        self.taken |= phase == Some(Phase::AwaitingDelivery);
    }

    /// Holds at every moment.
    fn check(&self, history: &[Event]) {
        let Some(send) = self.outbox.tracked().next() else {
            return assert!(self.arrived || self.taken, "lost without a word: {history:?}");
        };
        assert!(!self.arrived || send.phase == Phase::Delivered, "arrived once: {history:?}");
        assert!(send.attempt <= MAX_ATTEMPTS, "{history:?}");
        assert!(send.phase == Phase::Failed || send.deadline_ms > 0, "{history:?}");
    }

    /// Left alone, it comes to an end: gone after it was taken, or shown as failed.
    fn settles(mut self, app: &mut App, history: &[Event]) {
        for _ in 0..=2 * MAX_ATTEMPTS {
            self.act(app, Event::Wait);
            self.check(history);
        }
        let left = self.outbox.tracked().next().map(|s| s.phase);
        assert!(left.is_none_or(|phase| phase == Phase::Failed), "{history:?}: {left:?}");
    }
}

/// A message is never lost without a word: it leaves the list only after it arrived or the server
/// had taken it, and what nobody answers ends as failed after at most five attempts. Once it has
/// arrived it stays so and is not sent again, whatever answer comes late. Bound: every history of
/// six events. Assumed: the server answers each attempt at most once, says of all that they were
/// taken in the same way, and the agent answers once.
#[test]
fn a_message_arrives_once_or_is_shown_as_failed() {
    let mut cases = 0;
    let mut app = App::new();
    let mut open = vec![(World::new(&mut app), vec![])];
    while let Some((world, history)) = open.pop() {
        for event in EVENTS.into_iter().filter(|e| world.can(*e)) {
            cases += 1;
            let (mut world, mut history) = (world.clone(), history.clone());
            world.act(&mut app, event);
            history.push(event);
            world.check(&history);
            if history.len() < 6 {
                open.push((world.clone(), history.clone()));
            }
            world.settles(&mut app, &history);
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
