//! Every short history of blocks, turn ends, messages and time, and every text a block can be in.

use super::*;
use serde_json::json;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn explained(tool: &str, term: &str) -> String {
    format!("{BLOCK_HEAD} {tool}{TERM_OPEN}{term}{BLOCK_TAIL}")
}

fn message(role: &str, text: &str, meta: bool) -> AdapterEvent {
    AdapterEvent::Message {
        local_id: "s".to_owned(),
        payload: json!({"role": role, "text": text, "meta": meta}),
        turn_id: None,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Block,
    Said,
    End,
    Human,
    Meta,
    Echo,
    /// Time passes, in seconds, and the clock ticks.
    Wait(u64),
}
use Step::{Block, Echo, End, Human, Meta, Said, Wait};

/// What a history says at its last step, a tick: whether a block is due there, and how many
/// follow-ups were sent since a human or a turn without a block set the count back.
fn due_at(history: &[Step]) -> (bool, u32) {
    // Read once from the start, keeping only when things happened.
    let (mut clock, mut block, mut ended, mut sent, mut due) = (0, None, None, 0, false);
    for step in history {
        due = false;
        match step {
            Block => block = Some(clock),
            End => ended = Some(clock),
            Said => {}
            Human | Meta | Echo => {
                (block, ended) = (None, None);
                if *step == Human {
                    sent = 0;
                }
            }
            Wait(seconds) => {
                clock += seconds;
                due = block.is_some_and(|at| ended.is_some() || clock - at >= 30);
                if due {
                    (block, ended) = (None, None);
                    sent += 1;
                } else if block.is_none() && ended.is_some_and(|at| clock - at >= 5) {
                    ended = None;
                    sent = 0;
                }
            }
        }
    }
    (due, sent)
}

/// A blocked turn gets one follow-up when it has ended, or 30 s after the block if no end is seen,
/// the two in either order; a message to the session takes it back. After `cap` in a row the user
/// is asked, once; a human's message or a turn that ends without a block within 5 s starts the
/// count again, cctui's own or injected ones do not. Every history of 5 steps, for caps 0 and 1,
/// and of 7 of the steps that matter to the count, for cap 2.
#[test]
fn a_blocked_turn_is_followed_up_once_and_never_endlessly() {
    let block = message("assistant", &explained("Bash", "a***b"), false);
    let said = message("assistant", "done", false);
    let human = message("user", "go on", false);
    let injected = message("user", "<system-reminder>", true);
    let echo = message("user", FOLLOWUP_PREFIX, false);
    let all = [Block, Said, End, Human, Meta, Echo, Wait(1), Wait(5), Wait(30)];
    let few = [Block, End, Echo, Wait(4), Wait(5)];
    let start = Instant::now();
    let mut cases = 0;
    for (steps, length, cap) in [(&all[..], 5, 0), (&all[..], 5, 1), (&few[..], 7, 2)] {
        for code in 0..steps.len().pow(length) {
            cases += 1;
            let mut tracker = Tracker::new(cap);
            let mut now = start;
            let mut history = Vec::new();
            for i in 0..length {
                let step = steps[code / steps.len().pow(i) % steps.len()];
                history.push(step);
                let event = match step {
                    Block => &block,
                    Said => &said,
                    Human => &human,
                    Meta => &injected,
                    Echo => &echo,
                    End => {
                        tracker.turn_ended("s", now);
                        continue;
                    }
                    Wait(seconds) => {
                        now += Duration::from_secs(seconds);
                        let got = tracker.tick(now);
                        let (due, sent) = due_at(&history);
                        let kinds: Vec<bool> =
                            got.iter().map(|a| matches!(a, Action::FollowUp { .. })).collect();
                        let want = match (due, cap) {
                            (true, 1..) if sent <= cap => vec![true],
                            (true, 1..) if sent == cap + 1 => vec![false],
                            _ => vec![],
                        };
                        assert_eq!(kinds, want, "cap {cap}: {history:?}");
                        continue;
                    }
                };
                tracker.observe("cc", event, now);
            }
        }
    }
    searched(cases);
}

/// Sessions do not touch each other, a session that ends is forgotten, and what is sent goes to
/// the harness the block came from.
#[test]
fn sessions_are_apart() {
    let of = |id: &str| AdapterEvent::Message {
        local_id: id.to_owned(),
        payload: json!({"type": "agentMessage", "text": explained("exec", "a*b")}),
        turn_id: None,
    };
    let now = Instant::now();
    let mut tracker = Tracker::new(1);
    for (adapter, id) in [("codex", "one"), ("acp", "two"), ("cc", "gone")] {
        tracker.observe(adapter, &of(id), now);
    }
    let reason = cctui_proto::adapter::EndReason::Killed;
    tracker.observe("cc", &AdapterEvent::SessionEnded { local_id: "gone".to_owned(), reason }, now);
    for id in ["two", "gone"] {
        tracker.turn_ended(id, now);
    }
    let sent = |actions: Vec<Action>| {
        let mut sent = Vec::new();
        for action in actions {
            let Action::FollowUp { adapter_id, local_id, text } = action else { panic!("asked") };
            assert!(text.starts_with(FOLLOWUP_PREFIX) && text.contains("exec call"), "{text}");
            sent.push((adapter_id, local_id));
        }
        sent
    };
    assert_eq!(sent(tracker.tick(now + TICK)), [("acp".to_owned(), "two".to_owned())]);
    assert_eq!(sent(tracker.tick(now + STRAY)), [("codex".to_owned(), "one".to_owned())]);
    searched(3);
}

/// A block is the gateway's own sentence at the very end of a text, naming one word as the tool
/// and a term that is masked as the gateway masks: its first and last character with 1 to 8 stars
/// between, or only stars up to two. Every mix of these surroundings, tools and terms.
#[test]
fn only_the_gateways_own_words_are_a_block() {
    let before = [("", true), ("Let me edit. ", true), ("⛔ cctui blocked a thing. ", true)];
    let after = [("", true), ("\n \n", true), (" So I stopped.", false), ("\"", false)];
    let long = "x".repeat(128);
    let longer = "x".repeat(129);
    let tools = [
        ("Bash", true),
        ("mcp__a-b.c:d/e", true),
        (long.as_str(), true),
        (longer.as_str(), false),
        ("", false),
        ("Bash call", false),
        ("bäsh", false),
    ];
    let mut terms: Vec<(String, bool)> = (0..=12)
        .map(|stars| (format!("a{}b", "*".repeat(stars)), (1..=8).contains(&stars)))
        .collect();
    terms.extend((0..=4).map(|n| ("*".repeat(n), true)));
    for bad in ["a", "ab", "*a", "secret", "a*c*b", "a*\n", "\u{7}*b"] {
        terms.push((bad.to_owned(), false));
    }
    let mut cases = 0;
    for article in ["", "n"] {
        for (head, _) in before {
            for (tail, ends) in after {
                for (tool, one_word) in tools {
                    for (term, masked) in &terms {
                        cases += 1;
                        let text = format!(
                            "{head}{BLOCK_HEAD}{article} {tool}{TERM_OPEN}{term}{BLOCK_TAIL}{tail}"
                        );
                        let want = (ends && one_word && *masked)
                            .then(|| ToolBlock { tool: tool.to_owned(), term: term.clone() });
                        assert_eq!(parse_block(&text), want, "{text:?}");
                    }
                }
            }
        }
    }
    for text in ["", "done", BLOCK_HEAD, BLOCK_TAIL] {
        assert_eq!(parse_block(text), None);
    }
    for (raw, cap) in [
        (None, 2),
        (Some(""), 2),
        (Some("x"), 2),
        (Some("-1"), 2),
        (Some(" 5 "), 5),
        (Some("0"), 0),
    ] {
        assert_eq!(cap_from(raw), cap, "{raw:?}");
    }
    searched(cases + 10);
}
