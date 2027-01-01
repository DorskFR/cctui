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

use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::bus::{Bus, BusEvent, RunningCall, VoiceEvent};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::desk::{Desk, Left, SharedDesk};

/// Longer than a browser goes on trying to reconnect.
const KEEP: Duration = Duration::from_mins(15);
const MAX_ID_LEN: usize = 64;
/// How long the pod that holds a conversation may take to say so. None does
/// when it was restarted.
const ANSWER: Duration = Duration::from_millis(1500);
/// How long it may then take to finish what it is sending: under what the
/// browser waits for a connection.
const LAST_MESSAGE: Duration = Duration::from_secs(7);

/// A page that lost its connection goes on trying, its microphone open, for
/// this long.
const RECONNECTS: Duration = Duration::from_mins(10);
/// One that closed its connection itself is back within this, or gone.
const CLOSED: Duration = Duration::from_secs(15);
/// A call ended from elsewhere is refused for this long: a page may sleep for
/// hours before it tries to come back.
const REFUSED: Duration = Duration::from_hours(24);
/// Of one user at a time.
const MAX_REFUSED: usize = 64;
const TICK: Duration = Duration::from_secs(5);
/// Every so many ticks the pods tell each other what they hold: one that has
/// just started knows nothing.
const TELL_EVERY: u32 = 4;

type Key = (String, String);
type Publish = Box<dyn Fn(VoiceEvent) + Send + Sync>;
/// Told of a session whose calls changed.
type Notify = Box<dyn Fn(String) + Send + Sync>;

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
    /// Whom it speaks with; empty until known.
    session: String,
    /// Unless it is heard of again, its call counts as gone then.
    gone_at: Instant,
    /// Tickets of the conversations before it, the latest last.
    earlier: Vec<(String, i64)>,
}

/// Enough for the devices of one user within [`KEEP`].
const EARLIER: usize = 16;

impl Speaker {
    fn connected(&self) -> bool {
        self.here.as_ref().is_some_and(|here| here.receiver_count() > 0)
    }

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

/// Where the voice went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The device, if it has a name.
    pub device: Option<String>,
    /// Nobody speaks there: the user ended the call from it.
    pub ended: bool,
}

impl Place {
    const fn to(device: Option<String>) -> Self {
        Self { device, ended: false }
    }
}

/// A call a user holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub scope: String,
    pub conversation: String,
    pub device: Option<String>,
    pub session: String,
    /// Unix milliseconds.
    pub since: i64,
}

/// A call that was ended from another device.
struct Refused {
    by: Option<String>,
    until: Instant,
}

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
        self.moved.borrow().clone().unwrap_or_default()
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

fn now_ms() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.ok().and_then(|d| i64::try_from(d.as_millis()).ok()).unwrap_or_default()
}

/// What the pod that held a conversation says about it.
enum Told {
    /// A last message is still on its way.
    Sending,
    Dealt(u32, Option<Box<Unheard>>),
}

/// What the user had not heard yet when a conversation moved to another pod.
#[derive(serde::Serialize, serde::Deserialize)]
struct Unheard {
    rest: Option<(String, Vec<String>)>,
    desk: Option<Left>,
}

/// The conversations this pod has held.
pub struct Conversations {
    pod: Uuid,
    publish: Publish,
    held: Mutex<Held>,
    speakers: Mutex<HashMap<String, Speaker>>,
    asked: Mutex<HashMap<Uuid, mpsc::UnboundedSender<Told>>>,
    refused: Mutex<HashMap<Key, Refused>>,
    notify: Notify,
    /// The calls as the pages of this pod know them, by user.
    shown: Mutex<HashMap<String, Call>>,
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
    /// What the last connection had not read out of a session's answer.
    rest: Mutex<Option<(String, Vec<String>)>>,
    /// Whom the last connection talked with, and what of theirs waits.
    desk: Mutex<Option<SharedDesk>>,
}

impl Ledger {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            dealt: tokio::sync::Mutex::default(),
            left: Mutex::new(Instant::now()),
            rest: Mutex::default(),
            desk: Mutex::default(),
        })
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
    fn new(publish: Publish, notify: Notify) -> Self {
        Self {
            pod: Uuid::new_v4(),
            publish,
            held: Mutex::default(),
            speakers: Mutex::default(),
            asked: Mutex::default(),
            refused: Mutex::default(),
            notify,
            shown: Mutex::default(),
        }
    }

    /// The pod's own, answering the other pods from its first use on.
    pub fn shared(bus: &Bus) -> Arc<Self> {
        static SHARED: OnceLock<Arc<Conversations>> = OnceLock::new();
        SHARED
            .get_or_init(|| {
                let events = bus.subscribe_voice();
                let (bus, pages) = (bus.clone(), bus.clone());
                // Each pod tells its own pages once it knows.
                let notify = Box::new(move |session_id| {
                    let changed = ServerEvent::VoiceCallsChanged { session_id };
                    pages.deliver_local(BusEvent::Server(changed));
                });
                let publish = Box::new(move |event| bus.publish_voice(event));
                let shared = Arc::new(Self::new(publish, notify));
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
            let (dealt, unheard) = self.ask(scope, id).await.unwrap_or_default();
            if let Some(Unheard { rest, desk }) = unheard.map(|unheard| *unheard) {
                *lock(&ledger.rest) = rest;
                *lock(&ledger.desk) = desk.map(|left| Arc::new(Mutex::new(Desk::of(left))));
            }
            utterances = ledger.give(owner, dealt.max(utterances)).await;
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
        session: &str,
    ) -> Floor {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        if let Some(place) = self.refusal(scope, &conversation) {
            let (_, moved) = watch::channel(Some(place));
            let ticket = ticket.unwrap_or_else(now_ms);
            return Floor { ticket, replaces: false, moved };
        }
        let mut speakers = lock(&self.speakers);
        speakers.retain(|_, s| s.connected() || s.since.elapsed() < KEEP);
        let before = speakers.get(scope);
        let last = before.map_or(0, |s| s.ticket);
        let known = before.and_then(|s| s.ticket_of(&conversation));
        let ticket = ticket.max(known).unwrap_or_else(|| now_ms().max(last + 1));
        let other = before.filter(|s| s.conversation != conversation && !s.over);
        if let Some(other) = other.filter(|s| s.ticket > ticket) {
            let (_, moved) = watch::channel(Some(Place::to(other.device.clone())));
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
            session: session.to_owned(),
            gone_at: Instant::now() + RECONNECTS,
            earlier,
        };
        if let Some(Speaker { here: Some(here), .. }) = speakers.insert(scope.to_owned(), speaker)
            && replaces
        {
            here.send_replace(Some(Place::to(device.clone())));
        }
        drop(speakers);
        let (from, scope) = (self.pod, scope.to_owned());
        let floor = Floor { ticket, replaces, moved };
        (self.publish)(VoiceEvent::Speaks {
            from,
            scope: scope.clone(),
            conversation,
            ticket,
            device,
        });
        self.tell_call(&scope);
        self.show();
        floor
    }

    /// The call goes on with another session.
    pub fn follow(&self, scope: &str, conversation: &str, session: &str) {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        match lock(&self.speakers).get_mut(scope) {
            Some(s) if s.conversation == conversation => session.clone_into(&mut s.session),
            _ => return,
        }
        self.tell_call(scope);
        self.show();
    }

    /// The page closed the connection of this call itself, and did not say that
    /// the call is over.
    pub fn closed(&self, scope: &str, conversation: &str) {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        match lock(&self.speakers).get_mut(scope) {
            Some(s) if s.conversation == conversation && !s.connected() => {
                s.gone_at = Instant::now() + CLOSED;
            }
            _ => return,
        }
        self.tell_call(scope);
    }

    /// The calls that go on now, or may: a device without a network still has
    /// its microphone open.
    pub fn calls(&self) -> Vec<Call> {
        let now = Instant::now();
        let going =
            |s: &Speaker| !s.over && !s.session.is_empty() && (s.connected() || s.gone_at > now);
        lock(&self.speakers)
            .iter()
            .filter(|(_, s)| going(s))
            .map(|(scope, s)| Call {
                scope: scope.clone(),
                conversation: s.conversation.clone(),
                device: s.device.clone(),
                session: s.session.clone(),
                since: s.ticket,
            })
            .collect()
    }

    /// Ends this call on whatever device it runs, for good: only a new one,
    /// started by hand, is let in again. `by` is the device that asks.
    pub fn hang_up(&self, scope: &str, conversation: &str, by: Option<String>) {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        self.refuse(scope, &conversation, by, REFUSED);
        self.tell_refused();
        // Once: a refusal is told again for as long as it holds, and a later call must not hear it.
        let (from, scope) = (self.pod, scope.to_owned());
        (self.publish)(VoiceEvent::Ended { from, scope, conversation });
        self.show();
    }

    fn refuse(&self, scope: &str, conversation: &str, by: Option<String>, lasts: Duration) {
        let mut refused = lock(&self.refused);
        refused.retain(|_, r| r.until > Instant::now());
        let key = (scope.to_owned(), conversation.to_owned());
        if !refused.contains_key(&key) {
            let theirs = refused.iter().filter(|((of, _), _)| of == scope);
            let known = theirs.clone().count();
            let first = theirs.min_by_key(|(_, r)| r.until).map(|(key, _)| key.clone());
            if let Some(first) = first.filter(|_| known >= MAX_REFUSED) {
                refused.remove(&first);
            }
            let until = Instant::now() + lasts.min(REFUSED);
            refused.insert(key, Refused { by: by.clone(), until });
        }
        drop(refused);
        if let Some(speaker) = lock(&self.speakers).get_mut(scope)
            && speaker.conversation == conversation
        {
            speaker.over = true;
            if let Some(here) = speaker.here.take() {
                here.send_replace(Some(Place { device: by, ended: true }));
            }
        }
    }

    fn refusal(&self, scope: &str, conversation: &str) -> Option<Place> {
        let key = (scope.to_owned(), conversation.to_owned());
        lock(&self.refused)
            .get(&key)
            .filter(|known| known.until > Instant::now())
            .map(|known| Place { device: known.by.clone(), ended: true })
    }

    fn tell_refused(&self) {
        let now = Instant::now();
        let all: Vec<VoiceEvent> = lock(&self.refused)
            .iter()
            .filter(|(_, r)| r.until > now)
            .map(|((scope, conversation), r)| VoiceEvent::HungUp {
                from: self.pod,
                scope: scope.clone(),
                conversation: conversation.clone(),
                by: r.by.clone(),
                for_ms: millis(r.until - now),
            })
            .collect();
        all.into_iter().for_each(&self.publish);
    }

    /// Tells the other pods of the call of this user.
    fn tell_call(&self, scope: &str) {
        let call = lock(&self.speakers).get(scope).filter(|s| !s.over).map(|s| RunningCall {
            from: self.pod,
            scope: scope.to_owned(),
            conversation: s.conversation.clone(),
            ticket: s.ticket,
            device: s.device.clone(),
            session: s.session.clone(),
            for_ms: millis(s.gone_at.saturating_duration_since(Instant::now())),
        });
        if let Some(call) = call {
            (self.publish)(VoiceEvent::Call(Box::new(call)));
        }
    }

    /// Another pod holds this call, or did.
    fn called(&self, call: Call, for_ms: u64) {
        let Call { scope, conversation, device, session, since } = call;
        let gone_at = Instant::now() + Duration::from_millis(for_ms).min(RECONNECTS);
        let known =
            lock(&self.speakers).get(&scope).is_some_and(|s| s.conversation == conversation);
        if !known {
            self.spoken_for(scope.clone(), conversation.clone(), since, device);
        }
        if let Some(s) = lock(&self.speakers).get_mut(&scope)
            && s.conversation == conversation
        {
            s.gone_at = gone_at;
            s.session = session;
        }
    }

    /// Lets the pages of this pod know what changed since they were told last.
    fn show(&self) {
        let now: HashMap<String, Call> =
            self.calls().into_iter().map(|call| (call.scope.clone(), call)).collect();
        let mut shown = lock(&self.shown);
        let mut sessions: Vec<String> = Vec::new();
        for (scope, call) in &now {
            if shown.get(scope) != Some(call) {
                sessions.push(call.session.clone());
            }
        }
        for (scope, call) in shown.iter() {
            if now.get(scope).is_none_or(|n| n.session != call.session) {
                sessions.push(call.session.clone());
            }
        }
        *shown = now;
        drop(shown);
        sessions.sort_unstable();
        sessions.dedup();
        sessions.into_iter().for_each(&self.notify);
    }

    fn tick(&self, tells: bool) {
        if tells {
            let held: Vec<String> = lock(&self.speakers)
                .iter_mut()
                .filter(|(_, s)| s.connected())
                .map(|(scope, s)| {
                    s.gone_at = Instant::now() + RECONNECTS;
                    scope.clone()
                })
                .collect();
            for scope in &held {
                self.tell_call(scope);
            }
            self.tell_refused();
        }
        self.show();
    }

    /// The user ended this call: another device that only lost its network may
    /// speak again.
    pub fn end(&self, scope: &str, conversation: &str) {
        let conversation: String = conversation.chars().take(MAX_ID_LEN).collect();
        self.ended(scope, &conversation);
        let (from, scope) = (self.pod, scope.to_owned());
        (self.publish)(VoiceEvent::Ended { from, scope, conversation });
        self.show();
    }

    fn ended(&self, scope: &str, conversation: &str) {
        if let Some(speaker) = lock(&self.speakers).get_mut(scope)
            && speaker.conversation == conversation
        {
            speaker.over = true;
        }
    }

    /// A device spoke up on another pod.
    fn spoken_for(&self, scope: String, conversation: String, ticket: i64, device: Option<String>) {
        if self.refusal(&scope, &conversation).is_some() {
            return self.tell_refused();
        }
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
        let before = speakers.get(&scope);
        let earlier = before.map(Speaker::tickets).unwrap_or_default();
        let session = before.filter(|s| s.conversation == conversation).map(|s| s.session.clone());
        let next = Speaker {
            ticket,
            conversation,
            device,
            since,
            here: None,
            over: false,
            session: session.unwrap_or_default(),
            gone_at: since + RECONNECTS,
            earlier,
        };
        let (conversation, device) = (next.conversation.clone(), next.device.clone());
        if let Some(Speaker { conversation: before, here: Some(here), .. }) =
            speakers.insert(scope, next)
            && before != conversation
        {
            here.send_replace(Some(Place::to(device)));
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
    /// one that held it had dealt with, and what the user had not heard yet.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn ask(&self, scope: &str, conversation: String) -> Option<(u32, Option<Box<Unheard>>)> {
        let claim = Uuid::new_v4();
        let (tx, mut answers) = mpsc::unbounded_channel();
        lock(&self.asked).insert(claim, tx);
        let scope = scope.to_owned();
        (self.publish)(VoiceEvent::TakeOver { from: self.pod, claim, scope, conversation });
        let mut wait = ANSWER;
        let answer = loop {
            match timeout(wait, answers.recv()).await {
                Ok(Some(Told::Sending)) => wait = LAST_MESSAGE,
                Ok(Some(Told::Dealt(utterances, unheard))) => break Some((utterances, unheard)),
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
        (self.publish)(VoiceEvent::TakenOver { claim, utterances: None, left: None });
        let this = self.clone();
        tokio::spawn(async move {
            let utterances = Some(ledger.give(owner, 0).await);
            let desk = lock(&ledger.desk).take();
            let unheard = Unheard {
                rest: lock(&ledger.rest).take(),
                desk: desk.map(|desk| lock(&desk).leave()),
            };
            let left = serde_json::to_value(unheard).ok();
            (this.publish)(VoiceEvent::TakenOver { claim, utterances, left });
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
            VoiceEvent::Call(call) if call.from != self.pod => {
                let RunningCall { scope, conversation, ticket, device, session, for_ms, .. } =
                    *call;
                let call = Call { scope, conversation, device, session, since: ticket };
                self.called(call, for_ms);
            }
            VoiceEvent::HungUp { from, scope, conversation, by, for_ms } if from != self.pod => {
                self.refuse(&scope, &conversation, by, Duration::from_millis(for_ms));
            }
            VoiceEvent::Ended { from, scope, conversation } if from != self.pod => {
                self.ended(&scope, &conversation);
            }
            VoiceEvent::TakenOver { claim, utterances, left } => {
                if let Some(asked) = lock(&self.asked).get(&claim) {
                    let unheard = left.and_then(|left| serde_json::from_value(left).ok());
                    let _ =
                        asked.send(utterances.map_or(Told::Sending, |n| Told::Dealt(n, unheard)));
                }
            }
            _ => return,
        }
        self.show();
    }
}

async fn listen(
    conversations: Weak<Conversations>,
    mut events: tokio::sync::broadcast::Receiver<VoiceEvent>,
) {
    let mut tick = tokio::time::interval(TICK);
    let mut ticks = 0;
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            _ = tick.tick() => {
                let Some(conversations) = conversations.upgrade() else { break };
                conversations.tick(ticks % TELL_EVERY == 0);
                ticks = ticks.wrapping_add(1);
                continue;
            }
        };
        match event {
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

    /// Leaves to the next connection what this one had not read out of `session`.
    pub fn leave(&self, session: String, lines: Vec<String>) {
        *lock(&self.ledger.rest) = Some((session, lines));
    }

    pub fn rest(&self) -> Option<(String, Vec<String>)> {
        lock(&self.ledger.rest).take()
    }

    /// Makes `desk` the one of this conversation; the one of the connection before.
    pub fn desk(&self, desk: SharedDesk) -> Option<SharedDesk> {
        lock(&self.ledger.desk).replace(desk)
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
        Self::new(Box::new(|_| {}), Box::new(|_| {}))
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
                let pod = Arc::new(Conversations::new(
                    Box::new(move |event| {
                        let _ = bus.send(event);
                    }),
                    Box::new(|_| {}),
                ));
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
    async fn every_call_of_a_day_can_be_ended_from_elsewhere() {
        let calls = Conversations::default();
        for n in 0..=MAX_REFUSED {
            let id = format!("call {n}");
            let mut floor = calls.speak("me", &id, None, None, "w");
            calls.hang_up("me", &id, Some("Phone".into()));
            let told = timeout(Duration::from_secs(1), floor.moved()).await;
            assert!(told.is_ok_and(|place| place.ended), "{id}");
            assert!(calls.calls().is_empty(), "{id}");
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert!(calls.refusal("me", &format!("call {MAX_REFUSED}")).is_some());
        assert!(calls.refusal("me", "call 0").is_none(), "the oldest makes room");
        assert!(calls.refusal("me", "call 1").is_some());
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

    /// An answer waits to be heard while the phone loses its network, and it comes back to another
    /// pod: the answer waits there.
    #[tokio::test(start_paused = true)]
    async fn what_was_not_heard_moves_from_pod_to_pod() {
        let pods = pods(3);
        let desk = || -> SharedDesk {
            let nobody = crate::desk::Named { id: "w".into(), name: String::new(), helper: false };
            Arc::new(Mutex::new(Desk::alone(nobody)))
        };
        let from = serde_json::json!({ "id": "a", "name": "Alpha", "helper": false });
        let left = serde_json::json!({
            "known": [from], "waiting": [{ "from": from, "text": "It is done." }],
            "unannounced": [], "drafts": { "b": "Half an" }, "begun": {}, "hushed": {},
            "hinted": false,
        });
        let first = pods[0].take_over("me", "c", 0, false).await;
        let waits = Desk::of(serde_json::from_value(left.clone()).unwrap());
        assert!(first.desk(Arc::new(Mutex::new(waits))).is_none());
        let rest = || ("w".to_owned(), vec!["And the last part.".to_owned()]);
        first.leave(rest().0, rest().1);
        // Its loop is over: the phone's connection was closed first.
        drop(first);

        for pod in [1, 2, 0] {
            let next = pods[pod].take_over("me", "c", 0, true).await;
            let older = next.desk(desk()).expect("what waited came along");
            assert_eq!(lock(&older).heard_from(), ["a", "b"]);
            let came = lock(&older).leave();
            assert_eq!(serde_json::to_value(&came).unwrap(), left, "to pod {pod}");
            assert!(next.desk(Arc::new(Mutex::new(Desk::of(came)))).is_some());
            assert_eq!(next.rest(), Some(rest()));
            next.leave(rest().0, rest().1);
        }

        // Both connections were open when it came: it waits once.
        let again = || serde_json::from_value::<Left>(left.clone()).unwrap();
        let mut both = Desk::of(again());
        both.inherit(again());
        assert_eq!(serde_json::to_value(both.leave()).unwrap(), left);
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

    fn to(device: &str) -> Place {
        Place::to(Some(device.into()))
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
            let mut old = pods[computer].speak("me", "a", None, name("computer"), "s");
            assert!(!old.replaces);
            let mut other = pods[phone].speak("someone else", "x", None, None, "s");
            tokio::task::yield_now().await;
            let mut new = pods[phone].speak("me", "b", None, name("phone"), "s");
            assert!(new.replaces);
            assert_eq!(told(&mut old).await, Some(to("phone")));
            assert_eq!(told(&mut new).await, None);
            assert_eq!(told(&mut other).await, None);

            for pod in &pods {
                let mut back = pod.speak("me", "a", Some(old.ticket), name("computer"), "s");
                assert_eq!(told(&mut back).await, Some(to("phone")), "it lost its network");
            }
            let mut again = pods[2].speak("me", "b", Some(new.ticket), name("phone"), "s");
            assert_eq!(told(&mut again).await, None, "the one that speaks may reconnect");
            assert!(!again.replaces);

            let mut taken_back = pods[computer].speak("me", "c", None, name("computer"), "s");
            assert_eq!(told(&mut again).await, Some(to("computer")));
            assert_eq!(told(&mut taken_back).await, None);
        }
    }

    /// Its connection died before it was told its ticket: what was started last
    /// goes on speaking, and what was started before that does not.
    #[tokio::test(start_paused = true)]
    async fn a_device_that_does_not_know_its_ticket_keeps_its_place() {
        for again in [0, 1] {
            let pods = pods(2);
            let own_before = pods[0].speak("me", "yesterday's", None, None, "s");
            tokio::task::yield_now().await;
            let started = pods[0].speak("me", "now", None, None, "s").ticket;
            tokio::task::yield_now().await;
            let mut back = pods[again].speak("me", "now", None, None, "s");
            assert_eq!(told(&mut back).await, None, "its own ended call is no rival");
            assert_eq!(back.ticket, started);

            let mut unknown = pods[again].speak("me", "of an old pod", None, None, "s");
            assert_eq!(told(&mut unknown).await, None);
            tokio::task::yield_now().await;
            for pod in &pods {
                assert_eq!(
                    told(&mut pod.speak("me", "now", None, None, "s")).await,
                    Some(Place::default())
                );
                let lost = Some(own_before.ticket);
                assert!(told(&mut pod.speak("me", "yesterday's", lost, None, "s")).await.is_some());
            }
            assert_eq!(told(&mut unknown).await, None, "it still speaks");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_has_ended_keeps_no_other_device_quiet() {
        let pods = pods(2);
        let phone = pods[0].speak("me", "phone", None, None, "s").ticket;
        tokio::task::yield_now().await;
        let _computer = pods[1].speak("me", "computer", None, None, "s");
        tokio::task::yield_now().await;
        for pod in &pods {
            pod.end("me", "phone");
            tokio::task::yield_now().await;
            let back = &mut pod.speak("me", "phone", Some(phone), None, "s");
            assert!(told(back).await.is_some(), "only the call that speaks counts");
        }
        pods[1].end("me", "computer");
        tokio::task::yield_now().await;
        for pod in &pods {
            let mut back = pod.speak("me", "phone", Some(phone), None, "s");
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
            let pod = Arc::new(Conversations::new(
                Box::new(move |event| {
                    let _ = bus.send(event);
                }),
                Box::new(|_| {}),
            ));
            tokio::spawn(listen(Arc::downgrade(&pod), tx.subscribe()));
            pod
        };
        let first = pod();
        let old = first.speak("me", "a", None, None, "s");
        let mut new = first.speak("me", "b", None, Some("phone".into()), "s");
        let restarted = pod();
        let mut back = restarted.speak("me", "a", Some(old.ticket), None, "s");
        assert_eq!(told(&mut back).await, Some(to("phone")));
        assert_eq!(told(&mut new).await, None);
    }

    fn conversations(calls: &[Call]) -> Vec<&str> {
        calls.iter().map(|c| c.conversation.as_str()).collect()
    }

    /// Lets every pod hear what was said, without the time to tick.
    async fn heard() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn every_pod_knows_a_running_call_and_its_end() {
        let pods = pods(3);
        let floor = pods[0].speak("me", "a", None, Some("computer".into()), "s");
        heard().await;
        for pod in &pods {
            let calls = pod.calls();
            assert_eq!(conversations(&calls), ["a"]);
            assert_eq!(calls[0].device.as_deref(), Some("computer"));
            assert_eq!((calls[0].session.as_str(), calls[0].since), ("s", floor.ticket));
        }
        pods[0].follow("me", "a", "next");
        heard().await;
        assert_eq!(pods[2].calls()[0].session, "next");
        tokio::time::sleep(RECONNECTS * 3).await;
        assert_eq!(conversations(&pods[1].calls()), ["a"], "it goes on for as long as it runs");
        pods[0].end("me", "a");
        heard().await;
        assert!(pods.iter().all(|p| p.calls().is_empty()));
    }

    /// Two devices of one name, and of one user or two.
    #[tokio::test(start_paused = true)]
    async fn a_call_ended_from_elsewhere_stays_ended() {
        for (holder, asked) in [(0, 0), (0, 1)] {
            let pods = pods(3);
            let name = || Some("Firefox".to_owned());
            let mut call = pods[holder].speak("me", "a", None, name(), "s");
            let mut other = pods[holder].speak("you", "b", None, name(), "s");
            heard().await;
            pods[asked].hang_up("me", "a", Some("phone".into()));
            let ended = Place { device: Some("phone".into()), ended: true };
            assert_eq!(told(&mut call).await, Some(ended.clone()));
            assert_eq!(told(&mut other).await, None);
            for pod in &pods {
                assert_eq!(conversations(&pod.calls()), ["b"]);
                for ticket in [Some(call.ticket), None] {
                    let mut back = pod.speak("me", "a", ticket, name(), "s");
                    assert_eq!(told(&mut back).await, Some(ended.clone()), "by itself");
                }
            }
            let mut by_hand = pods[holder].speak("me", "c", None, name(), "s");
            assert_eq!(told(&mut by_hand).await, None);
            heard().await;
            assert_eq!(pods[asked].calls().len(), 2);
        }
    }

    /// The servers restart one after the other while the page sleeps.
    #[tokio::test(start_paused = true)]
    async fn a_new_pod_learns_of_running_and_of_ended_calls() {
        let (tx, _) = tokio::sync::broadcast::channel(64);
        let pod = || {
            let bus = tx.clone();
            let publish = Box::new(move |event| drop(bus.send(event)));
            let pod = Arc::new(Conversations::new(publish, Box::new(|_| {})));
            tokio::spawn(listen(Arc::downgrade(&pod), tx.subscribe()));
            pod
        };
        let first = pod();
        let _running = first.speak("you", "b", None, None, "s");
        let ticket = first.speak("me", "a", None, None, "s").ticket;
        first.hang_up("me", "a", None);
        let second = pod();
        tokio::time::sleep(TICK * (TELL_EVERY + 1)).await;
        assert_eq!(conversations(&second.calls()), ["b"]);
        drop(first);
        let third = pod();
        tokio::time::sleep(TICK * (TELL_EVERY + 1)).await;
        let mut back = third.speak("me", "a", Some(ticket), None, "s");
        assert!(told(&mut back).await.is_some_and(|p| p.ended));
        tokio::time::sleep(REFUSED).await;
        assert!(second.refusal("me", "a").is_none(), "nor do they keep it alive for ever");
    }

    /// A device without a network may still hear: its call shows until its page
    /// has given up. One that closed its page is gone soon.
    #[tokio::test(start_paused = true)]
    async fn a_call_that_lost_its_connection_shows_until_its_page_gives_up() {
        for (closes, before, after) in [(false, 9 * 60, 11 * 60), (true, 10, 20)] {
            let pods = pods(2);
            drop(pods[0].speak("me", "a", None, None, "s"));
            if closes {
                pods[0].closed("me", "a");
            }
            tokio::time::sleep(Duration::from_secs(before)).await;
            assert!(pods.iter().all(|p| p.calls().len() == 1), "closes: {closes}");
            tokio::time::sleep(Duration::from_secs(after - before)).await;
            assert!(pods.iter().all(|p| p.calls().is_empty()), "closes: {closes}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn pages_hear_of_a_call_only_when_it_changes() {
        let (tx, mut told) = mpsc::unbounded_channel();
        let notify = Box::new(move |session| drop(tx.send(session)));
        let pod = Arc::new(Conversations::new(Box::new(|_| {}), notify));
        let (_bus, events) = tokio::sync::broadcast::channel(4);
        tokio::spawn(listen(Arc::downgrade(&pod), events));
        let _a = pod.speak("me", "a", None, None, "s");
        tokio::time::sleep(Duration::from_mins(5)).await;
        assert_eq!((told.try_recv().ok().as_deref(), told.try_recv().is_err()), (Some("s"), true));
        pod.follow("me", "a", "t");
        assert_eq!(told.try_recv().unwrap() + &told.try_recv().unwrap(), "st");
        pod.end("me", "a");
        assert_eq!(told.try_recv().unwrap(), "t");
    }
}
