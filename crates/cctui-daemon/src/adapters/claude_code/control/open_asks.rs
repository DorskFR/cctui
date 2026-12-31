//! Questions that wait for an answer, told to the server where it may have missed them.
//!
//! A question goes up once. A connection that dies unnoticed takes it along, and so does the answer
//! on its way down, while the hook goes on waiting.

use std::time::{Duration, Instant};

use cctui_proto::adapter::AdapterEvent;

use super::Driver;

/// How long after a connect, or the start of a session, its hooks have asked again: one whose
/// daemon went away does so twice a second.
pub(super) const SETTLES: Duration = Duration::from_secs(10);

impl Driver {
    /// Hands the answer to the hook that waits for it. One that asked before anybody knew whose
    /// its conversation is goes by the request alone; another session's never does.
    pub(super) fn answer_hook(&self, local_id: &str, request_id: &str, allow: bool) -> bool {
        let hook = self.pending_perm_hooks.lock().ok().and_then(|mut hooks| {
            let exact = (local_id.to_owned(), request_id.to_owned());
            let key = if hooks.contains_key(&exact) {
                exact
            } else {
                let ours = |id: &str| self.known_session(id).is_none_or(|known| known == local_id);
                hooks.keys().find(|(of, id)| id == request_id && ours(of)).cloned()?
            };
            hooks.remove(&key)
        });
        let Some(hook) = hook else { return false };
        let sent = hook.send(allow).is_ok();
        tracing::info!(%local_id, %request_id, allow, sent, "answered permission prompt via its hook");
        sent
    }

    /// Every open question once more. The server knows them by their ids.
    pub(super) async fn repeat_asks(&mut self) {
        self.repeat_hook_asks(None).await;
        for perm in self.pending_perms.values().filter(|p| p.answered.is_none()) {
            self.emit(perm.asked.clone()).await;
        }
        let due = Instant::now() + SETTLES;
        self.open_asks_due.extend(self.roster.iter().map(|short| (short.clone(), due)));
    }

    /// The questions hooks hold, or those of the conversation `of`, each under the session it
    /// belongs to. One of a conversation not known yet waits for that.
    pub(super) async fn repeat_hook_asks(&self, of: Option<&str>) {
        let held: Vec<super::super::PermHookKey> = {
            let Ok(hooks) = self.pending_perm_hooks.lock() else { return };
            hooks.keys().filter(|(id, _)| of.is_none_or(|of| of == id)).cloned().collect()
        };
        for key in held {
            let Some(local_id) = self.known_session(&key.0) else { continue };
            if of.is_some() && local_id == key.0 {
                // It went up under its session the first time.
                continue;
            }
            // Sent under the lock, or it could go up behind its own end.
            let Ok(permit) = self.events.reserve().await else { return };
            let Ok(mut hooks) = self.pending_perm_hooks.lock() else { return };
            let Some(hook) = hooks.remove(&key) else { continue };
            permit.send(AdapterEvent::PermissionRequest {
                local_id: local_id.clone(),
                request_id: key.1.clone(),
                tool: hook.asked.tool.clone(),
                input: hook.asked.input.clone(),
                options: Vec::new(),
            });
            hooks.insert((local_id, key.1), hook);
        }
    }

    fn known_session(&self, id: &str) -> Option<String> {
        let map = self.session_to_local.lock().ok()?;
        map.get(id).or_else(|| map.values().find(|local_id| *local_id == id)).cloned()
    }

    /// Says which hooks still wait, for each session where that is due: the server closes the cards
    /// of all others.
    pub(super) async fn tell_open_asks(&mut self) {
        let now = Instant::now();
        let due: Vec<String> =
            self.open_asks_due.extract_if(|_, at| *at <= now).map(|(short, _)| short).collect();
        for short in due {
            if !self.roster.contains(&short) || self.dead_shorts.contains(&short) {
                continue;
            }
            let Some(local_id) = self.transcript_locations.get(&short).map(|l| l.local_id.clone())
            else {
                continue;
            };
            let Ok(permit) = self.events.reserve().await else { return };
            let Ok(hooks) = self.pending_perm_hooks.lock() else { return };
            // Of every session: one may have asked under a conversation not known yet.
            let request_ids = hooks.keys().map(|(_, id)| id.clone()).collect();
            permit.send(AdapterEvent::HookAsks { local_id, request_ids });
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::{mpsc, oneshot};

    use super::super::super::{Asked, ParkedHook};
    use super::super::test_support::*;
    use super::*;
    use crate::adapter_runtime::SessionDriver as _;

    const LOCAL: &str = "abcd1234-uuid";

    fn park(d: &Driver, conversation: &str, id: &str) -> oneshot::Receiver<bool> {
        let (decision, answer) = oneshot::channel();
        let asked = Asked::new("Bash", &json!({ "command": "ls" }));
        let hook = ParkedHook { decision, asked, dialog: false };
        d.pending_perm_hooks.lock().unwrap().insert((conversation.into(), id.into()), hook);
        answer
    }

    fn asked(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<(String, String)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AdapterEvent::PermissionRequest { local_id, request_id, .. } => {
                    Some((local_id, request_id))
                }
                _ => None,
            })
            .collect()
    }

    fn one(local_id: &str, request_id: &str) -> Vec<(String, String)> {
        vec![(local_id.to_owned(), request_id.to_owned())]
    }

    #[tokio::test]
    async fn a_question_asked_right_after_clear_goes_up_again_under_its_session() {
        let (mut d, mut rx) = driver();
        d.apply_snapshot(vec![snap("abcd1234", "working", None)]).await;
        let mut answer = park(&d, "after-clear", "h1");
        asked(&mut rx);
        let mut job = snap("abcd1234", "working", None);
        job.session_id = Some("after-clear".into());
        d.apply_snapshot(vec![job.clone()]).await;
        assert_eq!(asked(&mut rx), one(LOCAL, "h1"));
        d.apply_snapshot(vec![job]).await;
        assert!(asked(&mut rx).is_empty(), "once");
        // Claude's own daemon is not there, and nothing needs it.
        d.permission_response(LOCAL.into(), "h1".into(), true).await.unwrap();
        assert_eq!(answer.try_recv(), Ok(true));
    }

    #[tokio::test]
    async fn an_answer_reaches_a_hook_whose_conversation_is_not_known_yet() {
        let (mut d, _rx) = driver();
        let mut answer = park(&d, "after-clear", "h1");
        d.permission_response(LOCAL.into(), "h1".into(), false).await.unwrap();
        assert_eq!(answer.try_recv(), Ok(false));
    }

    #[tokio::test]
    async fn an_answer_never_reaches_the_hook_of_another_session() {
        let (mut d, _rx) = driver();
        let jobs = ["abcd1234", "beef5678"].map(|short| snap(short, "working", None));
        d.apply_snapshot(jobs.to_vec()).await;
        let mut theirs = park(&d, "beef5678-uuid", "h1");
        assert!(!d.answer_hook(LOCAL, "h1", true));
        assert_eq!(theirs.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        let mut ours = park(&d, LOCAL, "h1");
        assert!(d.answer_hook(LOCAL, "h1", true));
        assert_eq!(ours.try_recv(), Ok(true));
        assert_eq!(theirs.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    }

    #[tokio::test]
    async fn a_connect_repeats_what_is_open_and_nothing_else() {
        let (mut d, mut rx) = driver();
        let mut job = snap("abcd1234", "working", None);
        job.tempo = Some("blocked".into());
        job.needs = Some("approve Bash: ls".into());
        d.apply_snapshot(vec![job]).await;
        let screen = asked(&mut rx);
        assert_eq!(screen.len(), 1);
        let _answer = park(&d, LOCAL, "h1");
        let _stranger = park(&d, "nobody", "h2");
        d.reannounce_live().await;
        assert_eq!(asked(&mut rx), [one(LOCAL, "h1"), screen].concat());

        d.pending_perm_hooks.lock().unwrap().clear();
        d.note_answered("abcd1234", true);
        d.reannounce_live().await;
        assert!(asked(&mut rx).is_empty());
    }

    fn told(rx: &mut mpsc::Receiver<AdapterEvent>) -> Vec<(String, Vec<String>)> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|event| match event {
                AdapterEvent::HookAsks { local_id, request_ids } => Some((local_id, request_ids)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn the_open_questions_are_named_once_after_a_connect() {
        let (mut d, mut rx) = driver();
        let job = || vec![snap("abcd1234", "working", None)];
        let _answer = park(&d, LOCAL, "h1");
        d.apply_snapshot(job()).await;
        assert!(told(&mut rx).is_empty(), "its hooks may still ask again");
        d.open_asks_due.values_mut().for_each(|at| *at -= SETTLES);
        d.apply_snapshot(job()).await;
        let open = [(LOCAL.to_owned(), vec!["h1".to_owned()])];
        assert_eq!(told(&mut rx), open);
        d.apply_snapshot(job()).await;
        assert!(told(&mut rx).is_empty());
        d.reannounce_live().await;
        d.open_asks_due.values_mut().for_each(|at| *at -= SETTLES);
        d.apply_snapshot(job()).await;
        assert_eq!(told(&mut rx), open);
    }
}
