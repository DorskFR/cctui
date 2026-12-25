//! Every order of the parts of a `ClientHello` and of an HTTP head, every cut and every wrong
//! length: the name read here is the one the server behind the proxy reads, or none.

use super::*;

const GOOD: &str = "good.example";
const EVIL: &str = "evil.example";

fn sequences<T: Copy>(blocks: &[T], most: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut from = 0;
    for _ in 0..most {
        let last = all[from..].to_vec();
        from = all.len();
        for sequence in &last {
            for block in blocks {
                let mut next = sequence.clone();
                next.push(*block);
                all.push(next);
            }
        }
    }
    all
}

fn report(cases: usize, wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(10).collect();
    assert!(wrong.is_empty(), "{} of {cases} wrong: {first:#?}", wrong.len());
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// `data` behind its length in two bytes.
fn sized(data: &[u8]) -> Vec<u8> {
    [(data.len() as u16).to_be_bytes().as_slice(), data].concat()
}

fn extension(kind: u16, data: &[u8]) -> Vec<u8> {
    [kind.to_be_bytes().to_vec(), sized(data)].concat()
}

/// What the `server_name` extension holds: names, each with its type.
fn names(list: &[(u8, &[u8])]) -> Vec<u8> {
    let entries: Vec<u8> =
        list.iter().flat_map(|(kind, name)| [vec![*kind], sized(name)].concat()).collect();
    sized(&entries)
}

/// The handshake message of a `ClientHello` with a session id of 32 bytes.
fn handshake(extensions: &[u8]) -> Vec<u8> {
    let mut body = vec![3_u8, 3];
    body.extend([0x77; 32]);
    body.push(32);
    body.extend([0x77; 32]);
    body.extend(sized(&[0x13, 0x01, 0x13, 0x05]));
    body.extend([1, 0]);
    body.extend(sized(extensions));
    let len = (body.len() as u32).to_be_bytes();
    [&[1][..], &len[1..], body.as_slice()].concat()
}

fn record(fragment: &[u8]) -> Vec<u8> {
    [&[0x16, 3, 1][..], sized(fragment).as_slice()].concat()
}

#[derive(Clone, Copy)]
enum Holds {
    Nothing,
    Name(&'static str),
    Unclear,
}

/// Up to four extensions in every order: the name of the one `server_name`, and none when there
/// are two, or when it holds two names, no name, no text or more than it says.
#[test]
fn the_name_is_the_only_one_a_hello_carries() {
    let server_name = |list: &[(u8, &[u8])]| extension(0, &names(list));
    let (good, evil) = (GOOD.as_bytes(), EVIL.as_bytes());
    let blocks = [
        (server_name(&[(0, good)]), Holds::Name(GOOD)),
        (server_name(&[(0, evil)]), Holds::Name(EVIL)),
        (server_name(&[(1, evil), (0, good)]), Holds::Name(GOOD)),
        (server_name(&[(1, evil)]), Holds::Unclear),
        (server_name(&[(0, good), (0, evil)]), Holds::Unclear),
        (extension(0, &[names(&[(0, good)]), vec![0]].concat()), Holds::Unclear),
        (server_name(&[(0, &b"good\xff"[..])]), Holds::Unclear),
        (extension(0x0a00, &names(&[(0, evil)])), Holds::Nothing),
        (extension(0x0017, &[]), Holds::Nothing),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for chosen in sequences(&blocks.iter().collect::<Vec<_>>(), 4) {
        let mut found = Vec::new();
        for (_, holds) in &chosen {
            match holds {
                Holds::Nothing => {}
                Holds::Name(name) => found.push(Some(*name)),
                Holds::Unclear => found.push(None),
            }
        }
        let want = if let [only] = found.as_slice() { *only } else { None };
        let extensions: Vec<u8> = chosen.iter().flat_map(|(bytes, _)| bytes.clone()).collect();
        let hello = record(&handshake(&extensions));
        cases += 1;
        let got = extract_sni(&hello);
        if got.as_deref() != want {
            wrong.push(format!("{found:?}: {got:?}, {}", hello.escape_ascii()));
        }
    }
    report(cases, &wrong);
}

/// A hello of any size is read when whole, with anything behind it, and not when cut. Spread over
/// two records at any place it gives the server's name or none: a server leaves the second
/// record's header out.
#[test]
fn a_hello_in_pieces_gives_no_other_name() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in (1..=60).chain(250..=260).chain([1000, 5000]) {
        let name = "é.x".repeat(len).chars().take(len).collect::<String>();
        let hello = record(&handshake(&extension(0, &names(&[(0, name.as_bytes())]))));
        for more in [&[][..], &[0x17][..], &[0; 300][..], hello.as_slice()] {
            cases += 1;
            if extract_sni(&[hello.as_slice(), more].concat()) != Some(name.clone()) {
                wrong.push(format!("a name of {len} letters with {} bytes behind", more.len()));
            }
        }
        for cut in (0..hello.len()).filter(|cut| len <= 60 || cut % 97 == 0) {
            cases += 1;
            if extract_sni(&hello[..cut]).is_some() {
                wrong.push(format!("a name of {len} letters, cut at {cut}"));
            }
        }
    }
    // The server reads: an unknown extension, evil, an unknown extension. A reader that takes a
    // record header for the first one's data goes on inside it, jumps over evil and finds good.
    let real = extension(0, &names(&[(0, EVIL.as_bytes())]));
    let [high, low] = (real.len() as u16 + 5).to_be_bytes();
    let lure = [extension(0, &names(&[(0, GOOD.as_bytes())])), vec![0; 5]].concat();
    let extensions =
        [extension(0x1234, &[0x56, 0x78, high, low, 0]), real, extension(0x2345, &lure)].concat();
    let message = handshake(&extensions);
    for cut in 0..=message.len() {
        let (one, two) = message.split_at(cut);
        cases += 1;
        let got = extract_sni(&[record(one), record(two)].concat());
        if got.as_deref().is_some_and(|name| name != EVIL) {
            wrong.push(format!("records cut at {cut}: {got:?}"));
        }
    }
    report(cases, &wrong);
}

/// Every length in a hello set to every other value up to 300, and both type bytes to every other
/// value: no name. A length before the extensions may also leave the name as it is.
#[test]
fn a_wrong_length_gives_no_name() {
    let name = "example.com";
    let extensions =
        [extension(0x002b, &[0x77; 3]), extension(0, &names(&[(0, name.as_bytes())]))].concat();
    let hello = record(&handshake(&extensions));
    assert_eq!(hello.len(), 113);
    // Where the field is, its size, and whether the name may survive.
    let fields = [
        ("record type", 0, 1, false),
        ("record", 3, 2, false),
        ("message type", 5, 1, false),
        ("message", 6, 3, false),
        ("session id", 43, 1, true),
        ("ciphers", 76, 2, true),
        ("compression", 82, 1, true),
        ("extensions", 84, 2, false),
        ("first extension", 88, 2, false),
        ("server_name", 95, 2, false),
        ("names", 97, 2, false),
        ("name", 100, 2, false),
    ];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (field, at, size, may_stay) in fields {
        for value in (0..=300_u32).chain([0xffff]) {
            let whole = value.to_be_bytes();
            let bytes = &whole[4 - size..];
            if (size == 1 && value > 255) || hello[at..at + size] == *bytes {
                continue;
            }
            let mut changed = hello.clone();
            changed[at..at + size].copy_from_slice(bytes);
            cases += 1;
            let got = extract_sni(&changed);
            if got.as_ref().is_some_and(|got| !may_stay || got != name) {
                wrong.push(format!("{field} {value}: {got:?}"));
            }
        }
    }
    report(cases, &wrong);
}

/// Header lines, and the host each names.
const LINES: [(&str, Option<&str>); 12] = [
    ("Host: a.example", Some("a.example")),
    ("hOsT:  b.example:80 ", Some("b.example")),
    ("HOST:\tc.example\t", Some("c.example")),
    ("Host: [2001:db8::1]", Some("[2001:db8::1]")),
    ("Host: [2001:db8::1]:8080", Some("[2001:db8::1]")),
    ("Accept: */*", None),
    ("X-Host: z.example", None),
    ("Hostile: z.example", None),
    ("Host : z.example", None),
    ("abcdé: z.example", None),
    ("日本: z.example", None),
    ("", None),
];

/// Up to three header lines in every order: the first `Host` before the blank line, without its
/// port. Two of them are refused later, by `http1::prepare`.
#[test]
fn the_host_is_the_first_one_in_the_head() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for lines in sequences(&LINES, 3) {
        let want =
            lines.iter().take_while(|(line, _)| !line.is_empty()).find_map(|(_, host)| *host);
        for start in ["GET / HTTP/1.1", "POST /é?Host:x HTTP/1.0"] {
            for end in ["\r\n", "\n"] {
                let mut head = format!("{start}{end}");
                for (line, _) in &lines {
                    head.push_str(line);
                    head.push_str(end);
                }
                head.push_str(end);
                head.push_str("Host: body.example\n");
                cases += 1;
                let got = extract_http_host(head.as_bytes());
                if got.as_deref() != want {
                    wrong.push(format!("{head:?}: {got:?}"));
                }
            }
        }
    }
    report(cases, &wrong);
}

/// A head cut anywhere names its host or none, never the part of it that has arrived. Only the
/// nine methods, in capitals and with one space behind, start a head.
#[test]
fn a_cut_head_gives_no_other_host() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for host in ["shop.example.com", "x.é", "[2001:db8::1]"] {
        for port in ["", ":8443"] {
            let head = format!("GET / HTTP/1.1\r\nA: é\r\nHost: {host}{port}\r\nB: y\r\n\r\n");
            for cut in 0..=head.len() {
                cases += 1;
                let got = extract_http_host(&head.as_bytes()[..cut]);
                let unlike = got.as_deref().is_some_and(|got| got != host);
                if unlike || (cut == head.len() && got.is_none()) {
                    wrong.push(format!("{host}{port} cut at {cut}: {got:?}"));
                }
            }
        }
    }
    for (methods, is_http) in [
        ("GET,POST,PUT,HEAD,DELETE,PATCH,OPTIONS,CONNECT,TRACE", true),
        ("get,GE,GETS,POSTS,XGET,PUTT, GET,\r\nGET,\u{16}\u{3}\u{1},SSH-2.0,PRI,", false),
    ] {
        for method in methods.split(',') {
            let head = format!("{method} / HTTP/1.1\r\nHost: a.example\r\n\r\n");
            cases += 1;
            if extract_http_host(head.as_bytes()).is_some() != is_http {
                wrong.push(format!("method {method:?}"));
            }
        }
    }
    report(cases, &wrong);
}
