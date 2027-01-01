//! Questions an agent asked before its session was announced.
//!
//! The server keeps an open question only for a session it knows. A hook can be faster than the
//! poll that finds the session, so such a question goes up once more behind the announcement.

use std::collections::{HashMap, HashSet};

use cctui_proto::adapter::AdapterEvent;

#[derive(Debug, Default)]
pub struct EarlyPrompts {
    announced: HashSet<String>,
    open: HashMap<String, Vec<AdapterEvent>>,
}

/// The kind and request of a question; at most one ask and one plan is open per session.
fn key(event: &AdapterEvent) -> Option<(&'static str, &str)> {
    match event {
        AdapterEvent::PermissionRequest { request_id, .. }
        | AdapterEvent::PermissionResolved { request_id, .. } => Some(("permission", request_id)),
        AdapterEvent::AskQuestion { .. } | AdapterEvent::AskResolved { .. } => Some(("ask", "")),
        AdapterEvent::PlanRequest { .. } | AdapterEvent::PlanResolved { .. } => Some(("plan", "")),
        _ => None,
    }
}

impl EarlyPrompts {
    /// Note `event`, which is on its way up, and return what has to follow it.
    pub fn observe(&mut self, event: &AdapterEvent) -> Vec<AdapterEvent> {
        match event {
            AdapterEvent::SessionStarted { local_id, .. } => {
                self.announced.insert(local_id.clone());
                return self.open.remove(local_id).unwrap_or_default();
            }
            AdapterEvent::SessionEnded { local_id, .. } => {
                self.announced.remove(local_id);
                self.open.remove(local_id);
            }
            AdapterEvent::PermissionRequest { local_id, .. }
            | AdapterEvent::AskQuestion { local_id, .. }
            | AdapterEvent::PlanRequest { local_id, .. } => {
                if !self.announced.contains(local_id) {
                    let open = self.open.entry(local_id.clone()).or_default();
                    open.retain(|known| key(known) != key(event));
                    open.push(event.clone());
                }
            }
            AdapterEvent::PermissionResolved { local_id, .. }
            | AdapterEvent::AskResolved { local_id }
            | AdapterEvent::PlanResolved { local_id } => {
                if let Some(open) = self.open.get_mut(local_id) {
                    open.retain(|known| key(known) != key(event));
                    if open.is_empty() {
                        self.open.remove(local_id);
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cctui_proto::adapter::{EndReason, SessionMeta};
    use serde_json::json;

    fn started(id: &str) -> AdapterEvent {
        AdapterEvent::SessionStarted { local_id: id.into(), meta: SessionMeta::default() }
    }

    fn asks(id: &str, request: &str) -> AdapterEvent {
        AdapterEvent::PermissionRequest {
            local_id: id.into(),
            request_id: request.into(),
            tool: "Bash".into(),
            input: json!({ "command": "ls" }),
            options: vec![],
        }
    }

    fn requests(events: &[AdapterEvent]) -> Vec<&str> {
        events.iter().map(|e| key(e).unwrap().1).collect()
    }

    #[test]
    fn a_question_before_the_announcement_follows_it_once() {
        let mut early = EarlyPrompts::default();
        for event in [asks("a", "1"), asks("a", "2"), asks("b", "3")] {
            assert!(early.observe(&event).is_empty());
        }
        assert_eq!(requests(&early.observe(&started("a"))), ["1", "2"]);
        assert!(early.observe(&started("a")).is_empty(), "announced again");
        assert_eq!(requests(&early.observe(&started("b"))), ["3"]);
    }

    #[test]
    fn a_question_after_it_an_answered_one_and_one_of_an_ended_session_are_not_repeated() {
        let mut early = EarlyPrompts::default();
        early.observe(&started("a"));
        early.observe(&asks("a", "1"));
        assert!(early.observe(&started("a")).is_empty());
        early.observe(&asks("b", "2"));
        early.observe(&AdapterEvent::PermissionResolved {
            local_id: "b".into(),
            request_id: "2".into(),
        });
        assert!(early.observe(&started("b")).is_empty());
        early.observe(&asks("c", "3"));
        early.observe(&AdapterEvent::SessionEnded {
            local_id: "c".into(),
            reason: EndReason::Completed,
        });
        assert!(early.observe(&started("c")).is_empty());
        assert!(early.open.is_empty());
    }

    #[test]
    fn asks_and_plans_count_too_the_newest_of_each() {
        let mut early = EarlyPrompts::default();
        let ask = |question: &str| AdapterEvent::AskQuestion {
            local_id: "a".into(),
            question: question.into(),
            questions: None,
            preamble: None,
            prompt_id: None,
        };
        early.observe(&ask("old"));
        early.observe(&ask("new"));
        early.observe(&AdapterEvent::PlanRequest {
            local_id: "a".into(),
            plan: "p".into(),
            preamble: None,
            prompt_id: None,
        });
        let again = early.observe(&started("a"));
        assert_eq!(again.len(), 2);
        assert!(
            matches!(&again[0], AdapterEvent::AskQuestion { question, .. } if question == "new")
        );
        early.observe(&AdapterEvent::AskResolved { local_id: "a".into() });
        assert!(early.observe(&started("a")).is_empty());
    }
}
