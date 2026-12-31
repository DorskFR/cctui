//! Which question or plan each session has open, by an id of the daemon's own.
//!
//! An answer that picks an option can be old when it arrives: tapped without a connection, or
//! kept waiting behind a message. The options are only numbers, so in another form they would
//! choose something nobody read.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use cctui_proto::adapter::AdapterEvent;

/// `None` once the last prompt of the session was answered.
type Open = HashMap<String, Option<String>>;

fn open() -> MutexGuard<'static, Open> {
    static OPEN: LazyLock<Mutex<Open>> = LazyLock::new(Mutex::default);
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Gives a question or plan on its way up its id, and notes it as the open one.
pub fn name(event: &mut AdapterEvent) {
    match event {
        AdapterEvent::AskQuestion { local_id, prompt_id, .. }
        | AdapterEvent::PlanRequest { local_id, prompt_id, .. } => {
            let id = prompt_id.get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
            open().insert(local_id.clone(), Some(id.clone()));
        }
        AdapterEvent::AskResolved { local_id } | AdapterEvent::PlanResolved { local_id } => {
            open().insert(local_id.clone(), None);
        }
        AdapterEvent::SessionEnded { local_id, .. } => {
            open().remove(local_id);
        }
        _ => {}
    }
}

/// Whether `prompt` can still be what `local_id` asks. A daemon that restarted knows nothing of
/// the questions before, so it lets their answers through.
#[must_use]
pub fn may_be_open(local_id: &str, prompt: &str) -> bool {
    open().get(local_id).is_none_or(|now| now.as_deref() == Some(prompt))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(session: &str) -> String {
        let mut event = AdapterEvent::AskQuestion {
            local_id: session.to_owned(),
            question: "Shall I go on?".to_owned(),
            questions: None,
            preamble: None,
            prompt_id: None,
        };
        name(&mut event);
        let AdapterEvent::AskQuestion { prompt_id, .. } = event else { unreachable!() };
        prompt_id.expect("it has an id")
    }

    #[test]
    fn an_answer_fits_only_the_prompt_it_was_picked_in() {
        let first = ask("prompt-ids");
        assert!(may_be_open("prompt-ids", &first));
        let second = ask("prompt-ids");
        assert!(!may_be_open("prompt-ids", &first), "the same words asked again are another one");
        assert!(may_be_open("prompt-ids", &second));

        let mut plan = AdapterEvent::PlanRequest {
            local_id: "prompt-ids".to_owned(),
            plan: "drop the table".to_owned(),
            preamble: None,
            prompt_id: None,
        };
        name(&mut plan);
        assert!(!may_be_open("prompt-ids", &second), "a pick of a question accepts no plan");

        name(&mut AdapterEvent::PlanResolved { local_id: "prompt-ids".to_owned() });
        assert!(!may_be_open("prompt-ids", &second));
        assert!(may_be_open("prompt-ids-other", &second), "nothing is known of this session");
    }

    #[test]
    fn a_prompt_sent_up_again_keeps_its_id() {
        let mut event = AdapterEvent::PlanRequest {
            local_id: "prompt-ids-again".to_owned(),
            plan: "p".to_owned(),
            preamble: None,
            prompt_id: Some("known".to_owned()),
        };
        name(&mut event);
        assert!(may_be_open("prompt-ids-again", "known"));
    }
}
