//! Both sides of every change of unit, and the ends of time.

use super::*;

/// An age is a whole number of the largest unit that fits; one ahead of the clock is now. Both
/// sides of 1, 2, 59, 60, 999 and 1000 of every unit.
#[test]
fn an_age_is_counted_in_the_largest_unit_that_fits() {
    let units = [(3_600_000, "h"), (60_000, "m"), (1_000, "s"), (1, "ms")];
    let mut ages = vec![i64::MIN, -86_400_000, -1, 0, i64::MAX];
    for (size, _) in units {
        for n in [1, 2, 59, 60, 999, 1_000] {
            ages.extend([n * size - 1, n * size, n * size + 1]);
        }
    }
    for ms in &ages {
        let (size, unit) = units.into_iter().find(|(size, _)| ms >= size).unwrap_or((1, "ms"));
        let want = format!("{}{unit}", (ms / size).max(0));
        assert_eq!(age_bare(*ms), want, "{ms}");
        assert_eq!(age_ago(*ms), format!("{want} ago"), "{ms}");
        assert_eq!((age(*ms).unit.suffix(), age(*ms).value), (unit, (ms / size).max(0)));
    }
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", ages.len());
}
