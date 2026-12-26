//! Dispatched worker jobs that were lost, and those waiting for room on a
//! node.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

use super::RerunBlocker;

/// What a node has too little of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NodeRoom {
    Memory,
    Cpu,
    Disk,
}

impl NodeRoom {
    const ALL: [Self; 3] = [Self::Memory, Self::Cpu, Self::Disk];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Cpu => "cpu",
            Self::Disk => "disk",
        }
    }

    fn parse_list(list: &str) -> Option<Vec<Self>> {
        list.split(", ").map(|n| Self::ALL.into_iter().find(|r| r.as_str() == n)).collect()
    }

    fn list(rooms: &[Self]) -> String {
        rooms.iter().map(|r| r.as_str()).collect::<Vec<_>>().join(", ")
    }
}

/// A worker that waits for room, as the text a dispatcher sends beside a
/// `queued` state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomWait {
    pub rooms: Vec<NodeRoom>,
    pub since: DateTime<Utc>,
}

const WAITING: &str = "waiting for ";
const SINCE: &str = " since ";

impl fmt::Display for RoomWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let since = self.since.to_rfc3339_opts(SecondsFormat::Secs, true);
        write!(f, "{WAITING}{}{SINCE}{since}", NodeRoom::list(&self.rooms))
    }
}

impl FromStr for RoomWait {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (rooms, since) =
            text.strip_prefix(WAITING).and_then(|rest| rest.split_once(SINCE)).ok_or(())?;
        Ok(Self {
            rooms: NodeRoom::parse_list(rooms).ok_or(())?,
            since: DateTime::parse_from_rfc3339(since).map_err(drop)?.with_timezone(&Utc),
        })
    }
}

/// A worker that waited too long for room, as a dispatcher's failure reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoRoom {
    pub rooms: Vec<NodeRoom>,
    pub minutes: i64,
}

const NO_ROOM: &str = "no room for ";

impl NoRoom {
    #[must_use]
    pub fn names(reason: &str) -> bool {
        reason.starts_with(NO_ROOM)
    }
}

impl fmt::Display for NoRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{NO_ROOM}{} in {} minutes", NodeRoom::list(&self.rooms), self.minutes)
    }
}

impl FromStr for NoRoom {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (rooms, minutes) = text
            .strip_prefix(NO_ROOM)
            .and_then(|rest| rest.strip_suffix(" minutes"))
            .and_then(|rest| rest.split_once(" in "))
            .ok_or(())?;
        Ok(Self {
            rooms: NodeRoom::parse_list(rooms).ok_or(())?,
            minutes: minutes.parse().map_err(drop)?,
        })
    }
}

/// What ended a lost worker job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkerJobEnd {
    OutOfMemory,
    /// The cluster took the pod off its node.
    Evicted,
    /// A signal ended it that nobody at cctui sent.
    Killed,
    OutOfTime,
    Crashed,
    NeverStarted,
    /// It waited for hours and no node had room.
    NoRoom,
}

/// What cctui saw the job do outside its own session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WorkerJobProgress {
    pub pushed: bool,
    pub posted: bool,
    /// `false`: the session's log holds no tool call to tell it from.
    pub known: bool,
}

/// A worker job that ended without doing its work: one per job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct LostWorkerJob {
    pub session_id: String,
    /// Whether `session_id` has a session to open.
    pub has_session: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub end: WorkerJobEnd,
    /// The dispatcher's own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub dispatched_at: DateTime<Utc>,
    /// How long it ran, or waited for room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub after_secs: Option<i64>,
    /// What it found no room for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rooms: Vec<NodeRoom>,
    pub progress: WorkerJobProgress,
    /// `None` when it can be run again from here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun_blocked: Option<RerunBlocker>,
}

/// A worker job no node has room for yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WaitingWorkerJob {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub rooms: Vec<NodeRoom>,
    pub since: DateTime<Utc>,
}

/// `GET /api/v1/dispatch-records/worker-jobs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct WorkerJobs {
    pub needs_you: Vec<LostWorkerJob>,
    pub waiting: Vec<WaitingWorkerJob>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_and_its_end_round_trip_their_wire_text() {
        let wait = RoomWait {
            rooms: vec![NodeRoom::Memory, NodeRoom::Disk],
            since: "2026-12-26T10:00:00Z".parse().unwrap(),
        };
        assert_eq!(wait.to_string(), "waiting for memory, disk since 2026-12-26T10:00:00Z");
        assert_eq!(wait.to_string().parse(), Ok(wait));
        let over = NoRoom { rooms: vec![NodeRoom::Cpu], minutes: 240 };
        assert_eq!(over.to_string(), "no room for cpu in 240 minutes");
        assert_eq!(over.to_string().parse(), Ok(over));
        for other in ["", "waiting for gold since 2026-12-26T10:00:00Z", "pod pending for 300s"] {
            assert_eq!(other.parse::<RoomWait>(), Err(()), "{other}");
            assert_eq!(other.parse::<NoRoom>(), Err(()), "{other}");
        }
    }
}
