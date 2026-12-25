//! Every short order of turn events and of streamed parts.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn turn(method: &str, id: &str) -> Value {
    json!({"method": method, "params": {"turn": {"id": id}}})
}

/// The running turn is the one started last, unless it has completed or everything was cleared
/// since; the end of another turn changes nothing. A message goes into the running turn, else
/// starts one. Every order of 6 of these events.
#[test]
fn the_running_turn_is_the_last_started_that_has_not_ended() {
    let events = [
        Some(("turn/started", "1")),
        Some(("turn/started", "2")),
        Some(("turn/completed", "1")),
        Some(("turn/completed", "2")),
        None,
    ];
    let parsed = events.map(|e| e.map(|(method, id)| turn_lifecycle(&turn(method, id)).unwrap()));
    let n = events.len();
    for code in 0..n.pow(6) {
        let order: Vec<usize> = (0..6).map(|i| code / n.pow(i) % n).collect();
        let mut active = ActiveTurn::default();
        for i in &order {
            match &parsed[*i] {
                Some(event) => active.apply(event),
                None => active.clear(),
            }
        }
        let started = order.iter().rposition(|i| *i < 2);
        let running = started.filter(|at| {
            let ends = order[*at] + 2;
            !order[at + 1..].iter().any(|i| *i == ends || *i == 4)
        });
        let running = running.map(|at| ["1", "2"][order[at]]);
        assert_eq!(active.id(), running, "{order:?}");
        assert_eq!(active.busy.is_some(), running.is_some(), "{order:?}");
        let sent = running
            .map_or(PromptDispatch::Start, |id| PromptDispatch::Steer { turn_id: id.to_owned() });
        assert_eq!(prompt_dispatch(&active), sent, "{order:?}");
    }
    for other in [json!({}), turn("turn/failed", "1"), json!({"method": "turn/started"})] {
        assert_eq!(turn_lifecycle(&other), None, "{other}");
    }
    searched(n.pow(6) + 3);
}

fn delta(method: &str, id: &str, part: i64, text: &str) -> Value {
    let part_of =
        if method.ends_with("summaryTextDelta") { "summaryIndex" } else { "contentIndex" };
    json!({"method": method, "params": {"itemId": id, part_of: part, "delta": text}})
}

fn completed(item: &Value) -> Value {
    json!({"method": "item/completed", "params": {"item": item}})
}

/// Reasoning comes in parts, each a text of its own: an item that completes without text gets
/// them back in their order, however their deltas were mixed, with none that is empty. Every order
/// of 5 of these deltas, for the content and for the summary.
#[test]
fn reasoning_parts_stay_apart() {
    let deltas = [(0, "a"), (0, "b"), (1, "c"), (2, "d"), (1, ""), (9, "other item")];
    let n = deltas.len();
    let fields =
        [("item/reasoning/textDelta", "content"), ("item/reasoning/summaryTextDelta", "summary")];
    for (method, field) in fields {
        for code in 0..n.pow(5) {
            let mut items = ItemAccumulator::default();
            let mut parts = [String::new(), String::new(), String::new()];
            for i in 0..5 {
                let (part, text) = deltas[code / n.pow(i) % n];
                let id = if part == 9 { "y" } else { "x" };
                items.note(&delta(method, id, part, text));
                if let Some(own) = usize::try_from(part).ok().and_then(|p| parts.get_mut(p)) {
                    own.push_str(text);
                }
            }
            let got = items.enrich_completed(completed(&json!({"id": "x", "type": "reasoning"})));
            let want: Vec<&String> = parts.iter().filter(|p| !p.is_empty()).collect();
            let want = if want.is_empty() { Value::Null } else { json!(want) };
            assert_eq!(got.pointer("/params/item").unwrap()[field], want, "{method} {code}");
        }
    }
    searched(2 * n.pow(5));
}

/// What a completed item says itself counts; the stream only fills what it left empty, in the
/// field of its own kind, and is forgotten with the item. Every kind of item with every kind of
/// stream and every way of being empty or not.
#[test]
fn a_stream_fills_only_what_the_item_left_empty() {
    // An item's kind, the field its text is in, the stream that fills it, whether it is a list.
    let kinds = [
        ("agentMessage", "text", "item/agentMessage/delta", false),
        ("plan", "text", "item/plan/delta", false),
        ("commandExecution", "aggregatedOutput", "item/commandExecution/outputDelta", false),
        ("reasoning", "content", "item/reasoning/textDelta", true),
        ("reasoning", "summary", "item/reasoning/summaryTextDelta", true),
        ("fileChange", "text", "item/fileChange/outputDelta", false),
    ];
    let texts = [(json!(null), true), (json!(""), true), (json!("own"), false)];
    let lists = [
        (json!(null), true),
        (json!([]), true),
        (json!([""]), true),
        (json!([{"type": "text", "text": ""}]), true),
        (json!(["own"]), false),
        (json!(["", "own"]), false),
        (json!([{"type": "text", "text": "own"}]), false),
    ];
    let mut cases = 0;
    for (kind, field, stream, list) in kinds {
        for (own, empty) in if list { &lists[..] } else { &texts[..] } {
            for (_, _, sent, _) in kinds {
                cases += 1;
                let mut items = ItemAccumulator::default();
                items.note(&delta(sent, "x", 0, "str"));
                items.note(&delta(sent, "x", 0, "eam"));
                let mut item = json!({"id": "x", "type": kind});
                item[field] = own.clone();
                let got = items.enrich_completed(completed(&item));
                let text = |s: &str| ["item/agentMessage/delta", "item/plan/delta"].contains(&s);
                let fills = *empty
                    && kind != "fileChange"
                    && (sent == stream || (text(sent) && text(stream)));
                if fills {
                    item[field] = if list { json!(["stream"]) } else { json!("stream") };
                }
                // Reasoning has two fields: the other one, absent here, takes its own stream.
                let other = kinds.iter().find(|k| k.0 == kind && k.1 != field && k.2 == sent);
                if let Some((_, other, ..)) = other {
                    item[*other] = json!(["stream"]);
                }
                assert_eq!(got, completed(&item), "{sent} into {kind}");
                let bare = completed(&json!({"id": "x", "type": kind}));
                assert_eq!(items.enrich_completed(bare.clone()), bare, "forgotten");
            }
        }
    }
    let mut items = ItemAccumulator::default();
    for other in [json!({}), turn("turn/started", "1"), completed(&json!({"type": "plan"}))] {
        assert_eq!(items.enrich_completed(other.clone()), other);
    }
    searched(cases + 3);
}

/// The composer's turn id goes to codex's echo of a message, for a minute after the send, never
/// over one that is there; a refused steer starts a turn unless the running one takes none.
#[test]
fn an_echo_gets_the_id_of_its_send() {
    let [sent, other] = [1, 2].map(uuid::Uuid::from_u128);
    let mut cases = 0;
    for (age, fresh) in [(0, true), (59, true), (61, false)] {
        for (kind, echo) in [("userMessage", true), ("agentMessage", false)] {
            for own in [None, Some(other)] {
                cases += 1;
                let mut thread = ThreadState::default();
                let at = Instant::now().checked_sub(Duration::from_secs(age)).unwrap();
                thread.pending_turn = Some((sent, at));
                let event = AdapterEvent::Message {
                    local_id: "t".to_owned(),
                    payload: json!({"type": kind}),
                    turn_id: own,
                };
                let AdapterEvent::Message { turn_id, .. } = thread.stamp_turn(event) else {
                    panic!("another event")
                };
                assert_eq!(
                    turn_id,
                    if own.is_some() { own } else { (echo && fresh).then_some(sent) },
                    "{age} {kind}"
                );
            }
        }
    }
    for (error, want) in [
        ("activeTurnNotSteerable", SteerRecovery::Reject),
        ("turn is not STEERABLE", SteerRecovery::Reject),
        ("expectedTurnId mismatch", SteerRecovery::FallbackToStart),
        ("no active turn to steer", SteerRecovery::FallbackToStart),
        ("", SteerRecovery::FallbackToStart),
    ] {
        cases += 1;
        assert_eq!(steer_recovery(error), want, "{error}");
    }
    searched(cases);
}
