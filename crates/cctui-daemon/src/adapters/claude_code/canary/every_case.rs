//! One launch, watched over every short history of polls.

use super::*;

const T0_MS: i64 = 1_000_000;

/// How the roster lists the worker at a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Absent,
    Live,
    /// Exited, and started after the watch began.
    Exited,
    /// Exited, left over from an earlier launch.
    Leftover,
}

#[derive(Clone, Copy, Debug)]
struct Poll {
    at: u64,
    job: Job,
    mcp: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    Hooks,
    Mcp,
    Exited,
    Cleared,
}

/// The rule, read off the history up to the last poll: (what this poll says, is it still watched).
/// - Hooks heard and the relay up, before any warning: all is well, the watch ends.
/// - Gone after it was seen running, or exited in this launch: "exited" when no hook was heard;
///   the watch ends either way.
/// - Still running half a minute after it was first seen: a warning about what is missing. It is
///   cleared when that arrives, and the watch ends when the worker is gone.
/// - Never seen for five minutes: the watch ends.
fn expected(polls: &[Poll], pinged_before: usize) -> (Option<Says>, bool) {
    let mut warned = None;
    for (n, poll) in polls.iter().enumerate() {
        let last = n + 1 == polls.len();
        let heard = pinged_before <= n;
        let seen = polls[..=n].iter().find(|p| p.job == Job::Live).map(|p| p.at);
        let gone = match poll.job {
            Job::Absent | Job::Leftover => seen.is_some(),
            Job::Exited => true,
            Job::Live => false,
        };
        let (says, watched) = match warned {
            Some(Says::Hooks) if heard => (Some(Says::Cleared), false),
            Some(Says::Mcp) if poll.mcp => (Some(Says::Cleared), false),
            Some(_) => (None, poll.job != Job::Absent),
            None if heard && poll.mcp => (None, false),
            None if gone => ((!heard).then_some(Says::Exited), false),
            None if poll.job == Job::Live && seen.is_some_and(|s| poll.at - s >= 30) => {
                (Some(if heard { Says::Mcp } else { Says::Hooks }), true)
            }
            None => (None, poll.job != Job::Absent || seen.is_some() || poll.at < 300),
        };
        if last || !watched {
            return if last { (says, watched) } else { (None, false) };
        }
        warned = warned.or(says);
    }
    (None, true)
}

fn read(notices: &[Notice]) -> Option<Says> {
    let [notice] = notices else {
        assert!(notices.is_empty(), "one launch says one thing at a time");
        return None;
    };
    let says = match notice.text.as_str() {
        t if t.starts_with("cctui hooks not loaded within 30s") => Says::Hooks,
        t if t.starts_with("cctui MCP server not connected within 30s") => Says::Mcp,
        t if t.starts_with("worker exited before cctui hooks loaded") => Says::Exited,
        _ => Says::Cleared,
    };
    // Missing hooks are only logged.
    let about_hooks = notice.text.starts_with("cctui hooks");
    assert_eq!(notice.post, !about_hooks, "{}", notice.text);
    Some(says)
}

/// Every history of four polls, 15 s, 30 s or five minutes apart, with the first hook before any
/// of them or never; for a launch without a relay, and for one whose relay is up or down at each
/// poll. A second launch, never seen, is watched beside it.
#[test]
fn a_launch_is_warned_about_exactly_what_is_missing() {
    let jobs = [Job::Absent, Job::Live, Job::Exited, Job::Leftover];
    let start = Instant::now();
    let mut cases = 0;
    for (relay, gaps, ups) in
        [(None, &[15, 30, 300][..], &[true][..]), (Some("relay"), &[15, 30], &[true, false])]
    {
        let options = jobs.len() * gaps.len() * ups.len();
        for n in 0..options.pow(4) {
            let mut at = 0;
            let polls: Vec<_> = (0..4)
                .map(|i| {
                    let pick = n / options.pow(i) % options;
                    at += gaps[pick / jobs.len() % gaps.len()];
                    let mcp = ups[pick / jobs.len() / gaps.len()];
                    Poll { at, job: jobs[pick % jobs.len()], mcp }
                })
                .collect();
            for pinged_before in 0..=4 {
                cases += 1;
                let mut canary = Canary::default();
                canary.arm("local", "short", "claude", relay, start, T0_MS);
                canary.arm("other", "long", "codex", None, start, T0_MS);
                let id = if n % 2 == 0 { "claude" } else { "local" };
                let spare = n / 2 % 2 == 0;
                if spare {
                    canary.mark_spare(id);
                }
                for (i, poll) in polls.iter().enumerate() {
                    if pinged_before == i {
                        canary.ping(id);
                    }
                    let roster = (poll.job != Job::Absent).then(|| Observed {
                        short: "short".to_owned(),
                        exited: poll.job != Job::Live,
                        detail: None,
                        asks: false,
                        started_at_ms: Some(T0_MS - i64::from(poll.job == Job::Leftover)),
                    });
                    let now = start + Duration::from_secs(poll.at);
                    let got = canary.observe(roster.as_slice(), now, &|_| poll.mcp);
                    let got = (read(&got), canary.watches.contains_key("local"));
                    let want = expected(&polls[..=i], pinged_before);
                    assert_eq!(
                        got,
                        want,
                        "first hook before poll {pinged_before}: {:?}",
                        &polls[..=i]
                    );
                    if got.0 == Some(Says::Hooks) {
                        let blocked = Verdict::HooksBlocked { spare };
                        assert_eq!(canary.flagged("local"), Some(&blocked));
                    }
                    if let Some(other) = canary.watches.get("other") {
                        assert!(!other.pinged && !other.spare, "another launch");
                    }
                    if !got.1 {
                        break;
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}
