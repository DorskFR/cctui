//! One count of dealt-with utterances per live voice conversation, shared by
//! its successive connections.
//!
//! A phone that loses its network leaves its connection open here, with speech
//! still queued in it or held. The browser says that speech again on the next
//! connection, so the next one takes over: the old one sends nothing more, and
//! the browser learns what it had already sent. The next connection may reach
//! another pod, which then asks the others over the bus.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use cctui_server_kernel::bus::{Bus, VoiceEvent};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Longer than a browser goes on trying to reconnect.
const KEEP: Duration = Duration::from_mins(15);
const MAX_ID_LEN: usize = 64;
/// How long the pod that holds a conversation may take to say so. None does
/// when it was restarted.
const ANSWER: Duration = Duration::from_millis(1500);
/// How long it may then take to finish what it is sending: under what the
/// browser waits for a connection.
const LAST_MESSAGE: Duration = Duration::from_secs(7);

type Key = (String, String);
type Publish = Box<dyn Fn(VoiceEvent) + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which device of a user speaks.
struct Speaker {
    ticket: i64,
    conversation: String,
    device: Option<String>,
    since: Instant,
    /// Set while its connection is on this pod.
    here: Option<watch::Sender<Option<Place>>>,
    /// Its call has ended: no rival to a device that comes back.
    over: bool,
    /// Tickets of the conversations before it, the latest last.
    earlier: Vec<(String, i64)>,
}

/// Enough for the devices of one user within [`KEEP`].
const EARLIER: usize = 16;

impl Speaker {
    fn ticket_of(&self, conversation: &str) -> Option<i64> {
        let known = self.earlier.iter().rev().find(|(of, _)| of == conversation);
        if self.conversation == conversation { Some(self.ticket) } else { known.map(|(_, t)| *t) }
    }

    /// What the next one keeps of this one.
    fn tickets(&self) -> Vec<(String, i64)> {
        let mut all = self.earlier.clone();
        all.push((self.conversation.clone(), self.ticket));
        all.split_off(all.len().saturating_sub(EARLIER))
    }
}

/// Where the voice went: the device, if it has a name.
pub type Place = Option<String>;

/// A connection's turn to speak.
pub struct Floor {
    pub ticket: i64,
    /// Another device had it a while ago, and may hand over what it had to say.
    pub replaces: bool,
    moved: watch::Receiver<Option<Place>>,
}

impl Floor {
    /// Resolves once another device speaks.
    pub async fn moved(&mut self) -> Place {
        if self.moved.wait_for(Option::is_some).await.is_err() {
            std::future::pending::<()>().await;
        }
        self.moved.borrow().clone().flatten()
    }
}

fn now_ms() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.ok().and_then(|d| i64::try_from(d.as_millis()).ok()).unwrap_or_default()
}

/// The conversations this pod has held.
pub struct Conversations {
    pod: Uuid,
    publish: Publish,
    held: Mutex<Held>,
    speakers: Mutex<HashMap<String, Speaker>>,
    asked: Mutex<HashMap<Uuid, mpsc::UnboundedSender<Option<u32>>>>,
}

#[derive(Default)]
struct Held {
    claims: u64,
    open: HashMap<Key, Conversation>,
}

struct Conversation {
    ledger: Arc<Ledger>,
    holder: CancellationToken,
    /// Another pod has taken it over, and may know of more.
    elsewhere: bool,
}

#[derive(Default)]
struct Dealt {
    owner: u64,
    utterances: u32,
}

struct Ledger {
    /// Held while a message is on its way to the session.
    dealt: tokio::sync::Mutex<Dealt>,
    left: Mutex<Instant>,
}

impl Ledger {
    fn new() -> Arc<Self> {
        Arc::new(Self { dealt: tokio::sync::Mutex::default(), left: Mutex::new(Instant::now()) })
    }

    fn stale(self: &Arc<Self>) -> bool {
        Arc::strong_count(self) == 1 && lock(&self.left).elapsed() > KEEP
    }

    /// Gives the conversation to `owner`, once a message being sent has left.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn give(&self, owner: u64, utterances: u32) -> u32 {
        let mut dealt = self.dealt.lock().await;
        dealt.owner = dealt.owner.max(owner);
        dealt.utterances = dealt.utterances.max(utterances);
        dealt.utterances
    }
}

impl Conversations {
    fn new(publish: Publish) -> Self {
        Self {
            pod: Uuid::new_v4(),
            publish,
            held: Mutex::default(),
            speakers: Mutex::default(),
            asked: Mutex::default(),
        }
    }

    /// The pod's own, answering the other pods from its first use on.
    pub fn shared(bus: &Bus) -> Arc<Self> {
        static SHARED: OnceLock<Arc<Conversations>> = OnceLock::new();
        SHARED
            .get_or_init(|| {
                let events = bus.subscribe_voice();
                let bus = bus.clone();
                let shared = Arc::new(Self::new(Box::new(move |event| bus.publish_voice(event))));
                tokio::spawn(listen(Arc::downgrade(&shared), events));
                shared
            })
            .clone()
    }

    /// Takes conversation `id` over from its previous connection, once a
    /// message that one is sending has left. `utterances` is how many the
    /// browser knows to be dealt with, `again` that it was connected before.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn take_over(&self, scope: &str, id: &str, utterances: u32, again: bool) -> Claim {
        let id: String = id.chars().take(MAX_ID_LEN).collect();
        let (ledger, owner, taken_over, known) = self.hold(scope, &id);
        let mut utterances = ledger.give(owner, utterances).await;
        if again && !known {
            let elsewhere = self.ask(scope, id).await.unwrap_or_default();
            utterances = ledger.give(owner, elsewhere.max(utterances)).await;
        }
        Claim { ledger, owner, base: utterances, taken_over }
    }

    /// Lets the device of `conversation` speak for the user, and every other one
    /// be quiet. One that shows an older `ticket` than another device has got
    /// since only comes back, and is told where the voice is. Without a `ticket`
    /// it has the one its conversation got here, or else has just started: its
    /// connection may have died before it was told.
    pub fn speak(
        &self,
        scope: &str,
        conversation: &str,
        ticket: Option<i64>,
        device: Option<String>,
    ) -> Floor {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        let mut speakers = lock(&self.speakers);
        speakers.retain(|_, s| {
            let speaks = s.here.as_ref().is_some_and(|here| here.receiver_count() > 0);
            speaks || s.since.elapsed() < KEEP
        });
        let before = speakers.get(scope);
        let last = before.map_or(0, |s| s.ticket);
        let known = before.and_then(|s| s.ticket_of(&conversation));
        let ticket = ticket.max(known).unwrap_or_else(|| now_ms().max(last + 1));
        let other = before.filter(|s| s.conversation != conversation && !s.over);
        if let Some(other) = other.filter(|s| s.ticket > ticket) {
            let (_, moved) = watch::channel(Some(other.device.clone()));
            return Floor { ticket, replaces: false, moved };
        }
        let replaces = other.is_some();
        let earlier = before.map(Speaker::tickets).unwrap_or_default();
        let (here, moved) = watch::channel(None);
        let speaker = Speaker {
            ticket,
            conversation: conversation.clone(),
            device: device.clone(),
            since: Instant::now(),
            here: Some(here),
            over: false,
            earlier,
        };
        if let Some(Speaker { here: Some(here), .. }) = speakers.insert(scope.to_owned(), speaker)
            && replaces
        {
            here.send_replace(Some(device.clone()));
        }
        drop(speakers);
        let (from, scope) = (self.pod, scope.to_owned());
        let floor = Floor { ticket, replaces, moved };
        (self.publish)(VoiceEvent::Speaks { from, scope, conversation, ticket, device });
        floor
    }

    /// The user ended this call: another device that only lost its network may
    /// speak again.
    pub fn end(&self, scope: &str, conversation: &str) {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        self.ended(scope, &conversation);
        let (from, scope) = (self.pod, scope.to_owned());
        (self.publish)(VoiceEvent::Ended { from, scope, conversation });
    }

    fn ended(&self, scope: &str, conversation: &str) {
        if let Some(speaker) = lock(&self.speakers).get_mut(scope)
            && speaker.conversation == conversation
        {
            speaker.over = true;
        }
    }

    /// A device spoke up on another pod.
    fn spoken_for(&self, scope: String, conversation: String, ticket: i64, device: Place) {
        let mut speakers = lock(&self.speakers);
        if let Some(known) = speakers.get(&scope)
            && known.ticket > ticket
            && !known.over
        {
            if known.conversation != conversation {
                let known = VoiceEvent::Speaks {
                    from: self.pod,
                    scope,
                    conversation: known.conversation.clone(),
                    ticket: known.ticket,
                    device: known.device.clone(),
                };
                drop(speakers);
                (self.publish)(known);
            }
            return;
        }
        let since = Instant::now();
        let earlier = speakers.get(&scope).map(Speaker::tickets).unwrap_or_default();
        let next =
            Speaker { ticket, conversation, device, since, here: None, over: false, earlier };
        let (conversation, device) = (next.conversation.clone(), next.device.clone());
        if let Some(Speaker { conversation: before, here: Some(here), .. }) =
            speakers.insert(scope, next)
            && before != conversation
        {
            here.send_replace(Some(device));
        }
    }

    fn hold(&self, scope: &str, id: &str) -> (Arc<Ledger>, u64, CancellationToken, bool) {
        let mut held = lock(&self.held);
        held.open.retain(|_, c| !c.ledger.stale());
        held.claims += 1;
        let owner = held.claims;
        let holder = CancellationToken::new();
        let key = (scope.to_owned(), id.to_owned());
        let known = held.open.get(&key).is_some_and(|c| !c.elsewhere);
        let conversation = held.open.entry(key).or_insert_with(|| Conversation {
            ledger: Ledger::new(),
            holder: CancellationToken::new(),
            elsewhere: false,
        });
        conversation.elsewhere = false;
        std::mem::replace(&mut conversation.holder, holder.clone()).cancel();
        let ledger = conversation.ledger.clone();
        drop(held);
        (ledger, owner, holder, known)
    }

    /// Asks the other pods to let go of a conversation; how many utterances the
    /// one that held it had dealt with.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn ask(&self, scope: &str, conversation: String) -> Option<u32> {
        let claim = Uuid::new_v4();
        let (tx, mut answers) = mpsc::unbounded_channel();
        lock(&self.asked).insert(claim, tx);
        let scope = scope.to_owned();
        (self.publish)(VoiceEvent::TakeOver { from: self.pod, claim, scope, conversation });
        let mut wait = ANSWER;
        let answer = loop {
            match timeout(wait, answers.recv()).await {
                Ok(Some(None)) => wait = LAST_MESSAGE,
                Ok(Some(answer)) => break answer,
                Ok(None) | Err(_) => break None,
            }
        };
        lock(&self.asked).remove(&claim);
        answer
    }

    /// Lets go of a conversation another pod takes over.
    fn let_go(self: &Arc<Self>, claim: Uuid, key: &Key) {
        let mut held = lock(&self.held);
        held.claims += 1;
        let owner = held.claims;
        // One let go of before has an old count, and must not answer first.
        let Some(conversation) = held.open.get_mut(key).filter(|c| !c.elsewhere) else { return };
        conversation.elsewhere = true;
        conversation.holder.cancel();
        let ledger = conversation.ledger.clone();
        drop(held);
        (self.publish)(VoiceEvent::TakenOver { claim, utterances: None });
        let this = self.clone();
        tokio::spawn(async move {
            let utterances = Some(ledger.give(owner, 0).await);
            (this.publish)(VoiceEvent::TakenOver { claim, utterances });
        });
    }

    fn heard(self: &Arc<Self>, event: VoiceEvent) {
        match event {
            VoiceEvent::TakeOver { from, claim, scope, conversation } if from != self.pod => {
                self.let_go(claim, &(scope, conversation));
            }
            VoiceEvent::Speaks { from, scope, conversation, ticket, device }
                if from != self.pod =>
            {
                self.spoken_for(scope, conversation, ticket, device);
            }
            VoiceEvent::Ended { from, scope, conversation } if from != self.pod => {
                self.ended(&scope, &conversation);
            }
            VoiceEvent::TakenOver { claim, utterances } => {
                if let Some(asked) = lock(&self.asked).get(&claim) {
                    let _ = asked.send(utterances);
                }
            }
            _ => {}
        }
    }
}

async fn listen(
    conversations: Weak<Conversations>,
    mut events: tokio::sync::broadcast::Receiver<VoiceEvent>,
) {
    loop {
        match events.recv().await {
            Ok(event) => match conversations.upgrade() {
                Some(c) => c.heard(event),
                None => break,
            },
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => break,
        }
    }
}

/// A connection's hold on its conversation.
pub struct Claim {
    ledger: Arc<Ledger>,
    owner: u64,
    /// Utterances dealt with before this connection.
    base: u32,
    taken_over: CancellationToken,
}

impl Drop for Claim {
    fn drop(&mut self) {
        *lock(&self.ledger.left) = Instant::now();
    }
}

impl Claim {
    /// For a browser that does not name its conversation.
    pub fn alone() -> Self {
        Self { ledger: Ledger::new(), owner: 0, base: 0, taken_over: CancellationToken::new() }
    }

    pub const fn base(&self) -> u32 {
        self.base
    }

    pub fn taken_over(&self) -> CancellationToken {
        self.taken_over.clone()
    }

    /// Runs `message`, which deals with the first `utterances` of this
    /// connection; `None` when a later connection has taken over. A `message`
    /// that has started finishes, even when the caller is dropped.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn deal<E: Send + 'static>(
        self: Arc<Self>,
        utterances: u32,
        message: impl Future<Output = Result<(), E>> + Send + 'static,
    ) -> Option<Result<(), E>> {
        let task = tokio::spawn(async move {
            let mut dealt = self.ledger.dealt.lock().await;
            if dealt.owner != self.owner {
                return None;
            }
            let sent = message.await;
            if sent.is_ok() {
                dealt.utterances = self.base + utterances;
            }
            drop(dealt);
            Some(sent)
        });
        task.await.ok().flatten()
    }
}

#[cfg(test)]
impl Default for Conversations {
    fn default() -> Self {
        Self::new(Box::new(|_| {}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `n` pods on one bus: each event reaches them all, its sender included.
    fn pods(n: usize) -> Vec<Arc<Conversations>> {
        let (tx, _) = tokio::sync::broadcast::channel(64);
        (0..n)
            .map(|_| {
                let bus = tx.clone();
                let pod = Arc::new(Conversations::new(Box::new(move |event| {
                    let _ = bus.send(event);
                })));
                tokio::spawn(listen(Arc::downgrade(&pod), tx.subscribe()));
                pod
            })
            .collect()
    }

    async fn sends(claim: &Arc<Claim>, utterances: u32, takes: Duration) -> bool {
        let message = async move {
            tokio::time::sleep(takes).await;
            Ok::<(), String>(())
        };
        claim.clone().deal(utterances, message).await.is_some()
    }

    #[tokio::test(start_paused = true)]
    async fn a_conversation_moves_from_pod_to_pod_and_back_with_its_count() {
        let pods = pods(3);
        let first = Arc::new(pods[0].take_over("me", "c", 0, false).await);
        assert!(sends(&first, 2, Duration::ZERO).await);

        let second = Arc::new(pods[1].take_over("me", "c", 0, true).await);
        assert_eq!(second.base(), 2);
        assert!(first.taken_over().is_cancelled(), "the dead connection is over");
        assert!(!sends(&first, 3, Duration::ZERO).await, "and sends nothing more");
        assert!(sends(&second, 1, Duration::ZERO).await);

        let third = Arc::new(pods[0].take_over("me", "c", 2, true).await);
        assert_eq!(third.base(), 3, "the pod's own count was out of date");
        assert!(second.taken_over().is_cancelled());
        assert!(sends(&third, 1, Duration::ZERO).await);
        assert_eq!(pods[2].take_over("me", "c", 0, true).await.base(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn another_pod_waits_for_the_message_on_its_way() {
        let pods = pods(2);
        let dead = Arc::new(pods[0].take_over("me", "c", 0, false).await);
        let sending = tokio::spawn(async move { sends(&dead, 1, Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(pods[1].take_over("me", "c", 0, true).await.base(), 1);
        assert!(sending.await.unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_reconnect_nobody_here_knows_waits_for_the_other_pods() {
        let pods = pods(2);
        let took = async |pod: usize, id: &str, utterances: u32, again: bool| {
            let start = Instant::now();
            let base = pods[pod].take_over("me", id, utterances, again).await.base();
            (base, start.elapsed())
        };
        assert_eq!(took(0, "new", 0, false).await, (0, Duration::ZERO));
        assert_eq!(took(0, "new", 1, true).await, (1, Duration::ZERO));
        assert_eq!(took(1, "restarted", 3, true).await, (3, ANSWER));
        let (base, _) = took(1, "new", 0, true).await;
        assert_eq!(base, 1);
        let other = pods[0].take_over("someone else", "new", 0, true).await;
        assert_eq!(other.base(), 0, "ids are private to their user and session");
    }

    async fn told(floor: &mut Floor) -> Option<Place> {
        timeout(Duration::from_millis(50), floor.moved()).await.ok()
    }

    /// The device used last speaks, whichever pod it is on, and an older one
    /// that only comes back does not take the voice again.
    #[tokio::test(start_paused = true)]
    async fn one_device_of_a_user_speaks() {
        let name = |n: &str| Some(n.to_owned());
        for (computer, phone) in [(0, 0), (0, 1)] {
            let pods = pods(3);
            let mut old = pods[computer].speak("me", "a", None, name("computer"));
            assert!(!old.replaces);
            let mut other = pods[phone].speak("someone else", "x", None, None);
            tokio::task::yield_now().await;
            let mut new = pods[phone].speak("me", "b", None, name("phone"));
            assert!(new.replaces);
            assert_eq!(told(&mut old).await, Some(name("phone")));
            assert_eq!(told(&mut new).await, None);
            assert_eq!(told(&mut other).await, None);

            for pod in &pods {
                let mut back = pod.speak("me", "a", Some(old.ticket), name("computer"));
                assert_eq!(told(&mut back).await, Some(name("phone")), "it lost its network");
            }
            let mut again = pods[2].speak("me", "b", Some(new.ticket), name("phone"));
            assert_eq!(told(&mut again).await, None, "the one that speaks may reconnect");
            assert!(!again.replaces);

            let mut taken_back = pods[computer].speak("me", "c", None, name("computer"));
            assert_eq!(told(&mut again).await, Some(name("computer")));
            assert_eq!(told(&mut taken_back).await, None);
        }
    }

    /// Its connection died before it was told its ticket: what was started last
    /// goes on speaking, and what was started before that does not.
    #[tokio::test(start_paused = true)]
    async fn a_device_that_does_not_know_its_ticket_keeps_its_place() {
        for again in [0, 1] {
            let pods = pods(2);
            let own_before = pods[0].speak("me", "yesterday's", None, None);
            tokio::task::yield_now().await;
            let started = pods[0].speak("me", "now", None, None).ticket;
            tokio::task::yield_now().await;
            let mut back = pods[again].speak("me", "now", None, None);
            assert_eq!(told(&mut back).await, None, "its own ended call is no rival");
            assert_eq!(back.ticket, started);

            let mut unknown = pods[again].speak("me", "of an old pod", None, None);
            assert_eq!(told(&mut unknown).await, None);
            tokio::task::yield_now().await;
            for pod in &pods {
                assert_eq!(told(&mut pod.speak("me", "now", None, None)).await, Some(None));
                let lost = Some(own_before.ticket);
                assert!(told(&mut pod.speak("me", "yesterday's", lost, None)).await.is_some());
            }
            assert_eq!(told(&mut unknown).await, None, "it still speaks");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_has_ended_keeps_no_other_device_quiet() {
        let pods = pods(2);
        let phone = pods[0].speak("me", "phone", None, None).ticket;
        tokio::task::yield_now().await;
        let _computer = pods[1].speak("me", "computer", None, None);
        tokio::task::yield_now().await;
        for pod in &pods {
            pod.end("me", "phone");
            tokio::task::yield_now().await;
            let back = &mut pod.speak("me", "phone", Some(phone), None);
            assert!(told(back).await.is_some(), "only the call that speaks counts");
        }
        pods[1].end("me", "computer");
        tokio::task::yield_now().await;
        for pod in &pods {
            let mut back = pod.speak("me", "phone", Some(phone), None);
            assert_eq!(told(&mut back).await, None, "back from its tunnel");
            assert!(!back.replaces);
        }
    }

    /// A pod that was restarted knows nobody: the others correct it.
    #[tokio::test(start_paused = true)]
    async fn a_new_pod_learns_who_speaks() {
        let (tx, _) = tokio::sync::broadcast::channel(64);
        let pod = || {
            let bus = tx.clone();
            let pod = Arc::new(Conversations::new(Box::new(move |event| {
                let _ = bus.send(event);
            })));
            tokio::spawn(listen(Arc::downgrade(&pod), tx.subscribe()));
            pod
        };
        let first = pod();
        let old = first.speak("me", "a", None, None);
        let mut new = first.speak("me", "b", None, Some("phone".into()));
        let restarted = pod();
        let mut back = restarted.speak("me", "a", Some(old.ticket), None);
        assert_eq!(told(&mut back).await, Some(Some("phone".into())));
        assert_eq!(told(&mut new).await, None);
    }
}
