//! One off-loop op in flight per session; later commands for it wait their turn.

use std::collections::{HashMap, VecDeque};
use std::future::Future;

use cctui_proto::adapter::AdapterCommand;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::peer_queue::PeerTurn;
use super::{AdapterEvent, Driver};

pub(super) struct LaneDone {
    local_id: String,
    undelivered: Vec<PeerTurn>,
    /// Runs once the lane is free, behind what waits there.
    again: Option<AdapterCommand>,
    /// Not done: the op waits for the worker to take a message, or no longer does.
    waiting: Option<bool>,
}

#[derive(Default)]
struct Lane {
    queue: VecDeque<AdapterCommand>,
    running: usize,
    waiting: bool,
    stop: CancellationToken,
    /// Keeps a daemon update out while something is typed. A message that waits
    /// for the worker can wait for hours and lets it pass.
    busy: Option<crate::selfupdate::BusyTurn>,
}

impl Lane {
    fn set_waiting(&mut self, waiting: bool) {
        self.waiting = waiting;
        self.busy = (!waiting).then(crate::selfupdate::BusyTurn::hold);
    }
}

/// What lets a delivery wait in its lane for as long as the session lives.
pub(super) struct Patience {
    local_id: String,
    pub(super) stop: CancellationToken,
    lanes: mpsc::UnboundedSender<LaneDone>,
    /// The reply that may wait, for the server to know.
    command_id: Option<uuid::Uuid>,
}

impl Patience {
    /// From here on the answers to questions and prompts pass: one can be what the message waits
    /// for.
    pub(super) fn begin(&self) {
        self.say(true);
    }

    pub(super) fn end(&self) {
        self.say(false);
    }

    fn say(&self, waiting: bool) {
        let local_id = self.local_id.clone();
        let (undelivered, waiting) = (Vec::new(), Some(waiting));
        let _ = self.lanes.send(LaneDone { local_id, undelivered, again: None, waiting });
    }

    /// What tells a server that its reply is held.
    pub(super) fn held(&self) -> Option<AdapterEvent> {
        crate::servercaps::server_supports(cctui_proto::capability::REPLY_HELD).then_some(())?;
        let (local_id, command_id) = (self.local_id.clone(), self.command_id?);
        Some(AdapterEvent::ReplyHeld { local_id, command_id })
    }
}

/// The session was removed while a message waited for it, or the daemon stops. Reported as nothing:
/// a sender told of a failure sends again, and would wake the session.
#[derive(Debug, thiserror::Error)]
#[error("the session was ended before it took the message")]
pub(super) struct CalledOff {
    /// Nothing of the message is in the worker's input line.
    pub(super) untyped: bool,
}

pub(super) struct LaneOutcome {
    pub(super) result: anyhow::Result<()>,
    pub(super) undelivered: Vec<PeerTurn>,
    /// Not carried out: it goes through the lane once more, and reports then.
    again: Option<AdapterCommand>,
}

impl From<anyhow::Result<()>> for LaneOutcome {
    fn from(result: anyhow::Result<()>) -> Self {
        Self { result, undelivered: Vec::new(), again: None }
    }
}

pub(super) struct Lanes {
    /// Keyed by sessions with an op in flight.
    busy: HashMap<String, Lane>,
    done_tx: mpsc::UnboundedSender<LaneDone>,
    pub(super) done_rx: mpsc::UnboundedReceiver<LaneDone>,
}

impl Default for Lanes {
    fn default() -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Self { busy: HashMap::new(), done_tx, done_rx }
    }
}

impl Lanes {
    pub(super) fn is_busy(&self, local_id: &str) -> bool {
        self.busy.contains_key(local_id)
    }

    #[cfg(test)]
    pub(super) fn queued(&self, local_id: &str) -> usize {
        self.busy.get(local_id).map_or(0, |lane| lane.queue.len())
    }

    /// Opens the lane of `local_id`; its op must follow.
    pub(super) fn patience(
        &mut self,
        local_id: &str,
        shutdown: &CancellationToken,
        command_id: Option<uuid::Uuid>,
    ) -> Patience {
        let lane = self
            .busy
            .entry(local_id.to_owned())
            .or_insert_with(|| Lane { stop: shutdown.child_token(), ..Lane::default() });
        Patience {
            local_id: local_id.to_owned(),
            stop: lane.stop.clone(),
            lanes: self.done_tx.clone(),
            command_id,
        }
    }

    pub(super) fn is_waiting(&self, local_id: &str) -> bool {
        self.busy.get(local_id).is_some_and(|lane| lane.waiting)
    }

    /// Puts a command behind the message that waits.
    pub(super) fn queue(&mut self, local_id: &str, cmd: AdapterCommand) {
        if let Some(lane) = self.busy.get_mut(local_id) {
            lane.queue.push_back(cmd);
        }
    }

    fn hold(&mut self, cmd: AdapterCommand) -> Option<AdapterCommand> {
        let Some(lane) = ordered_session(&cmd).and_then(|id| self.busy.get_mut(id)) else {
            return Some(cmd);
        };
        match &cmd {
            AdapterCommand::PermissionResponse { .. } if lane.waiting => return Some(cmd),
            cmd if ends_session(cmd) => lane.stop.cancel(),
            _ => {}
        }
        lane.queue.push_back(cmd);
        None
    }
}

const fn ends_session(cmd: &AdapterCommand) -> bool {
    matches!(cmd, AdapterCommand::Kill { .. } | AdapterCommand::Remove { .. })
}

/// Commands that act on one session's worker and must not overtake each
/// other. Interrupt is left out on purpose: Stop never waits for a reply.
fn ordered_session(cmd: &AdapterCommand) -> Option<&str> {
    match cmd {
        AdapterCommand::Reply { local_id, .. }
        | AdapterCommand::SendMessage { local_id, .. }
        | AdapterCommand::Remove { local_id, .. }
        | AdapterCommand::Kill { local_id, .. }
        | AdapterCommand::Resume { local_id, .. }
        | AdapterCommand::PermissionResponse { local_id, .. }
        | AdapterCommand::Rename { local_id, .. }
        | AdapterCommand::SetModel { local_id, .. }
        | AdapterCommand::Purge { local_id, .. } => Some(local_id),
        _ => None,
    }
}

/// Frees the lane on drop, so a panicking op cannot wedge its session.
struct LaneTicket {
    local_id: String,
    undelivered: Vec<PeerTurn>,
    again: Option<AdapterCommand>,
    done: mpsc::UnboundedSender<LaneDone>,
}

impl Drop for LaneTicket {
    fn drop(&mut self) {
        let _ = self.done.send(LaneDone {
            local_id: std::mem::take(&mut self.local_id),
            undelivered: std::mem::take(&mut self.undelivered),
            again: self.again.take(),
            waiting: None,
        });
    }
}

impl Driver {
    pub(super) async fn route_command(
        &mut self,
        events: &mpsc::Sender<AdapterEvent>,
        cmd: AdapterCommand,
    ) {
        let Some(cmd) = self.answer_past_waiting(cmd) else { return };
        if let Some(cmd) = self.lanes.hold(cmd) {
            crate::adapter_runtime::dispatch_command(self, events, cmd).await;
        }
    }

    /// The caller answers `Handled::Deferred`: this reports `command_id`.
    pub(super) fn run_in_lane<F>(&mut self, local_id: &str, command_id: Option<uuid::Uuid>, op: F)
    where
        F: Future<Output = LaneOutcome> + Send + 'static,
    {
        let lane = self.lanes.busy.entry(local_id.to_owned()).or_default();
        lane.running += 1;
        if !lane.waiting {
            lane.busy.get_or_insert_with(crate::selfupdate::BusyTurn::hold);
        }
        let mut ticket = LaneTicket {
            local_id: local_id.to_owned(),
            undelivered: Vec::new(),
            again: None,
            done: self.lanes.done_tx.clone(),
        };
        let events = self.events.clone();
        tokio::spawn(
            async move {
                let LaneOutcome { result, undelivered, again } = op.await;
                if let Err(err) = &result {
                    tracing::warn!(local_id = %ticket.local_id, %err, "command dispatch failed");
                }
                ticket.undelivered = undelivered;
                let final_word = again.is_none();
                ticket.again = again;
                if final_word && !matches!(&result, Err(err) if err.is::<CalledOff>()) {
                    Self::report_command(&events, command_id, result).await;
                }
                drop(ticket);
            }
            .instrument(tracing::Span::current()),
        );
    }

    /// How long the messages of the daemon before wait for the list of sessions.
    pub(super) const LEFT_WAITS: std::time::Duration = std::time::Duration::from_mins(1);

    /// This daemon stops. What it has not begun to type is left to the next one, in its order.
    pub(super) async fn leave_waiting(&mut self) {
        const ENDS_WITHIN: std::time::Duration = std::time::Duration::from_secs(1);
        // A session that is being ended gets nothing any more.
        let lanes =
            self.lanes.busy.values_mut().filter(|lane| !lane.queue.iter().any(ends_session));
        let queued = lanes.flat_map(|lane| lane.queue.drain(..));
        let unread = std::iter::from_fn(|| self.commands.try_recv().ok());
        let mut not_kept = Vec::new();
        for cmd in queued.chain(unread) {
            if matches!(cmd, AdapterCommand::Reply { .. } | AdapterCommand::SendMessage { .. }) {
                not_kept.extend(self.waiting_replies.keep(cmd, false));
            }
        }
        for result in not_kept {
            let _ = self.events.send(result).await;
        }
        // The ones that wait themselves hear of the end, and put theirs before these.
        let mut waiting = self.lanes.busy.values().filter(|lane| lane.waiting).count();
        let ended = async {
            while waiting > 0 {
                match self.lanes.done_rx.recv().await {
                    Some(LaneDone { waiting: None, .. }) => waiting -= 1,
                    Some(_) => {}
                    None => break,
                }
            }
        };
        if tokio::time::timeout(ENDS_WITHIN, ended).await.is_err() {
            tracing::warn!("a waiting message did not end with the daemon");
        }
    }

    /// The list of sessions tells most about where a message goes, but new messages
    /// line up behind the left ones: a list that keeps failing must not hold them all.
    pub(super) async fn after_poll(&mut self, events: &mpsc::Sender<AdapterEvent>, listed: bool) {
        if listed || std::time::Instant::now() >= self.left_until {
            self.deliver_left(events).await;
        }
    }

    /// Delivers what the daemon before had not begun to type.
    pub(super) async fn deliver_left(&mut self, events: &mpsc::Sender<AdapterEvent>) {
        for cmd in self.waiting_replies.take() {
            tracing::info!(command_id = ?cmd.command_id(), "a message waited since the daemon before");
            crate::user_redact::note_command(&cmd);
            self.route_command(events, cmd).await;
        }
    }

    pub(super) async fn finish_lane(
        &mut self,
        events: &mpsc::Sender<AdapterEvent>,
        done: LaneDone,
    ) {
        let LaneDone { local_id, undelivered, again, waiting } = done;
        match waiting {
            Some(true) => return self.release_answers(events, &local_id).await,
            Some(false) => {
                if let Some(lane) = self.lanes.busy.get_mut(&local_id) {
                    lane.set_waiting(false);
                }
                return;
            }
            None => {}
        }
        if !undelivered.is_empty() {
            self.deferred_peer.settled(&local_id);
            self.deferred_peer.put_back(&local_id, undelivered);
        }
        if let Some(lane) = self.lanes.busy.get_mut(&local_id) {
            lane.queue.extend(again);
            lane.running = lane.running.saturating_sub(1);
            if lane.running > 0 {
                return;
            }
        }
        // A daemon that stops calls its lanes off: the next one goes on.
        if !self.shutdown.is_cancelled() {
            self.deferred_peer.settled(&local_id);
        }
        let mut queued = self.lanes.busy.remove(&local_id).unwrap_or_default().queue;
        // What was said before the session was ended is not typed into it any more. Reported as
        // nothing, like the message that was called off.
        if let Some(end) = queued.iter().rposition(ends_session) {
            let said = |cmd: &AdapterCommand| {
                matches!(cmd, AdapterCommand::Reply { .. } | AdapterCommand::SendMessage { .. })
            };
            let mut at = 0..;
            queued.retain(|cmd| at.next().is_some_and(|i| i > end) || !said(cmd));
        }
        while let Some(cmd) = queued.pop_front() {
            if let Some(lane) = self.lanes.busy.get_mut(&local_id) {
                lane.queue.push_back(cmd);
                lane.queue.extend(queued);
                // A removal in there has to call this one off too.
                if lane.queue.iter().any(ends_session) {
                    lane.stop.cancel();
                }
                return;
            }
            crate::adapter_runtime::dispatch_command(self, events, cmd).await;
        }
    }

    /// The op of this lane waits: the permission answers behind it go ahead.
    async fn release_answers(&mut self, events: &mpsc::Sender<AdapterEvent>, local_id: &str) {
        let Some(lane) = self.lanes.busy.get_mut(local_id) else { return };
        lane.set_waiting(true);
        for cmd in std::mem::take(&mut lane.queue) {
            self.route_command(events, cmd).await;
        }
    }

    /// The answer to an open question goes to its form at once when a message waits in the lane.
    /// Words that are no option only close the form: they are typed behind that message.
    fn answer_past_waiting(&mut self, cmd: AdapterCommand) -> Option<AdapterCommand> {
        let AdapterCommand::Reply { local_id, text, ask_picks, command_id, .. } = &cmd else {
            return Some(cmd);
        };
        if !self.lanes.is_waiting(local_id) || crate::adapters::is_peer_envelope(text) {
            return Some(cmd);
        }
        let asked = self.pending_asks.lock().ok().and_then(|mut m| m.remove(local_id));
        let Some(form) = self.open_form(local_id, asked, ask_picks.as_deref()) else {
            return Some(cmd);
        };
        let (local_id, command_id) = (local_id.clone(), *command_id);
        let picked = form.picked();
        if picked {
            self.run_in_lane(&local_id, command_id, async move {
                let answered = form.answer().await;
                let again = matches!(answered, Ok(false)).then_some(cmd);
                LaneOutcome { again, ..answered.map(drop).into() }
            });
        } else {
            self.run_in_lane(&local_id, None, async move { form.answer().await.map(drop).into() });
            self.lanes.queue(&local_id, cmd);
        }
        None
    }
}

/// Whether a turn certainly did not reach the worker: a form or a menu was up before a key of it
/// was typed, or the worker ended with it in the input line. It can be delivered again.
fn undelivered(err: &anyhow::Error) -> bool {
    let menu = err.downcast_ref::<super::socket::QuestionOpen>();
    err.is::<super::reply::AskOpened>()
        || err.is::<super::reply::NotBack>()
        || err.is::<super::reply::NotTaken>()
        || menu == Some(&super::socket::QuestionOpen::BeforeTyping)
}

/// Turns that did not reach the worker come back as `undelivered`. One that
/// failed after typing began is not tried again: it may have landed.
pub(super) async fn deliver_in_order(jobs: Vec<(super::reply::ReplyJob, PeerTurn)>) -> LaneOutcome {
    let mut jobs = jobs.into_iter();
    while let Some((job, turn)) = jobs.next() {
        match Box::pin(job.deliver()).await {
            Ok(()) => {}
            Err(err) if err.is::<CalledOff>() => {
                return LaneOutcome { result: Err(err), undelivered: Vec::new(), again: None };
            }
            Err(err) if undelivered(&err) => {
                let undelivered = std::iter::once(turn).chain(jobs.map(|(_, t)| t)).collect();
                return LaneOutcome { result: Ok(()), undelivered, again: None };
            }
            Err(err) => {
                tracing::warn!(%err, "peer turn not delivered");
                let retry = if err.is::<super::reply::WorkerDown>() {
                    turn.clone().failed(std::time::Instant::now())
                } else {
                    None
                };
                if let Some(turn) = retry {
                    let undelivered = std::iter::once(turn).chain(jobs.map(|(_, t)| t)).collect();
                    return LaneOutcome { result: Ok(()), undelivered, again: None };
                }
                job.report_lost(&turn, &err).await;
            }
        }
    }
    Ok(()).into()
}
