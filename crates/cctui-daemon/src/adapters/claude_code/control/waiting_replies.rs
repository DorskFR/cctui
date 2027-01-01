//! Messages a stopping daemon had not begun to type, for the next one to deliver.
//!
//! They wait for an open prompt or a worker that restarts, for hours if need be, or stand behind
//! one that does. Whoever sent them may be gone, and the server restarts at every release as well.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use cctui_proto::adapter::{AdapterCommand, AdapterEvent};

#[derive(Debug, Default)]
pub(super) struct WaitingReplies {
    store: Option<PathBuf>,
    /// Those of the daemon before, until they are taken.
    left: Mutex<Vec<AdapterCommand>>,
    /// Those this daemon leaves, in their order.
    leaves: Mutex<Vec<AdapterCommand>>,
}

impl WaitingReplies {
    /// The replies found in `store` are this daemon's from now on: its server gets their result, and
    /// not that they were cut short, when it sends one again.
    pub(super) fn open(store: Option<PathBuf>) -> Self {
        let left: Vec<AdapterCommand> =
            store.as_deref().map(crate::jsonfile::load).unwrap_or_default();
        for id in left.iter().filter_map(AdapterCommand::command_id) {
            crate::replyledger::take_over(id);
        }
        Self { store, left: Mutex::new(left), leaves: Mutex::default() }
    }

    /// Those the daemon before left, once.
    pub(super) fn take(&self) -> Vec<AdapterCommand> {
        let left = std::mem::take(&mut *self.left.lock().unwrap_or_else(PoisonError::into_inner));
        if !left.is_empty()
            && let Some(store) = &self.store
        {
            let _ = std::fs::remove_file(store);
        }
        left
    }

    /// `cmd` again, unless it is a message and older ones of the daemon before are still to be
    /// delivered: then it goes with them, behind them. An answer of a prompt's card never waits.
    #[must_use]
    pub(super) fn behind(&self, cmd: AdapterCommand) -> Option<AdapterCommand> {
        let is_message = match &cmd {
            AdapterCommand::Reply { ask_picks, prompt_id, .. } => {
                ask_picks.is_none() && prompt_id.is_none()
            }
            AdapterCommand::SendMessage { .. } => true,
            _ => false,
        };
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if !is_message || left.is_empty() {
            return Some(cmd);
        }
        left.push(cmd);
        drop(left);
        // This daemon may stop before it has delivered them.
        self.save(&self.leaves.lock().unwrap_or_else(PoisonError::into_inner));
        None
    }

    /// `first`: it waited for its session, and the others stand behind it.
    ///
    /// The result to report instead when it is the answer of a prompt's card: the next daemon doesn't
    /// know which prompt is open, and the answer could land on another one.
    #[must_use]
    pub(super) fn keep(&self, reply: AdapterCommand, first: bool) -> Option<AdapterEvent> {
        if let AdapterCommand::Reply { ask_picks, prompt_id, command_id, .. } = &reply
            && (ask_picks.is_some() || prompt_id.is_some())
        {
            let error = Some(crate::replyledger::CUT_SHORT.to_owned());
            return command_id.map(|command_id| AdapterEvent::CommandResult {
                command_id,
                ok: false,
                error,
            });
        }
        self.write(reply, first);
        None
    }

    fn write(&self, reply: AdapterCommand, first: bool) {
        if self.store.is_none() {
            return;
        }
        let mut leaves = self.leaves.lock().unwrap_or_else(PoisonError::into_inner);
        let at = if first { 0 } else { leaves.len() };
        leaves.insert(at, reply);
        // Written before the next one is added, so that none is written over.
        self.save(&leaves);
        drop(leaves);
    }

    fn save(&self, leaves: &[AdapterCommand]) {
        let Some(store) = &self.store else { return };
        // Not taken yet: this daemon stops as soon as it started.
        let mut all = self.left.lock().unwrap_or_else(PoisonError::into_inner).clone();
        all.extend(leaves.iter().cloned());
        let all: Vec<_> = all.into_iter().map(without_env).collect();
        let written = serde_json::to_vec(&all)
            .map_err(std::io::Error::other)
            .and_then(|json| cctui_proto::util::write_private(store, &json));
        if let Err(err) = written {
            tracing::warn!(%err, path = %store.display(), "waiting messages not kept on disk");
        }
    }
}

/// It holds the session's token, and the next daemon gets its own.
fn without_env(mut reply: AdapterCommand) -> AdapterCommand {
    if let AdapterCommand::Reply { env, .. } = &mut reply {
        env.clear();
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(text: &str) -> AdapterCommand {
        serde_json::from_value(serde_json::json!({ "kind": "reply", "local_id": "s",
            "text": text, "command_id": uuid::Uuid::new_v4(), "env": { "TOKEN": "secret" } }))
        .unwrap()
    }

    #[test]
    fn a_new_message_goes_behind_those_the_daemon_before_left() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("waiting-replies.json");
        let (old, new, later) = (reply("old"), reply("new"), reply("later"));
        std::fs::write(&store, serde_json::to_vec(&[without_env(old.clone())]).unwrap()).unwrap();
        let waiting = WaitingReplies::open(Some(store.clone()));

        let mut picked = reply("1");
        if let AdapterCommand::Reply { ask_picks, .. } = &mut picked {
            *ask_picks = Some(vec![vec![0]]);
        }
        assert!(waiting.behind(picked).is_some(), "the answer of a card does not wait");
        assert!(waiting.behind(new.clone()).is_none());
        let kept = std::fs::read_to_string(&store).unwrap();
        assert!(kept.contains("old") && kept.contains("new"), "{kept}");
        assert!(!kept.contains("secret"), "no token on disk");

        let ids = |all: &[AdapterCommand]| {
            all.iter().filter_map(AdapterCommand::command_id).collect::<Vec<_>>()
        };
        assert_eq!(ids(&waiting.take()), ids(&[old, new]));
        assert!(waiting.behind(later).is_some(), "nothing is in front of it any more");
    }
}
