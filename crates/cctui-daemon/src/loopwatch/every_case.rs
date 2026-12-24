use super::*;

const PHASES: [Phase; 4] = [Phase::Connecting, Phase::Serving, Phase::Draining, Phase::Backoff];

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// One turn of the loop and what the watch then sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// The loop beats in a phase, then is quiet for so many milliseconds.
    Turn(Phase, u64),
    /// Half an hour goes by with the loop turning.
    Healthy,
}

/// What the watch remembers: a run of wedges that crosses each re-exec as text.
#[derive(Debug, Clone, Default)]
struct Watch {
    now: u64,
    run: Option<Wedges>,
    gave_up: bool,
    reexecs: usize,
}

impl Watch {
    fn see(&mut self, event: Event) {
        let Event::Turn(phase, quiet) = event else {
            (self.run, self.gave_up) = (None, false);
            return;
        };
        // The loop turned, so a watch that had given up starts afresh.
        if std::mem::take(&mut self.gave_up) {
            self.run = None;
        }
        let beat = self.now;
        self.now += quiet;
        if !is_wedged(self.now, beat, WEDGED_AFTER) {
            return;
        }
        let run = Wedges::after(self.run, phase);
        self.gave_up = run.gives_up();
        self.reexecs += usize::from(!self.gave_up);
        self.run = if self.gave_up {
            Wedges::unpack(Wedges::pack(Some(run)))
        } else {
            Wedges::parse(&run.encode())
        };
    }
}

/// The rule over a whole history: the wedges since the last healthy half-hour, back to one in
/// another phase, are a run. Its first and second end in a re-exec, its third gives up, and a
/// fourth is the first of the next run.
fn judge(history: &[Event]) -> (Option<Wedges>, bool, usize) {
    let mut runs: Vec<(Phase, u8)> = vec![];
    for stretch in history.split(|e| *e == Event::Healthy) {
        let wedges: Vec<Phase> = stretch
            .iter()
            .filter_map(|e| match e {
                Event::Turn(phase, 300_001..) => Some(*phase),
                _ => None,
            })
            .collect();
        runs.extend(
            wedges.chunk_by(|a, b| a == b).flat_map(|same| {
                same.chunks(3).map(|run| (run[0], u8::try_from(run.len()).unwrap()))
            }),
        );
    }
    let reexecs = runs.iter().map(|(_, n)| usize::from(*n).min(2)).sum();
    let wedged_since_healthy = history
        .iter()
        .rev()
        .take_while(|e| **e != Event::Healthy)
        .any(|e| matches!(e, Event::Turn(_, 300_001..)));
    let last = runs.last().filter(|_| wedged_since_healthy);
    let given_up = last.is_some_and(|(_, n)| *n == 3);
    // A turn in time ends the giving up.
    let ended = given_up && matches!(history.last(), Some(Event::Turn(_, ..=300_000)));
    let run = last.filter(|_| !ended).map(|(phase, count)| Wedges { phase: *phase, count: *count });
    (run, given_up && !ended, reexecs)
}

/// The first and second wedge in one phase re-exec, the third gives up until the loop turns again;
/// another phase or a healthy half-hour starts the count afresh, a turn in time does not. Bound:
/// every history of up to five events: a beat in one of the four phases, quiet for exactly the
/// limit or a millisecond more, or a healthy half-hour. The run passes through its text or its
/// packed form at each wedge. The watch thread itself, with its clock and its re-exec, is not run:
/// `Watch` stands in for it.
#[test]
fn every_history_gives_up_at_the_third_wedge_of_a_run() {
    let mut events = vec![Event::Healthy];
    events.extend(PHASES.iter().flat_map(|p| [300_000, 300_001].map(|ms| Event::Turn(*p, ms))));
    let mut cases = 0;
    let mut open = vec![(vec![], Watch::default())];
    while let Some((history, watch)) = open.pop() {
        for event in &events {
            cases += 1;
            let (mut history, mut watch) = (history.clone(), watch.clone());
            history.push(*event);
            watch.see(*event);
            assert_eq!((watch.run, watch.gave_up, watch.reexecs), judge(&history), "{history:?}");
            if history.len() < 5 {
                open.push((history, watch));
            }
        }
    }
    searched(cases);
}

/// A loop is wedged when its last beat is more than the limit ago, never for a beat that lies
/// ahead. Bound: every pair of times around 0, the limit and the end of the clock, two limits.
#[test]
fn a_loop_is_wedged_only_past_the_limit() {
    let mut cases = 0;
    for limit in [1_000, 300_000] {
        let times = [0, 1, limit - 1, limit, limit + 1, u64::MAX - limit, u64::MAX];
        for now in times {
            for last in times {
                cases += 1;
                let quiet = i128::from(now) - i128::from(last);
                let wedged = is_wedged(now, last, Duration::from_millis(limit));
                assert_eq!(wedged, quiet > i128::from(limit), "{now} {last} {limit}");
            }
        }
    }
    searched(cases);
}

/// A run is written as `phase:count` and read back the same, as text and packed, for every phase
/// and count; a count stops at 255. Text with no phase, no count or a count of 0 is no run.
/// Bound: all phases and counts, every pair of the parts below.
#[test]
fn a_run_survives_the_reexec() {
    let mut cases = 0;
    for (digit, phase) in ["0", "1", "2", "3"].into_iter().zip(PHASES) {
        for count in 0..=u8::MAX {
            cases += 1;
            let run = Wedges { phase, count };
            let real = (count > 0).then_some(run);
            assert_eq!(run.encode(), format!("{digit}:{count}"));
            assert_eq!(Wedges::parse(&format!(" {digit}:{count}\n")), real);
            assert_eq!(Wedges::unpack(Wedges::pack(Some(run))), real);
            assert_eq!(run.gives_up(), count >= 3);
            for next in PHASES {
                let want = if next == phase { count.max(count.wrapping_add(1)) } else { 1 };
                assert_eq!(Wedges::after(Some(run), next), Wedges { phase: next, count: want });
            }
        }
        assert_eq!(Wedges::after(None, phase), Wedges { phase, count: 1 });
        for junk in ["", "0", "-1", "256", "x", "1:1"] {
            cases += 1;
            assert_eq!(Wedges::parse(&format!("{digit}:{junk}")), None, "{junk}");
        }
        assert_eq!(Wedges::parse(digit), None);
    }
    for junk in ["", "x", "-1", "256"] {
        cases += 1;
        assert_eq!(Wedges::parse(&format!("{junk}:1")), None, "{junk}");
    }
    assert_eq!(Wedges::unpack(Wedges::pack(None)), None);
    let names = PHASES.map(Phase::as_str);
    assert_eq!(
        names,
        ["connecting", "serving", "draining after the connection ended", "waiting to reconnect"]
    );
    searched(cases);
}
