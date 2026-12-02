//! `/api/v1/activity` — inbox, dispatches, events and notifications in one log.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

use super::FailedDispatch;
use super::events::EventRecord;
use super::notifications::Notification;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Inbox,
    Dispatch,
    Event,
    Notification,
}

impl ActivityKind {
    pub const ALL: [Self; 4] = [Self::Inbox, Self::Dispatch, Self::Event, Self::Notification];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Dispatch => "dispatch",
            Self::Event => "event",
            Self::Notification => "notification",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Failed,
    Pending,
    Ok,
    Cancelled,
}

impl ActivityState {
    pub const ALL: [Self; 4] = [Self::Failed, Self::Pending, Self::Ok, Self::Cancelled];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Pending => "pending",
            Self::Ok => "ok",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }
}

/// One log row; exactly the field named by `kind` is set.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ActivityItem {
    pub kind: ActivityKind,
    pub state: ActivityState,
    pub at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<FailedDispatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<Notification>,
}

/// Pass `next` back as `cursor` for the following page; `null` on the last.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ActivityPage {
    pub items: Vec<ActivityItem>,
    pub next: Option<String>,
}
