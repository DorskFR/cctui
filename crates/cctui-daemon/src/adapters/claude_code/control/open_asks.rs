mod tests {
    use serde_json::json;
    use tokio::sync::{mpsc, oneshot};

    use super::super::super::{Asked, ParkedHook};
    use super::super::Driver;
    use super::super::test_support::*;
    use crate::adapter_runtime::SessionDriver as _;
    use cctui_proto::adapter::AdapterEvent;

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
}
