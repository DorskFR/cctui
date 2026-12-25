use super::*;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// A total is the exact sum of the sessions registered at the cutoff or later, whatever the order
/// of the rows, and adding up part totals gives the same to the last bit. Bound: every sequence of
/// up to 3 rows, of 8 amounts at 4 times. Amounts are whole billionths of a dollar.
#[test]
fn a_total_depends_on_neither_order_nor_grouping() {
    let amounts: [(f64, i64); 8] = [
        (0.0, 0),
        (0.1, 100_000_000),
        (0.2, 200_000_000),
        (0.3, 300_000_000),
        (0.7, 700_000_000),
        (0.000_001, 1_000),
        (1.005, 1_005_000_000),
        (98_765.43, 98_765_430_000_000),
    ];
    let times = [None, Some(99), Some(100), Some(101)];
    let row = |cost_usd: f64, registered_at_ms: Option<i64>| SessionSpend {
        model: None,
        registered_at_ms,
        cost_usd,
        tokens: 0,
    };
    let rows: Vec<(SessionSpend, i64)> = times
        .iter()
        .flat_map(|at| {
            amounts.map(|(usd, nanos)| (row(usd, *at), if *at >= Some(100) { nanos } else { 0 }))
        })
        .collect();
    let (mut cases, mut wrong) = (0, Vec::new());
    let mut check = |chosen: &[&(SessionSpend, i64)]| {
        cases += 1;
        let list: Vec<SessionSpend> = chosen.iter().map(|row| row.0.clone()).collect();
        let want = chosen.iter().map(|row| row.1).sum::<i64>() as f64 / 1e9;
        let total = spend_since(&list, 100);
        let half = list.len() / 2;
        let parts =
            [&list[..half], &list[half..]].map(|part| row(spend_since(part, 100), Some(100)));
        let grouped = spend_since(&parts, 100);
        if [total, grouped].iter().any(|sum| sum.to_bits() != want.to_bits()) {
            wrong.push(format!("{list:?}: {total:?}, in parts {grouped:?}, not {want:?}"));
        }
    };
    check(&[]);
    for a in &rows {
        check(&[a]);
        for b in &rows {
            check(&[a, b]);
            for c in &rows {
                check(&[a, b, c]);
            }
        }
    }
    let broken = [row(1.5, Some(100)), row(f64::NAN, Some(100)), row(2.0, Some(100))];
    if spend_since(&broken, 100).to_bits() != 3.5_f64.to_bits() {
        wrong.push("a cost that is no number".to_owned());
    }
    settle(cases + 1, &wrong);
}
