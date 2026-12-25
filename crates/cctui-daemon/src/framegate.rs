//! Refuses server frames whose features the server announced off, and holds
//! feature-owned frames that arrive before the announcement.

use std::collections::VecDeque;
use std::time::Duration;

use cctui_proto::features::FeatureSet;
use cctui_proto::ws::{DaemonFrameDown, DaemonFrameUp, ReadFileErrorKind};
use tokio::time::Instant;

/// How long after connect a feature-owned frame waits for the `Features`
/// frame. A server that sends none is served as every feature on after it.
pub const ANNOUNCE_GRACE: Duration = Duration::from_secs(3);

/// Past this many held frames the hold stops waiting and serves them.
const MAX_HELD: usize = 1024;

#[derive(Debug)]
pub enum Refusal {
    Reply(Box<DaemonFrameUp>),
    /// A failed `CommandResult` for the command's `command_id`.
    Command {
        adapter_id: String,
        command_id: uuid::Uuid,
        error: String,
    },
    Drop,
}

#[must_use]
pub fn served(frame: &DaemonFrameDown, features: FeatureSet) -> bool {
    let owners = frame.features();
    owners.is_empty() || owners.iter().any(|f| features.contains(*f))
}

/// `None` serves the frame.
#[must_use]
pub fn refusal(frame: &DaemonFrameDown, features: FeatureSet) -> Option<Refusal> {
    if served(frame, features) {
        return None;
    }
    let feature = frame.features().first()?;
    let command = match frame {
        DaemonFrameDown::Command { command, .. } => Some(command.kind_name()),
        _ => None,
    };
    tracing::debug!(%feature, ?command, "refusing a frame whose feature is off");
    Some(answer(frame, format!("{feature} is switched off on this server")))
}

fn answer(frame: &DaemonFrameDown, error: String) -> Refusal {
    let reply = match frame {
        DaemonFrameDown::ListDirs { request_id, .. } => DaemonFrameUp::ListDirsResult {
            request_id: *request_id,
            ok: false,
            dirs: Vec::new(),
            error: Some(error),
        },
        DaemonFrameDown::GitInfo { request_id, .. } => DaemonFrameUp::GitInfoResult {
            request_id: *request_id,
            ok: false,
            info: None,
            error: Some(error),
        },
        DaemonFrameDown::ReadFile { request_id, .. } => DaemonFrameUp::ReadFileResult {
            request_id: *request_id,
            ok: false,
            file: None,
            error_kind: Some(ReadFileErrorKind::Denied),
            error: Some(error),
            allowed_folders: Vec::new(),
        },
        DaemonFrameDown::StageFiles { request_id, .. } => DaemonFrameUp::StageFilesResult {
            request_id: *request_id,
            ok: false,
            paths: Vec::new(),
            error: Some(error),
        },
        DaemonFrameDown::PreviewRequest { stream_id, .. } => {
            DaemonFrameUp::PreviewError { stream_id: stream_id.clone(), error }
        }
        DaemonFrameDown::Command { adapter_id, command, .. } => {
            return command.command_id().map_or(Refusal::Drop, |command_id| Refusal::Command {
                adapter_id: adapter_id.clone(),
                command_id,
                error,
            });
        }
        _ => return Refusal::Drop,
    };
    Refusal::Reply(Box::new(reply))
}

/// The frames of one connection until its `Features` frame lands. Once a
/// frame is held every later one is held behind it, so the order survives.
///
/// `Reconcile` never waits: it builds the adapters every other frame needs.
#[derive(Debug)]
pub struct Hold {
    deadline: Instant,
    settled: bool,
    held: VecDeque<DaemonFrameDown>,
}

impl Hold {
    #[must_use]
    pub fn new(connected: Instant) -> Self {
        Self { deadline: connected + ANNOUNCE_GRACE, settled: false, held: VecDeque::new() }
    }

    /// The frames to handle now, in arrival order. A `Features` frame comes
    /// first, so the frames held behind it are judged on the announcement.
    pub fn admit(&mut self, frame: DaemonFrameDown, now: Instant) -> Vec<DaemonFrameDown> {
        if self.settled {
            return vec![frame];
        }
        if matches!(frame, DaemonFrameDown::Features { .. }) {
            self.settled = true;
            return std::iter::once(frame).chain(self.held.drain(..)).collect();
        }
        if now >= self.deadline || self.held.len() >= MAX_HELD {
            let mut frames = self.release();
            frames.push(frame);
            return frames;
        }
        if frame.features().is_empty()
            && (self.held.is_empty() || matches!(frame, DaemonFrameDown::Reconcile { .. }))
        {
            return vec![frame];
        }
        self.held.push_back(frame);
        Vec::new()
    }

    /// Stop waiting for an announcement: the held frames, to serve as every
    /// feature on.
    pub fn release(&mut self) -> Vec<DaemonFrameDown> {
        self.settled = true;
        if !self.held.is_empty() {
            tracing::info!(
                held = self.held.len(),
                "the server announced no features; serving the held frames"
            );
        }
        self.held.drain(..).collect()
    }

    #[must_use]
    pub const fn grace_end(&self) -> Instant {
        self.deadline
    }

    /// When to stop waiting; `None` while nothing is held.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.held.front().map(|_| self.deadline)
    }
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use cctui_proto::ws::DaemonFrameDown;
    use serde_json::{Value, json};

    use super::{ANNOUNCE_GRACE, Hold, refusal};

    fn down(value: Value) -> DaemonFrameDown {
        serde_json::from_value(value).unwrap()
    }

    fn command(command: Value) -> DaemonFrameDown {
        let mut frame = json!({ "type": "command", "adapter_id": "claude-code" });
        frame["command"] = command;
        down(frame)
    }

    fn now() -> tokio::time::Instant {
        tokio::time::Instant::now()
    }

    const fn is_features(frame: &DaemonFrameDown) -> bool {
        matches!(frame, DaemonFrameDown::Features { .. })
    }

    #[test]
    fn a_feature_frame_before_the_announcement_is_held_and_judged_on_it() {
        let start = now();
        let mut hold = Hold::new(start);
        let reconcile = down(json!({ "type": "reconcile", "adapters": [] }));
        assert_eq!(hold.admit(reconcile, start).len(), 1, "a core frame with nothing held passes");
        let pty = command(json!({ "kind": "watch_pty", "local_id": "s", "watch": true }));
        assert!(hold.admit(pty, start).is_empty());
        let kill = command(json!({ "kind": "kill", "local_id": "s" }));
        assert!(hold.admit(kill, start).is_empty(), "a core frame queues behind a held one");
        assert_eq!(hold.deadline(), Some(start + ANNOUNCE_GRACE));
        let released = hold.admit(down(json!({ "type": "features", "off": ["terminal"] })), start);
        assert_eq!(released.len(), 3);
        assert!(is_features(&released[0]), "the announcement is handled first");
        assert!(matches!(&released[1], DaemonFrameDown::Command { command, .. }
            if command.kind_name() == "watch_pty"));
        assert!(matches!(&released[2], DaemonFrameDown::Command { command, .. }
            if command.kind_name() == "kill"));
        let off = crate::serverfeatures::from_off(&["terminal".to_owned()]);
        assert!(refusal(&released[1], off).is_some());
        assert!(hold.deadline().is_none());
    }
}
