use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use cctui_proto::ws::TuiCommand;
use tokio::sync::oneshot;

use crate::error::ClientError;

/// What the server forgets when a socket drops, and the client must re-send.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SubscriptionState {
    sessions: BTreeSet<String>,
    terminals: BTreeSet<String>,
    texts: BTreeSet<String>,
}

impl SubscriptionState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, command: &TuiCommand) {
        match command {
            TuiCommand::Subscribe { session_id } => {
                self.sessions.insert(session_id.clone());
            }
            TuiCommand::Unsubscribe { session_id } => {
                self.sessions.remove(session_id);
                self.terminals.remove(session_id);
                self.texts.remove(session_id);
            }
            TuiCommand::WatchTerminal { session_id, watch } => {
                if *watch {
                    self.terminals.insert(session_id.clone());
                } else {
                    self.terminals.remove(session_id);
                }
            }
            TuiCommand::WatchText { session_id, watch } => {
                if *watch {
                    self.texts.insert(session_id.clone());
                } else {
                    self.texts.remove(session_id);
                }
            }
            TuiCommand::Message { .. }
            | TuiCommand::PermissionResponse { .. }
            | TuiCommand::Present { .. } => {}
        }
    }

    /// The commands that rebuild this state on a fresh socket.
    #[must_use]
    pub fn replay(&self) -> Vec<TuiCommand> {
        let mut out: Vec<TuiCommand> = self
            .sessions
            .iter()
            .map(|session_id| TuiCommand::Subscribe { session_id: session_id.clone() })
            .collect();
        out.extend(self.terminals.iter().map(|session_id| TuiCommand::WatchTerminal {
            session_id: session_id.clone(),
            watch: true,
        }));
        out.extend(self.texts.iter().map(|session_id| TuiCommand::WatchText {
            session_id: session_id.clone(),
            watch: true,
        }));
        out
    }

    #[must_use]
    pub fn is_subscribed(&self, session_id: &str) -> bool {
        self.sessions.contains(session_id)
    }

    #[must_use]
    pub fn watches_terminal(&self, session_id: &str) -> bool {
        self.terminals.contains(session_id)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.terminals.is_empty() && self.texts.is_empty()
    }
}

/// The server's verdict on one sent message. `ok` means queued to a daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ack {
    pub session_id: String,
    pub client_msg_id: String,
    pub ok: bool,
    pub error: Option<String>,
    pub command_id: Option<uuid::Uuid>,
}

/// Outstanding `client_msg_id` → waiter map.
#[derive(Debug, Default)]
pub struct AckRegistry {
    pending: Mutex<Vec<(String, oneshot::Sender<Ack>)>>,
}

impl AckRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `client_msg_id` and returns the handle that resolves on its ack.
    #[must_use]
    pub fn register(&self, client_msg_id: String) -> oneshot::Receiver<Ack> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.push((client_msg_id, tx));
        }
        rx
    }

    /// Whether the ack matched a waiter.
    #[must_use]
    pub fn resolve(&self, ack: Ack) -> bool {
        let Ok(mut pending) = self.pending.lock() else { return false };
        let Some(index) = pending.iter().position(|(id, _)| *id == ack.client_msg_id) else {
            return false;
        };
        let (_, tx) = pending.swap_remove(index);
        drop(pending);
        tx.send(ack).is_ok()
    }

    pub fn forget(&self, client_msg_id: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|(id, _)| id != client_msg_id);
        }
    }

    /// Drops every waiter: a lost socket means those acks will never arrive.
    pub fn fail_all(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.lock().map_or(0, |pending| pending.len())
    }
}

/// Reconnect delay for attempt `n`, capped so a long outage still retries.
#[must_use]
pub const fn backoff(attempt: u32) -> Duration {
    let secs = match attempt {
        0 => 1,
        1 => 2,
        2 => 4,
        3 => 8,
        4 => 16,
        _ => 30,
    };
    Duration::from_secs(secs)
}

/// What to do about a socket that has been quiet for a while.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Live,
    /// Quiet: prove the socket is still there.
    Probe,
    /// Quiet past a completed probe: the socket is half-open.
    Dead,
}

/// Turns "time since the last frame" into a verdict.
///
/// A TCP connection dropped by a NAT or a load balancer stays writable, so
/// silence — not a write error — is the only signal a client gets.
#[derive(Debug, Clone, Copy)]
pub struct Watchdog {
    pub probe_after: Duration,
    pub dead_after: Duration,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self { probe_after: Duration::from_secs(30), dead_after: Duration::from_secs(75) }
    }
}

impl Watchdog {
    #[must_use]
    pub fn check(&self, quiet_for: Duration) -> Health {
        if quiet_for >= self.dead_after {
            Health::Dead
        } else if quiet_for >= self.probe_after {
            Health::Probe
        } else {
            Health::Live
        }
    }

    /// How often the loop must ask [`Self::check`] to catch both thresholds.
    #[must_use]
    pub fn tick(&self) -> Duration {
        (self.probe_after / 2).max(Duration::from_millis(20))
    }
}

/// Waits for the ack of one sent message.
#[derive(Debug)]
pub struct AckHandle {
    client_msg_id: String,
    rx: oneshot::Receiver<Ack>,
}

impl AckHandle {
    #[must_use]
    pub const fn new(client_msg_id: String, rx: oneshot::Receiver<Ack>) -> Self {
        Self { client_msg_id, rx }
    }

    #[must_use]
    pub fn client_msg_id(&self) -> &str {
        &self.client_msg_id
    }

    /// `Disconnected` if the socket dropped before the ack, `AckTimeout` if it
    /// simply never came.
    pub async fn wait(self, timeout: Duration) -> Result<Ack, ClientError> {
        let Self { client_msg_id, rx } = self;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(ack)) => Ok(ack),
            Ok(Err(_)) => Err(ClientError::Disconnected),
            Err(_) => Err(ClientError::AckTimeout(client_msg_id)),
        }
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use super::*;

    fn ack(client_msg_id: &str) -> Ack {
        Ack {
            session_id: "s1".to_owned(),
            client_msg_id: client_msg_id.to_owned(),
            ok: true,
            error: None,
            command_id: None,
        }
    }

    #[tokio::test]
    async fn the_matching_ack_resolves_its_own_handle() {
        let registry = AckRegistry::new();
        let first = AckHandle::new("m1".to_owned(), registry.register("m1".to_owned()));
        let second = AckHandle::new("m2".to_owned(), registry.register("m2".to_owned()));
        assert_eq!(registry.pending_count(), 2);

        assert!(registry.resolve(ack("m2")));
        assert_eq!(registry.pending_count(), 1);

        let resolved = second.wait(Duration::from_millis(50)).await.unwrap();
        assert_eq!(resolved.client_msg_id, "m2");
        assert!(matches!(
            first.wait(Duration::from_millis(10)).await,
            Err(ClientError::AckTimeout(id)) if id == "m1"
        ));
    }

    #[tokio::test]
    async fn a_dropped_socket_fails_every_waiter() {
        let registry = AckRegistry::new();
        let handle = AckHandle::new("m1".to_owned(), registry.register("m1".to_owned()));
        registry.fail_all();
        assert_eq!(registry.pending_count(), 0);
        assert!(matches!(
            handle.wait(Duration::from_secs(5)).await,
            Err(ClientError::Disconnected)
        ));
    }
}
