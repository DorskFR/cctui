//! A payload sent in chunks arrives whole and once, however the chunks come, or it is asked for
//! again; the memory it takes on the way is bounded.

use super::*;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// An answer as one comparable word: the ack, the payload, or a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Said {
    Ack(Option<u32>),
    Whole(Vec<u8>),
    Again,
}

fn said(answer: Accept) -> Said {
    match answer {
        Accept::Pending(ack) => Said::Ack(ack),
        Accept::Complete(payload) => Said::Whole(payload),
        Accept::Restart => Said::Again,
    }
}

/// The frames of a payload put together again are the payload: every chunk full but the last, in
/// order, under the hash of the whole. Lengths at, one over and one below the first chunk borders.
#[test]
fn a_split_payload_is_whole() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for borders in 0..4_usize {
        for length in
            [borders * CHUNK_SIZE, borders * CHUNK_SIZE + 1, (borders + 1) * CHUNK_SIZE - 1]
        {
            cases += 1;
            let payload: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            let hash = transfer_id(&payload);
            let frames = split(&payload).unwrap_or_default();
            let mut joined = Vec::new();
            let mut right = frames.is_empty() == (length <= 256 * 1024);
            for (at, frame) in frames.iter().enumerate() {
                let DaemonFrameUp::Chunk {
                    transfer_id: id,
                    chunk_index,
                    total_chunks,
                    data,
                    codec,
                } = frame
                else {
                    right = false;
                    continue;
                };
                let part = BASE64.decode(data).unwrap();
                right &= *id == hash && codec.is_none();
                right &= *chunk_index as usize == at && *total_chunks as usize == frames.len();
                right &= !part.is_empty() && (part.len() == CHUNK_SIZE || at + 1 == frames.len());
                joined.extend(part);
            }
            if !right || (!frames.is_empty() && joined != payload) {
                wrong.push(format!("{length} bytes in {} frames", frames.len()));
            }
        }
    }
    let beyond = chunk_frame("id", b"ab", 1, 1, Some("zstd"));
    let DaemonFrameUp::Chunk { data, codec, .. } = beyond else { panic!("no chunk") };
    assert_eq!((data.as_str(), codec.as_deref()), ("", Some("zstd")));
    searched(cases + 1, &wrong);
}

/// What a chunk of a transfer says, and what one sent wrongly does.
#[derive(Debug, Clone, Copy)]
enum Sent {
    /// The transfer, and which of its chunks.
    Good(usize, u32),
    /// The same transfer with another number of chunks: it is dropped.
    OtherLength,
    /// Not base64, or past the end: nothing changes.
    Garbage,
    PastTheEnd,
}

/// Two transfers of three and two chunks, one chunk of them empty.
const PARTS: [&[&[u8]]; 2] = [&[b"ab", b"", "é🎉".as_bytes()], &[b"x", b"yz"]];
const SENT: [Sent; 8] = [
    Sent::Good(0, 0),
    Sent::Good(0, 1),
    Sent::Good(0, 2),
    Sent::Good(1, 0),
    Sent::Good(1, 1),
    Sent::OtherLength,
    Sent::Garbage,
    Sent::PastTheEnd,
];

/// Feeds `sent` and compares each answer with the chunks known to have come.
fn follow(sent: &[Sent]) -> Result<(), String> {
    let mut server = Reassembler::new(usize::MAX);
    let mut come = [[false; 3], [false, false, true]];
    let none = come;
    for (at, one) in sent.iter().enumerate() {
        let (answer, want) = match *one {
            Sent::Good(which, index) => {
                let parts = PARTS[which];
                let data = BASE64.encode(parts[index as usize]);
                let total = if which == 0 { 3 } else { 2 };
                come[which][index as usize] = true;
                let want = if come[which] == [true; 3] {
                    come[which] = none[which];
                    Said::Whole(parts.concat())
                } else {
                    let first_gap = come[which].iter().zip(0_u32..).find(|(got, _)| !**got);
                    Said::Ack(first_gap.and_then(|(_, gap)| gap.checked_sub(1)))
                };
                (server.accept(["a", "b"][which], index, total, &data), want)
            }
            Sent::OtherLength => {
                let known = come[0] != none[0];
                come[0] = none[0];
                if !known {
                    // It would begin a transfer of its own.
                    continue;
                }
                (server.accept("a", 0, 2, "YWI="), Said::Again)
            }
            Sent::Garbage => (server.accept("a", 0, 3, "é"), Said::Again),
            Sent::PastTheEnd => (server.accept("a", 3, 3, "YWI="), Said::Again),
        };
        let answer = said(answer);
        let open = come.iter().zip(none).filter(|(now, before)| *now != before).count();
        if answer != want || server.len() != open || server.is_empty() != (open == 0) {
            return Err(format!("{:?}: {answer:?}, not {want:?}", &sent[..=at]));
        }
    }
    Ok(())
}

/// The ack is the last chunk before the first gap; the payload comes once, with the chunk that
/// closes the last gap, byte for byte; a wrong chunk asks for a restart and leaves the other
/// transfer alone. Every row of five out of eight frames of two transfers.
#[test]
fn chunks_in_any_order_give_the_payload_once() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for number in 0..8_usize.pow(5) {
        cases += 1;
        let sent: Vec<Sent> = (0..5).map(|place| SENT[number / 8_usize.pow(place) % 8]).collect();
        wrong.extend(follow(&sent).err());
    }
    searched(cases, &wrong);
}

/// A transfer may hold as many bytes as the bound and not one more, counting a chunk sent again
/// once; one over it is dropped. Every two of five sizes, in both orders, the first sent twice.
#[test]
fn a_transfer_stays_within_its_bound() {
    let bound = CHUNK_SIZE + 1;
    let sizes = [0, 1, CHUNK_SIZE, CHUNK_SIZE + 1, CHUNK_SIZE + 2];
    let data = sizes.map(|size| BASE64.encode(vec![7_u8; size]));
    let mut cases = 0;
    let mut wrong = Vec::new();
    for (a, first) in sizes.iter().zip(&data) {
        for (b, second) in sizes.iter().zip(&data) {
            for (one, other) in [(0, 1), (1, 0)] {
                cases += 1;
                let mut server = Reassembler::new(bound);
                let fits = *a <= bound;
                let ack = if one == 0 { Some(0) } else { None };
                let start = if fits { Said::Ack(ack) } else { Said::Again };
                let mut right = said(server.accept("t", one, 2, first)) == start;
                right &= said(server.accept("t", one, 2, first)) == start;
                right &= server.len() == usize::from(fits);
                if fits {
                    let end = said(server.accept("t", other, 2, second));
                    let whole = Said::Whole(vec![7; a + b]);
                    right &= end == if a + b <= bound { whole } else { Said::Again };
                    right &= server.is_empty();
                }
                if !right {
                    wrong.push(format!("{a} and {b} bytes, chunk {one} first"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// All transfers together hold at most twice the bound: the one that goes over it is dropped, the
/// others stay. Two full ones and a third of 0, 1 or 2 bytes, with 0 or 1 byte left free.
#[test]
fn all_transfers_stay_within_twice_the_bound() {
    let bound = CHUNK_SIZE + 1;
    let encoded = |size: usize| BASE64.encode(vec![7_u8; size]);
    let mut wrong = Vec::new();
    for free in [0, 1] {
        for more in [0, 1, 2] {
            let mut server = Reassembler::new(bound);
            for (id, size) in [("a", bound), ("b", bound - free)] {
                assert_eq!(said(server.accept(id, 0, 2, &encoded(size))), Said::Ack(Some(0)));
            }
            let got = said(server.accept("c", 0, 2, &encoded(more)));
            let fits = more <= free;
            let want = if fits { Said::Ack(Some(0)) } else { Said::Again };
            if got != want || server.len() != 2 + usize::from(fits) {
                wrong.push(format!("{more} bytes with {free} free: {got:?}"));
            }
        }
    }
    searched(6, &wrong);
}

/// The number of chunks is bounded by the bytes that may come and by 65,536, checked before any
/// memory is taken. Both sides of the limit, and none, for five bounds.
#[test]
fn the_number_of_chunks_is_bounded() {
    let mut wrong = Vec::new();
    for (bound, most) in [
        (0, 1),
        (CHUNK_SIZE, 1),
        (CHUNK_SIZE + 1, 2),
        (64 * 1024 * 1024, 256),
        (usize::MAX, 65_536),
    ] {
        for (total, fits) in [(most, true), (most + 1, false), (u32::MAX, false), (0, false)] {
            let mut server = Reassembler::new(bound);
            let got = said(server.accept("t", total.saturating_sub(1), total, ""));
            if (got == Said::Again) == fits || server.len() != usize::from(fits && total > 1) {
                wrong.push(format!("{total} chunks within {bound} bytes: {got:?}"));
            }
        }
    }
    searched(20, &wrong);
}

/// Eight transfers are kept; the ninth takes the place of the oldest, whatever came last for it.
/// Each of the eight touched again before the ninth comes.
#[test]
fn the_oldest_transfer_gives_way() {
    let mut wrong = Vec::new();
    for touched in 0..8 {
        let mut server = Reassembler::new(usize::MAX);
        for id in 0..8 {
            let _ = server.accept(&id.to_string(), 0, 3, "");
            std::thread::sleep(Duration::from_micros(50));
        }
        let _ = server.accept(&touched.to_string(), 1, 3, "");
        let _ = server.accept("new", 0, 3, "");
        let mut kept: Vec<&str> = server.transfers.keys().map(String::as_str).collect();
        kept.sort_unstable();
        if kept != ["1", "2", "3", "4", "5", "6", "7", "new"] {
            wrong.push(format!("{touched} touched: {kept:?}"));
        }
    }
    searched(8, &wrong);
}

/// Only a transfer that nothing came for is dropped for its age, however long the whole takes.
/// Both began two minutes ago; one got a chunk just now.
#[test]
fn a_slow_transfer_is_not_a_stale_one() {
    let mut server = Reassembler::new(usize::MAX);
    let ago = Instant::now().checked_sub(Duration::from_mins(2)).expect("up for two minutes");
    for id in ["slow", "stale"] {
        let _ = server.accept(id, 0, 3, "YQ==");
        let partial = server.transfers.get_mut(id).unwrap();
        (partial.created, partial.touched) = (ago, ago);
    }
    let _ = server.accept("slow", 1, 3, "YQ==");
    server.evict_older_than(Duration::from_mins(1));
    assert_eq!(server.transfers.keys().collect::<Vec<_>>(), ["slow"]);
    let end = said(server.accept("slow", 2, 3, "YQ=="));
    assert_eq!(end, Said::Whole(b"aaa".to_vec()));
    searched(2, &[]);
}

/// A new connection has a new, empty reassembler: a transfer that goes on from its last ack there
/// is never whole and never acked, so the sender must begin at chunk 0. Every place to go on from
/// in a transfer of four chunks.
#[test]
fn a_new_connection_needs_every_chunk() {
    for from in 0..4 {
        let mut server = Reassembler::new(usize::MAX);
        let answers: Vec<Said> =
            (from..4).map(|index| said(server.accept("t", index, 4, "YQ=="))).collect();
        let want = if from == 0 { Said::Whole(b"aaaa".to_vec()) } else { Said::Ack(None) };
        assert_eq!(answers.last(), Some(&want), "from {from}");
    }
    searched(4, &[]);
}
