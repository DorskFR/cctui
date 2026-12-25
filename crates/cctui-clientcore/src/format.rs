/// `toFixed`, not `{:.N}`.
///
/// `{:.N}` rounds a tie to even and `Number.prototype.toFixed` rounds it away
/// from zero, so every Rust mirror of a `toFixed` has to come through here:
/// a tie must not read differently on the web and in the TUI.
/// Rounds the f64's exact decimal expansion, as `toFixed` does, so a value only
/// *near* a tie still rounds the way its binary value leans. Values at or above
/// 1e21, where `toFixed` switches to exponential form, are not mirrored — no
/// token count or price reaches them.
#[must_use]
pub fn js_to_fixed(v: f64, digits: usize) -> String {
    if !v.is_finite() {
        return format!("{v:.digits$}");
    }
    let negative = v < 0.0;
    // 25 extra digits reach past any tie a double can represent here, so the
    // digit that decides the rounding is exact rather than itself rounded.
    let exact = format!("{:.*}", digits + 25, v.abs());
    let (whole, frac) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let mut kept: Vec<u8> =
        whole.bytes().chain(frac.bytes().take(digits)).map(|b| b - b'0').collect();
    let mut int_len = whole.len();
    if frac.as_bytes().get(digits).is_some_and(|b| *b >= b'5') {
        let mut at = kept.len();
        loop {
            if at == 0 {
                kept.insert(0, 1);
                int_len += 1;
                break;
            }
            at -= 1;
            if kept[at] == 9 {
                kept[at] = 0;
            } else {
                kept[at] += 1;
                break;
            }
        }
    }
    let text: String = kept.iter().map(|d| char::from(b'0' + d)).collect();
    let sign = if negative { "-" } else { "" };
    if digits == 0 {
        return format!("{sign}{}", &text[..int_len]);
    }
    format!("{sign}{}.{}", &text[..int_len], &text[int_len..])
}

/// Deterministic accent hue for a label. Hashes UTF-16 code units, because the
/// `TypeScript` original reads `charCodeAt`.
#[must_use]
pub fn hash_hue(s: &str) -> u32 {
    let mut h: u32 = 0;
    for unit in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    h % 360
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tie_rounding {
    use super::js_to_fixed;

    /// The right-hand sides are what V8's `toFixed` prints for the same inputs.
    #[test]
    fn js_to_fixed_matches_tofixed() {
        for (value, digits, want) in [
            (1.25_f64, 1, "1.3"),
            (0.125, 2, "0.13"),
            (2.5, 0, "3"),
            (3.5, 0, "4"),
            (1.5, 0, "2"),
            (0.0625, 4, "0.0625"),
            (1.005, 2, "1.00"),
            (9.95, 1, "9.9"),
            (8.345, 2, "8.35"),
            (99.995, 2, "100.00"),
            (0.1, 2, "0.10"),
            (0.0, 2, "0.00"),
            (-0.125, 2, "-0.13"),
        ] {
            assert_eq!(js_to_fixed(value, digits), want, "js_to_fixed({value}, {digits})");
        }
    }
}
