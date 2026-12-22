//! One count of dealt-with utterances per live voice conversation, shared by
//! its successive connections.
//!
//! A phone that loses its network leaves its connection open here, with speech
//! still queued in it or held. The browser says that speech again on the next
//! connection, so the next one takes over: the old one sends nothing more, and
//! the browser learns what it had already sent.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Longer than a browser goes on trying to reconnect.
const KEEP: Duration = Duration::from_mins(15);
const MAX_ID_LEN: usize = 64;

static CONVERSATIONS: LazyLock<Mutex<Conversations>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Conversations {
    claims: u64,
    open: HashMap<(String, String), Conversation>,
}

struct Conversation {
    ledger: Arc<Ledger>,
    holder: CancellationToken,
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
        Arc::strong_count(self) == 1
            && self.left.lock().unwrap_or_else(PoisonError::into_inner).elapsed() > KEEP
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
        *self.ledger.left.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }
}

impl Claim {
    /// For a browser that does not name its conversation.
    pub fn alone() -> Self {
        Self { ledger: Ledger::new(), owner: 0, base: 0, taken_over: CancellationToken::new() }
    }

    /// Takes conversation `id` over from its previous connection, once a
    /// message that one is sending has left. `utterances` is how many the
    /// browser knows to be dealt with.
    pub async fn take_over(scope: String, id: &str, utterances: u32) -> Self {
        let (ledger, owner, taken_over) = {
            let mut all = CONVERSATIONS.lock().unwrap_or_else(PoisonError::into_inner);
            all.open.retain(|_, c| !c.ledger.stale());
            all.claims += 1;
            let owner = all.claims;
            let taken_over = CancellationToken::new();
            let id = id.chars().take(MAX_ID_LEN).collect();
            let conversation = all.open.entry((scope, id)).or_insert_with(|| Conversation {
                ledger: Ledger::new(),
                holder: CancellationToken::new(),
            });
            std::mem::replace(&mut conversation.holder, taken_over.clone()).cancel();
            let ledger = conversation.ledger.clone();
            drop(all);
            (ledger, owner, taken_over)
        };
        let base = {
            let mut dealt = ledger.dealt.lock().await;
            dealt.owner = dealt.owner.max(owner);
            dealt.utterances = dealt.utterances.max(utterances);
            dealt.utterances
        };
        Self { ledger, owner, base, taken_over }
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
