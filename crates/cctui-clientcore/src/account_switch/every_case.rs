//! Every small set of quota windows, and every choice of up to three accounts in every order.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn binding() -> Binding {
    Binding { family: "anthropic".into(), account_id: "me".into(), account_name: "b".into() }
}

fn account(id: &str, name: &str, provider: &str, windows: &[(f64, Option<i64>)]) -> Credential {
    let window = |&(pct, resets_in_secs): &(f64, Option<i64>)| Window { pct, resets_in_secs };
    Credential {
        account_id: id.to_owned(),
        account_name: name.to_owned(),
        provider: provider.to_owned(),
        windows: windows.iter().map(window).collect(),
    }
}

/// A row shows its fullest window, and of equally full ones the one that lasts longest, an unknown
/// reset being longest; from 95 % on it is spent. Every list of up to 3 of 9 windows, in every
/// order; none is unknown, not zero.
#[test]
fn a_row_shows_the_window_that_holds_longest() {
    // Weakest first: the last of these that is there is the one that counts.
    let ranked = [
        (0.0, Some(5)),
        (20.0, Some(-1)),
        (20.0, Some(60)),
        (20.0, Some(9_000)),
        (20.0, None),
        (94.9, Some(1)),
        (95.0, Some(1)),
        (95.0, Some(2)),
        (120.0, Some(1)),
    ];
    let mut lists: Vec<Vec<usize>> = vec![Vec::new()];
    let mut longest = lists.clone();
    for _ in 0..3 {
        longest = longest
            .iter()
            .flat_map(|list| (0..ranked.len()).map(move |i| [list.as_slice(), &[i]].concat()))
            .collect();
        lists.extend_from_slice(&longest);
    }
    for list in &lists {
        let windows: Vec<_> = list.iter().map(|i| ranked[*i]).collect();
        let row =
            &switch_options(&binding(), &[account("a", "a", "anthropic", &windows)], LIMITED_PCT)
                [0];
        let want = list.iter().max().map(|i| ranked[*i]);
        assert_eq!(row.pct, want.map(|w| w.0), "{windows:?}");
        assert_eq!(row.resets_in_secs, want.and_then(|w| w.1), "{windows:?}");
        assert_eq!(row.limited, list.iter().any(|i| *i >= 6), "{windows:?}");
    }
    searched(lists.len());
}

/// The accounts of the session's family come in one order whatever the server's: the current one,
/// then by use, reset and name, the unmeasured, the spent. The picker opens on the first that is
/// neither current nor spent, else on the first that is not current. Every ordered choice of up to
/// 4 of these.
#[test]
fn accounts_come_in_one_order() {
    let pool = [
        account("me", "b", "anthropic", &[(96.0, Some(9))]),
        account("zero", "c", "anthropic-compatible", &[(0.0, None)]),
        account("early", "b", "anthropic", &[(50.0, Some(5)), (20.0, Some(9))]),
        account("late", "a", "anthropic", &[(50.0, Some(9))]),
        account("late2", "b", "anthropic", &[(50.0, Some(9))]),
        account("never", "a", "anthropic", &[(50.0, None)]),
        account("none", "a", "anthropic", &[]),
        account("spent", "a", "anthropic", &[(95.0, Some(1))]),
        account("other", "a", "openai", &[(1.0, Some(1))]),
        account("fire", "a", "fireworks", &[(1.0, Some(1))]),
    ];
    let (ours, spent) = (8, 7);
    let mut lists: Vec<Vec<usize>> = vec![Vec::new()];
    let mut longest = lists.clone();
    for _ in 0..4 {
        longest = longest
            .iter()
            .flat_map(|list| {
                let free = (0..pool.len()).filter(|i| !list.contains(i));
                free.map(|i| [list.as_slice(), &[i]].concat()).collect::<Vec<_>>()
            })
            .collect();
        lists.extend_from_slice(&longest);
    }
    for list in &lists {
        let given: Vec<_> = list.iter().map(|i| pool[*i].clone()).collect();
        let rows = switch_options(&binding(), &given, LIMITED_PCT);
        let mut want: Vec<usize> = list.iter().copied().filter(|i| *i < ours).collect();
        want.sort_unstable();
        let got: Vec<&str> = rows.iter().map(|r| r.account_id.as_str()).collect();
        let ids: Vec<&str> = want.iter().map(|i| pool[*i].account_id.as_str()).collect();
        assert_eq!(got, ids);
        assert!(rows.iter().all(|r| r.current == (r.account_id == "me")));
        let open = want.iter().find(|i| ![0, spent].contains(*i));
        let open = open.or_else(|| want.iter().find(|i| **i != 0));
        let open = open.and_then(|o| want.iter().position(|i| i == o));
        assert_eq!(recommended(&rows), open, "{ids:?}");
    }
    searched(lists.len());
}
