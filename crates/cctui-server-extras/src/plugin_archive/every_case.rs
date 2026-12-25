//! Every name of up to four parts, every two entries of every kind, every folder layout and every
//! flipped bit of an archive.

use super::test_support::tgz;
use super::*;
use flate2::Compression;
use flate2::write::GzEncoder;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// An archive of `(name, type byte, claimed size, data)`, names and sizes written as they are.
fn packed(entries: &[(&str, u8, usize, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, kind, size, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::new(*kind));
        header.set_size(*size as u64);
        header.set_mode(0o644);
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        builder.append(&header, *data).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// A name passes only when each of its parts is a plain word, after at most one leading `./`.
/// Every name of up to four of eleven parts; up to three also in a real archive.
#[test]
fn a_name_with_any_odd_part_is_refused() {
    const PARTS: [(&str, bool); 11] = [
        ("web", true),
        ("é", true),
        ("a b..", true),
        ("SKILL.md", true),
        ("", false),
        (".", false),
        ("..", false),
        (".x", false),
        ("...", false),
        ("..\\x", false),
        ("C:\\", false),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 1..=4_u32 {
        for number in 0..PARTS.len().pow(len) {
            let mut left = number;
            let mut parts = Vec::new();
            for _ in 0..len {
                parts.push(PARTS[left % PARTS.len()]);
                left /= PARTS.len();
            }
            let name = parts.iter().map(|part| part.0).collect::<Vec<_>>().join("/");
            if parts.len() > 1 && parts[0].0 == "." {
                parts.remove(0);
            }
            let plain = parts.iter().map(|part| part.0).collect::<Vec<_>>().join("/");
            let want = parts.iter().all(|part| part.1).then_some(plain);
            cases += 1;
            if normalize_entry(&name) != want {
                wrong.push(format!("{name:?}: {:?}", normalize_entry(&name)));
            }
            if len > 3 {
                continue;
            }
            let got = extract(&tgz(&[("plugin.json", b"{}"), (&name, b"x")]));
            let right = match (&got, &want) {
                (Ok(got), Some(want)) => got.files.get(want).is_some_and(|data| data == b"x"),
                (Err(ArchiveError::BadPath(_)), None) => true,
                _ => false,
            };
            if !right {
                wrong.push(format!("archive with {name:?}: {got:?}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// Only files and folders pass, no name with two contents, no file where another needs a folder.
/// Every one, two and three of the entries below, after the manifest.
#[test]
fn an_archive_is_taken_whole_or_refused() {
    const FILES: [(&str, &[u8]); 6] =
        [("a", b"1"), ("a/b", b"2"), ("./a", b"3"), ("b", b""), ("a/b/c", b"4"), ("ab", b"5")];
    const FOLDER: u8 = b'5';
    let mut entries: Vec<(&str, u8, &[u8])> =
        FILES.iter().map(|(name, data)| (*name, b'0', *data)).collect();
    entries.push(("dir/", FOLDER, b""));
    entries.extend(b"123467Sg".map(|k| ("odd", k, &b""[..])));
    let mut cases = 0;
    let mut wrong = Vec::new();
    let count = entries.len();
    for number in 0..count.pow(3) {
        let picked = [number / count / count, number / count % count, number % count];
        let picked = picked.map(|i| entries[i]);
        let mut all = vec![("plugin.json", b'0', 2, &b"{}"[..])];
        all.extend(picked.iter().map(|(name, kind, data)| (*name, *kind, data.len(), *data)));
        let mut want = BTreeMap::new();
        let mut fits = true;
        for (name, kind, _, data) in &all {
            let name = name.trim_start_matches("./");
            match *kind {
                b'0' => {
                    let first = want.insert(name.to_owned(), data.to_vec());
                    fits &= first.is_none_or(|first| first == *data);
                }
                FOLDER => {}
                _ => fits = false,
            }
        }
        fits &= !want.keys().any(|name| {
            name.rsplit_once('/').is_some_and(|(above, _)| {
                want.contains_key(above) || above == "a/b" && want.contains_key("a")
            })
        });
        cases += 1;
        let got = extract(&packed(&all)).ok().map(|got| got.files);
        if got != fits.then_some(want) {
            wrong.push(format!("{picked:?}: {got:?}"));
        }
    }
    searched(cases, &wrong);
}

/// The manifest is at the root, or in the one folder that holds every file. Every selection of
/// seven names.
#[test]
fn a_manifest_belongs_to_everything_in_the_archive() {
    const NAMES: [&str; 7] =
        ["plugin.json", "a/plugin.json", "a/x", "a/b/plugin.json", "b/plugin.json", "b/x", "x"];
    let mut wrong = Vec::new();
    for picked in 0..(1_usize << NAMES.len()) {
        let names: Vec<&str> =
            (0..NAMES.len()).filter(|i| (picked >> i) & 1 == 1).map(|i| NAMES[i]).collect();
        let entries: Vec<(&str, &[u8])> =
            names.iter().map(|name| (*name, name.as_bytes())).collect();
        let only = ["a", "b"].into_iter().find(|top| {
            names.contains(&format!("{top}/plugin.json").as_str())
                && names.iter().all(|name| name.split('/').next() == Some(top))
        });
        let want = if names.contains(&"plugin.json") {
            Some((None, names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>()))
        } else {
            only.map(|top| {
                let inner = names.iter().map(|n| n[2..].to_owned()).collect::<Vec<_>>();
                (Some(top.to_owned()), inner)
            })
        };
        let want = want.map(|(folder, mut names)| {
            names.sort();
            (folder, names)
        });
        let got = extract(&tgz(&entries)).ok();
        let got = got.map(|got| (got.folder, got.files.into_keys().collect::<Vec<_>>()));
        if got != want {
            wrong.push(format!("{names:?}: {got:?}"));
        }
    }
    searched(1 << NAMES.len(), &wrong);
}

/// One flipped bit, or an end cut off, never changes what is installed: the archive is refused, or
/// the bit meant nothing.
#[test]
fn a_damaged_archive_is_refused() {
    let whole = tgz(&[("d/plugin.json", b"{\"id\":\"d\"}"), ("d/web/x.js", b"export default 1;")]);
    let right = extract(&whole).unwrap().files;
    let mut cases = 0;
    let mut wrong = Vec::new();
    for at in 0..whole.len() {
        cases += 9;
        if extract(&whole[..at]).is_ok() {
            wrong.push(format!("cut at {at} of {}", whole.len()));
        }
        for bit in 0..8 {
            let mut flipped = whole.clone();
            flipped[at] ^= 1 << bit;
            if extract(&flipped).is_ok_and(|got| got.files != right) {
                wrong.push(format!("byte {at}, bit {bit}"));
            }
        }
    }
    searched(cases, &wrong);
}

/// A pax record `length key=value`, for lengths of two digits.
fn pax(key: &str, value: &str) -> String {
    let rest = format!(" {key}={value}\n");
    format!("{}{rest}", rest.len() + 2)
}

/// The name and size that count are those of the extension in front of an entry, and a size that
/// does not fit the data is refused.
#[test]
fn an_extension_cannot_hide_a_name_or_a_size() {
    let block = [b'x'; 600];
    let named = |name: &str| {
        let record = pax("path", name);
        let long = format!("{name}\0");
        [
            packed(&[
                ("plugin.json", b'0', 2, b"{}"),
                ("ext", b'x', record.len(), record.as_bytes()),
                ("web/ok", b'0', 1, b"1"),
            ]),
            packed(&[
                ("plugin.json", b'0', 2, b"{}"),
                ("ext", b'L', long.len(), long.as_bytes()),
                ("web/ok", b'0', 1, b"1"),
            ]),
        ]
    };
    for archive in named("web/longer") {
        assert_eq!(extract(&archive).unwrap().files["web/longer"], b"1");
    }
    for name in ["../evil.js", "/etc/passwd", "web/../../x", "web/.hidden"] {
        for archive in named(name) {
            assert_eq!(extract(&archive).unwrap_err(), ArchiveError::BadPath(name.to_owned()));
        }
    }
    let size = pax("size", "99999");
    for archive in [
        packed(&[("plugin.json", b'0', 5_000, &block)]),
        packed(&[("plugin.json", b'0', 0, &block)]),
        packed(&[("ext", b'x', size.len(), size.as_bytes()), ("plugin.json", b'0', 600, &block)]),
        packed(&[("plugin.json", b'0', MAX_EXTRACTED_BYTES + 1, &block)]),
    ] {
        assert!(extract(&archive).is_err());
    }
}

/// `MAX_ENTRIES` entries pass, one more does not; folders count too.
#[test]
fn the_last_allowed_entry_is_allowed() {
    for kind in *b"05" {
        for (count, fits) in
            [(MAX_ENTRIES - 1, true), (MAX_ENTRIES, true), (MAX_ENTRIES + 1, false)]
        {
            let names: Vec<String> = (1..count).map(|i| format!("web/{i}")).collect();
            let mut entries = vec![("plugin.json", b'0', 2, &b"{}"[..])];
            entries.extend(names.iter().map(|name| (name.as_str(), kind, 0, &b""[..])));
            assert_eq!(extract(&packed(&entries)).is_ok(), fits, "{count}");
        }
    }
}
