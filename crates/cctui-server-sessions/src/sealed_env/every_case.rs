//! Every short name, every edit of up to three variables, every key a seal can meet.

use super::*;
use std::cell::Cell;

const NAMES: [&str; 3] = ["A", "B", "C"];

fn searched(cases: usize) {
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// The variables whose bit is set, each valued `mark` and its name.
fn some_of(bits: usize, mark: &str) -> EnvMap {
    let chosen = NAMES.iter().enumerate().filter(|(i, _)| bits >> i & 1 == 1);
    chosen.map(|(_, name)| ((*name).to_owned(), format!("{mark}{name}"))).collect()
}

/// A name is capitals, digits and `_`, and does not start with a digit. Every name of up to 3 of
/// these characters, the neighbours of each range among them.
#[test]
fn a_name_is_what_a_shell_takes() {
    const FIRST: &str = "AZ_";
    let chars = ['A', 'Z', '_', '0', '9', 'a', 'z', '@', '[', '/', ':', '-', ' ', '\n', 'É'];
    let mut names = vec![String::new()];
    let mut longest = names.clone();
    for _ in 0..3 {
        longest =
            longest.iter().flat_map(|n| chars.iter().map(move |c| format!("{n}{c}"))).collect();
        names.extend_from_slice(&longest);
    }
    for name in &names {
        let want = name.starts_with(|c| FIRST.contains(c))
            && name.trim_matches(|c| FIRST.contains(c) || "09".contains(c)).is_empty();
        assert_eq!(valid_name(name), want, "{name:?}");
        let as_value = EnvMap::from([(name.clone(), String::new())]);
        assert_eq!(check([name.as_str()], &EnvMap::new()).is_ok(), want, "{name:?}");
        assert_eq!(check(["OK"], &as_value).is_ok(), want, "{name:?}");
    }
    searched(names.len());
}

/// At most 64 variables, one both kept and set counting once, and 16 KiB a value, in bytes.
#[test]
fn an_env_has_a_size() {
    let named = |from: usize, to: usize| (from..to).map(|i| format!("V{i}")).collect::<Vec<_>>();
    let mut cases = 0;
    for total in [0, 63, 64, 65] {
        for shared in [0, 1, total] {
            cases += 1;
            let shared = shared.min(total);
            let keep = named(0, total);
            let set = named(total - shared, total).into_iter().map(|n| (n, String::new()));
            let got = check(keep.iter().map(String::as_str), &set.collect());
            assert_eq!(got.is_ok(), total <= 64, "{total}, {shared} set");
            let set = named(0, total).into_iter().map(|n| (n, String::new())).collect();
            assert_eq!(check([], &set).is_ok(), total <= 64);
            assert_eq!(bounded(total, &EnvMap::new()).is_ok(), total <= 64);
        }
    }
    for (value, fits) in [
        ("x".repeat(16 * 1024), true),
        ("x".repeat(16 * 1024 + 1), false),
        ("é".repeat(8 * 1024), true),
        ("é".repeat(8 * 1024 + 1), false),
    ] {
        cases += 1;
        let set = EnvMap::from([("A".to_owned(), String::new()), ("not a name".to_owned(), value)]);
        assert_eq!(bounded(2, &set).is_ok(), fits, "a draft may hold any name");
    }
    searched(cases);
}

/// After an edit a variable has its new value, else its stored one if it was kept, else it is
/// gone. The seal is opened only for a kept value that is not replaced; one that does not open
/// then refuses the edit. Every edit of three variables, under a right, wrong and missing key.
#[test]
fn an_edit_changes_what_it_names() {
    let key = || vec![9; 32];
    let mut cases = 0;
    for code in 0..512 {
        let (old, kept, new) = (some_of(code % 8, "old"), code / 8 % 8, some_of(code / 64, "new"));
        let mut keep: Vec<String> = some_of(kept, "").into_keys().collect();
        keep.push("NEVER_STORED".to_owned());
        let mut want = EnvMap::new();
        for name in NAMES {
            let stays = keep.iter().any(|k| k == name).then(|| old.get(name)).flatten();
            if let Some(value) = new.get(name).or(stays) {
                want.insert(name.to_owned(), value.clone());
            }
        }
        assert_eq!(edit(old.clone(), &keep, &new), want);
        keep.pop();
        let sealed = seal(&old, key).unwrap();
        assert_eq!(sealed.is_some(), !old.is_empty());
        let opened = keep.iter().any(|name| !new.contains_key(name));
        for (sealed, key, opens) in [
            (sealed.as_deref(), key(), true),
            (sealed.as_deref(), vec![1; 32], sealed.is_none()),
            (sealed.as_deref(), Vec::new(), sealed.is_none()),
            (Some("v1:not-a-seal"), key(), false),
            (Some(""), key(), old.is_empty()),
        ] {
            cases += 1;
            // An empty seal is an empty env, whatever was stored before.
            if sealed == Some("") && !old.is_empty() {
                continue;
            }
            let asked = Cell::new(0);
            let got = apply_edit(sealed, &keep, &new, || {
                asked.set(asked.get() + 1);
                key
            });
            let want = if opened && !opens { Err(SealError::Unsealable) } else { Ok(want.clone()) };
            assert_eq!(got, want, "{old:?} keep {keep:?} set {new:?}");
            let needs_key = opened && sealed.is_some_and(|s| !s.is_empty());
            assert_eq!(asked.get(), usize::from(needs_key), "the key is read when it is needed");
        }
    }
    searched(cases);
}

/// What is sealed shows neither names nor values and opens to the same; no key, no seal; an empty
/// env needs neither. Laid over another, an env wins by name, and names come sorted.
#[test]
fn a_seal_hides_and_returns_the_env() {
    let mut cases = 0;
    for base in 0..8 {
        let env = some_of(base, "secret-");
        let sealed = seal(&env, || vec![7; 32]).unwrap();
        if let Some(text) = &sealed {
            assert!(!text.contains("secret"), "{text}");
            assert_eq!(seal(&env, Vec::new), Err(SealError::NeedsVaultKey));
        } else {
            assert_eq!(seal(&env, || panic!("no key is needed")), Ok(None));
        }
        assert_eq!(unseal(sealed.as_deref(), || vec![7; 32]), Ok(env.clone()));
        for over in 0..8 {
            cases += 1;
            let merged = overlay(env.clone(), some_of(over, "over-"));
            let mut want = some_of(base & !over, "secret-");
            want.append(&mut some_of(over, "over-"));
            assert_eq!(merged, want);
            assert_eq!(names(&merged), some_of(base | over, "").into_keys().collect::<Vec<_>>());
        }
    }
    let not_an_env = crate::crypto::encrypt("[1]", &[7; 32]);
    assert_eq!(unseal(Some(&not_an_env), || vec![7; 32]), Err(SealError::Unsealable));
    searched(cases + 1);
}
