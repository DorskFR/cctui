use super::*;

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Each phase keeps its name in the database and on the wire, three of them end a run, one is a
/// success. A name nobody knows is a failure. Bound: all six phases, and names close to theirs.
#[test]
fn phases_keep_their_names_and_only_one_is_a_success() {
    use UpdateHookPhase::{Failed, RolledBack, RollingBack, Running, Succeeded, Verifying};
    for (phase, name, ends) in [
        (Running, "running", false),
        (Verifying, "verifying", false),
        (Succeeded, "succeeded", true),
        (RollingBack, "rolling_back", false),
        (RolledBack, "rolled_back", true),
        (Failed, "failed", true),
    ] {
        assert_eq!((phase.as_str(), phase.is_terminal()), (name, ends));
        assert_eq!(phase.is_success(), name == "succeeded");
        assert_eq!(serde_json::to_value(phase).unwrap(), name);
        assert_eq!(UpdateHookPhase::from_str_lossy(name), phase);
        for near in [name.to_uppercase(), format!("{name} "), name[1..].to_owned()] {
            assert_eq!(UpdateHookPhase::from_str_lossy(&near), Failed, "{near:?}");
        }
    }
    assert_eq!(UpdateHookPhase::from_str_lossy(""), Failed);
    searched(6 * 4 + 1);
}

/// A tail is the whole text up to the cap; above it, a mark and the longest end that fits without
/// splitting a character. Bound: characters of one to four bytes, every length from 5 bytes below
/// the cap of 8 KiB to 5 above, and every place the cut can fall in a character.
#[test]
fn a_tail_is_the_longest_whole_end_that_fits() {
    assert_eq!(OUTPUT_TAIL_BYTES, 8_192);
    let mut cases = 0;
    for c in ['e', 'é', '€', '𝄞'] {
        for trail in 0..4 {
            for extra in 0..=10 {
                cases += 1;
                let count = (OUTPUT_TAIL_BYTES - 5 + extra) / c.len_utf8();
                let text = c.to_string().repeat(count) + &"x".repeat(trail);
                if text.len() <= OUTPUT_TAIL_BYTES {
                    assert_eq!(tail(&text), text);
                    continue;
                }
                let ends = text.char_indices().map(|(at, _)| &text[at..]);
                let longest = ends.into_iter().find(|end| end.len() <= OUTPUT_TAIL_BYTES);
                assert_eq!(tail(&text).strip_prefix("…\n"), longest, "{c} {trail} {extra}");
            }
        }
    }
    searched(cases);
}
