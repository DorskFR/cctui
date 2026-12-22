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
use tokio::sync::mpsc;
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

/// The conversations this pod has held.
pub struct Conversations {
    pod: Uuid,
    publish: Publish,
    held: Mutex<Held>,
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
    async fn give(&self, owner: u64, utterances: u32) -> u32 {
        let mut dealt = self.dealt.lock().await;
        dealt.owner = dealt.owner.max(owner);
        dealt.utterances = dealt.utterances.max(utterances);
        dealt.utterances
    }
}

impl Conversations {
    fn new(publish: Publish) -> Self {
        Self { pod: Uuid::new_v4(), publish, held: Mutex::default(), asked: Mutex::default() }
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
}
