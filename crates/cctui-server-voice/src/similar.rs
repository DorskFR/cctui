//! How alike two names are when said aloud. Speech models write a name they do
//! not know as other words, joined or split.

pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substituted = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

/// How a name sounds: its consonants, alike ones as one, and whether it opens
/// with a vowel. Digits a model puts for syllables ("cc2e4") count as those,
/// one at the end as a number.
pub fn sound(word: &str) -> String {
    let c: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        let next = c.get(i + 1).copied().unwrap_or(' ');
        let (code, taken) = match (c[i], next) {
            ('t', 'c') if c.get(i + 2) == Some(&'h') => ("C", 3),
            ('c' | 's', 'h') => ("C", 2),
            ('p', 'h') => ("F", 2),
            ('c', 'e' | 'i' | 'y') | ('s' | 'z', _) => ("S", 1),
            ('g', 'e' | 'i') | ('j', _) => ("J", 1),
            ('c' | 'k' | 'q' | 'g', _) => ("K", 1),
            ('x', _) => ("KS", 1),
            ('d' | 't', _) => ("T", 1),
            ('b' | 'p', _) => ("P", 1),
            ('f' | 'v', _) => ("F", 1),
            ('m', _) | ('n', 'b' | 'p') => ("M", 1),
            ('n', _) => ("N", 1),
            ('l', _) => ("L", 1),
            ('r', _) => ("R", 1),
            ('2' | '8', _) if i + 1 < c.len() => ("T", 1),
            ('4', _) if i + 1 < c.len() => ("FR", 1),
            ('0'..='9', _) => ("#", 1),
            ('a' | 'e' | 'i' | 'o' | 'u' | 'y', _) if i == 0 => ("A", 1),
            _ => ("", 1),
        };
        if code == "#" {
            out.push(c[i]);
        } else if !out.ends_with(code) {
            out.push_str(code);
        }
        i += taken;
    }
    out
}

/// Near enough to ask whether it was meant.
pub const NEAR: u32 = 60;
/// Near enough for a name to be taken for it where little else says so.
pub const CLOSE: u32 = 80;
/// It sounds the same.
pub const SAME: u32 = 90;

fn share(a: &str, b: &str) -> u32 {
    let longest = a.chars().count().max(b.chars().count()).max(1);
    let same = longest - distance(a, b).min(longest);
    u32::try_from(same * 100 / longest).unwrap_or_default()
}

/// How alike two names without spaces are, out of 100: their letters and,
/// where it tells anything, their sound.
pub fn alikeness(heard: &str, name: &str) -> u32 {
    if heard.is_empty() || name.is_empty() {
        return 0;
    }
    let letters = share(heard, name);
    let (a, b) = (sound(heard), sound(name));
    let both = if a.len() < 3 || b.len() < 3 { letters } else { letters.midpoint(share(&a, &b)) };
    // "Supercode" for "Super": more was heard than the name has.
    if name.chars().count() >= 4 && heard.starts_with(name) { both.max(NEAR + 10) } else { both }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misheard_name_is_near_its_own_and_far_from_the_others() {
        for (heard, name, least) in [
            ("supercode", "superclaude", NEAR),
            ("supercode", "super", NEAR),
            ("supercloud", "superclaude", SAME),
            ("supeclod", "superclaude", NEAR),
            ("overload", "overlord", CLOSE),
            ("rome", "home", NEAR),
            ("tombodesk", "tonbodesk", SAME),
        ] {
            let got = alikeness(heard, name);
            assert!(got >= least, "{heard} / {name}: {got}");
        }
        for (heard, name) in [
            ("supercode", "overlord"),
            ("darkmode", "work"),
            ("darkmode", "home"),
            ("banana", "nova"),
            ("english", "home"),
        ] {
            let got = alikeness(heard, name);
            assert!(got < NEAR, "{heard} / {name}: {got}");
        }
    }
}
