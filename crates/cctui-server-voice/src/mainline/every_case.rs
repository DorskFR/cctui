//! Every short course of prompts, requests and streamed text: only the session's own reply is
//! spoken, once, from one source a turn.

use super::*;

const PROMPTS_SAID: [&str; 2] = ["stop the\n tests", "go on"];
/// The user text of each request, and the prompt it answers; the last is a subagent's.
const ASKED: [(&str, Option<usize>); 3] =
    [("<note>x</note> stop  the tests", Some(0)), ("so\ngo on", Some(1)), ("find a flat", None)];

#[derive(Clone, Copy, Debug)]
enum Event {
    Prompt(usize),
    Request(usize),
    Gateway(usize),
    Daemon,
    Ends,
}

const EVENTS: [Event; 10] = [
    Event::Prompt(0),
    Event::Prompt(1),
    Event::Request(0),
    Event::Request(1),
    Event::Request(2),
    Event::Gateway(0),
    Event::Gateway(1),
    Event::Gateway(2),
    Event::Daemon,
    Event::Ends,
];

#[derive(Clone, Default)]
struct Truth {
    prompted: [bool; 2],
    asked: [bool; 3],
    /// Streamed before it was known whose it is.
    held: Vec<(usize, Delta)>,
    daemon: bool,
    turn: Option<Source>,
    streamed: usize,
}

impl Truth {
    fn delta(&mut self, item: &str) -> Delta {
        self.streamed += 1;
        (item.to_owned(), format!("{} ", self.streamed))
    }

    fn gateway(&mut self, deltas: Vec<Delta>) -> Vec<Delta> {
        if deltas.is_empty() || self.daemon {
            return Vec::new();
        }
        self.turn = Some(Source::Gateway);
        deltas
    }

    /// Does `event` to both: what is spoken, and what should be.
    fn play(&mut self, main: &mut MainThread, event: Event) -> (Vec<Delta>, Vec<Delta>) {
        match event {
            Event::Prompt(p) => {
                self.prompted[p] = true;
                let (ours, held): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held)
                    .into_iter()
                    .partition(|(r, _)| ASKED[*r].1 == Some(p));
                self.held = held;
                let want = self.gateway(ours.into_iter().map(|(_, delta)| delta).collect());
                (main.prompt(PROMPTS_SAID[p]), want)
            }
            Event::Request(r) => {
                self.asked[r] = true;
                main.request(r.to_string(), ASKED[r].0);
                (Vec::new(), Vec::new())
            }
            Event::Gateway(r) => {
                let delta = self.delta(&format!("gw:{r}:0"));
                let got = main.delta(delta.0.clone(), delta.1.clone());
                if ASKED[r].1.is_some_and(|p| self.prompted[p]) {
                    return (got, self.gateway(vec![delta]));
                }
                self.held.push((r, delta));
                (got, Vec::new())
            }
            Event::Daemon => {
                let delta = self.delta("msg_1:0");
                let got = main.delta(delta.0.clone(), delta.1.clone());
                self.daemon = true;
                if self.turn == Some(Source::Gateway) {
                    return (got, Vec::new());
                }
                self.turn = Some(Source::Daemon);
                (got, vec![delta])
            }
            Event::Ends => {
                self.turn = None;
                main.new_turn();
                (Vec::new(), Vec::new())
            }
        }
    }

    const fn applies(&self, event: Event) -> bool {
        match event {
            Event::Request(r) => !self.asked[r],
            Event::Gateway(r) => self.asked[r],
            _ => true,
        }
    }
}

/// The text of a request is spoken, in order and once, if its user text holds a prompt of the
/// session, also when that is known only later; another's never; none in a turn the daemon has
/// spoken in or of a session it streams, and the daemon's not in a turn the gateway speaks. Every
/// course of up to five events with two prompts, a request for each and a subagent's.
#[test]
fn only_the_own_reply_is_spoken_once() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut courses: Vec<Vec<Event>> = vec![Vec::new()];
    for _ in 0..5 {
        let mut longer = Vec::new();
        for course in courses {
            for event in EVENTS {
                let (mut main, mut truth) = (MainThread::default(), Truth::default());
                for before in &course {
                    truth.play(&mut main, *before);
                }
                if !truth.applies(event) {
                    continue;
                }
                cases += 1;
                let (got, want) = truth.play(&mut main, event);
                let mut course = course.clone();
                course.push(event);
                if got == want {
                    longer.push(course);
                } else {
                    wrong.push(format!("{course:?}: {got:?}, not {want:?}"));
                }
            }
        }
        courses = longer;
    }
    let shown = &wrong[..wrong.len().min(10)];
    assert!(shown.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The last four prompts and sixteen requests count, whatever their number up to twenty.
#[test]
fn the_latest_prompts_and_requests_count() {
    for since in 0..20 {
        let mut main = MainThread::default();
        main.prompt("the first");
        for n in 0..since {
            main.prompt(&format!("later {n}"));
        }
        main.request("r".into(), "the first");
        let spoken = !main.delta("gw:r:0".into(), "Hi".into()).is_empty();
        assert_eq!(spoken, since < 4, "{since} prompts since");

        let mut main = MainThread::default();
        main.prompt("the first");
        main.request("r".into(), "the first");
        for n in 0..since {
            main.request(format!("later{n}"), "the first");
        }
        let spoken = !main.delta("gw:r:0".into(), "Hi".into()).is_empty();
        assert_eq!(spoken, since < 16, "{since} requests since");
    }
    println!("akashi: {{\"cases\": 40, \"complete\": true}}");
}

/// What is held for a prompt is the beginning of what was streamed, without a gap: pieces of
/// every size around the limit, three in a row.
#[test]
fn what_is_held_has_no_gap() {
    let mut wrong = Vec::new();
    let mut cases = 0;
    let sizes = [1, 2, PENDING_BYTES / 2, PENDING_BYTES - 1, PENDING_BYTES, PENDING_BYTES + 1];
    for a in sizes {
        for b in sizes {
            for c in sizes {
                cases += 1;
                let mut main = MainThread::default();
                main.request("r".into(), "go on");
                for (size, letter) in [(a, "a"), (b, "b"), (c, "c")] {
                    main.delta("gw:r:0".into(), letter.repeat(size));
                }
                let got: Vec<usize> = main.prompt("go on").iter().map(|(_, t)| t.len()).collect();
                let mut total = 0;
                let fits = [a, b, c].into_iter().take_while(|size| {
                    total += size;
                    total <= PENDING_BYTES
                });
                let want: Vec<usize> = fits.collect();
                if got != want {
                    wrong.push(format!("{a} {b} {c}: {got:?}, not {want:?}"));
                }
            }
        }
    }
    let shown = &wrong[..wrong.len().min(10)];
    assert!(shown.is_empty(), "{} of {cases}: {shown:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
