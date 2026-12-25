//! Every small binary fraction at every precision, and every short label.

use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// As JavaScript's `toFixed`: the nearest number of that many digits, a tie away from zero, the
/// sign kept even when nothing else is left of a negative. Every n / 2^e for n up to 200 and e up
/// to 10, worked out in whole numbers, at 0 to 6 digits; dollars are the 2 digit case.
#[test]
fn a_number_is_rounded_as_on_the_web() {
    let mut cases = 0;
    for n in 0..=200_i128 {
        for e in 0..=10_u32 {
            let value = n as f64 / f64::from(1_u32 << e);
            for digits in 0..=6_u32 {
                cases += 1;
                let one = 10_i128.pow(digits);
                let units = (2 * n * one + (1 << e)) >> (e + 1);
                let width = digits as usize;
                let want = if digits == 0 {
                    units.to_string()
                } else {
                    format!("{}.{:0width$}", units / one, units % one)
                };
                assert_eq!(js_to_fixed(value, width), want, "{n}/2^{e}, {digits}");
                let sign = if n == 0 { "" } else { "-" };
                assert_eq!(js_to_fixed(-value, width), format!("{sign}{want}"), "-{n}/2^{e}");
                if digits == 2 {
                    assert_eq!(crate::usage::money(value), format!("${want}"));
                }
            }
        }
    }
    // Decimals that only look like ties: V8 prints the side their binary value is on.
    for (value, digits, want) in [
        (1.005, 2, "1.00"),
        (8.345, 2, "8.35"),
        (9.95, 1, "9.9"),
        (0.05, 1, "0.1"),
        (0.15, 1, "0.1"),
        (0.499_999_999_999_999_94, 0, "0"),
        (999.995, 2, "1000.00"),
        (1e20, 2, "100000000000000000000.00"),
    ] {
        cases += 1;
        assert_eq!(js_to_fixed(value, digits), want, "{value}");
    }
    searched(cases);
}

/// The hue of a label is its UTF-16 units read as one number in base 31, cut to 32 bits, on a
/// circle of 360: the web's hash. Every label of up to 6 of these characters.
#[test]
fn a_label_has_the_hue_it_has_on_the_web() {
    let mut labels = vec![String::new()];
    let mut longest = labels.clone();
    for _ in 0..6 {
        longest = longest
            .iter()
            .flat_map(|l| ["a", "Z", "-", "\u{ffff}", "\u{1f980}"].map(|c| format!("{l}{c}")))
            .collect();
        labels.extend_from_slice(&longest);
    }
    for label in &labels {
        let units: Vec<u16> = label.encode_utf16().collect();
        let whole = units.iter().rev().zip(0..).map(|(u, i)| u128::from(*u) * 31_u128.pow(i));
        let want = whole.sum::<u128>() % (1 << 32) % 360;
        assert_eq!(u128::from(hash_hue(label)), want, "{label:?}");
    }
    searched(labels.len());
}
