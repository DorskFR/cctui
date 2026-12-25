//! Every batch of up to three frames, good and bad, by every way a frame can travel, and every
//! order in which the chunks of two transfers can arrive.

use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cctui_proto::compress::zstd_compress;
use serde_json::json;

fn searched(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

fn event(id: &str) -> Value {
    json!({
        "type": "event",
        "adapter_id": "a",
        "event": {"kind": "message", "local_id": id, "payload": {"text": "é 日本 \" \\ \u{0}"}},
    })
}

/// Frames as a daemon sends them, each with what may be read of it.
fn frames() -> Vec<(Value, Option<Value>)> {
    let good = |frame: Value| (frame.clone(), Some(frame));
    let mut newer = event("newer");
    newer["later"] = json!([1]);
    newer["event"]["later"] = json!({"x": true});
    let unknown = json!({"type": "event", "adapter_id": "a", "event": {"kind": "later"}});
    let nested = |frames: Value| json!({"type": "batch", "frames": frames});
    vec![
        good(event("s0")),
        good(event("s1")),
        good(json!({"type": "session_registered", "adapter_id": "a", "local_id": "é"})),
        good(nested(json!([]))),
        (newer, Some(event("newer"))),
        (
            nested(json!([event("s2"), unknown, 7, event("s3")])),
            Some(nested(json!([event("s2"), event("s3")]))),
        ),
        (unknown, None),
        (json!({"type": "event", "event": {"kind": "message", "local_id": 7}}), None),
        (json!({"type": "later"}), None),
        (json!({"type": 7}), None),
        (json!({}), None),
        (json!([event("s4")]), None),
        (Value::Null, None),
    ]
}

fn json_of(frame: DaemonFrameUp) -> Value {
    serde_json::to_value(frame).unwrap()
}

/// `bytes` in two chunks.
fn by_chunks(bytes: &[u8], codec: Option<&str>) -> Option<Value> {
    let (head, tail) = bytes.split_at(bytes.len() / 2);
    let mut reasm = Reassembler::new(MAX_TRANSFER_BYTES);
    let first = handle_chunk(&mut reasm, "t".into(), 0, 2, &STANDARD.encode(head), codec);
    assert!(first.1.is_none());
    handle_chunk(&mut reasm, "t".into(), 1, 2, &STANDARD.encode(tail), codec).1.map(json_of)
}

/// Every frame that can be read arrives, once and in order, whatever stands beside it. Every batch
/// of up to three of 13 frames as text; up to two also compressed, as binary and in chunks.
#[test]
fn a_bad_frame_costs_only_itself() {
    let blocks = frames();
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 0..=3_u32 {
        for number in 0..blocks.len().pow(len) {
            let mut left = number;
            let mut picked = Vec::new();
            for _ in 0..len {
                picked.push(&blocks[left % blocks.len()]);
                left /= blocks.len();
            }
            let sent: Vec<&Value> = picked.iter().map(|block| &block.0).collect();
            let want: Vec<Value> = picked.iter().filter_map(|block| block.1.clone()).collect();
            let bytes = serde_json::to_vec(&json!({"type": "batch", "frames": sent})).unwrap();
            let leaves: Option<Vec<Value>> = parse_frame(&bytes)
                .map(|frame| expand_batch(frame).into_iter().map(json_of).collect());
            cases += 1;
            if leaves.as_ref() != Some(&want) {
                wrong.push(format!("{sent:?}: {leaves:?}"));
            }
            if len > 2 {
                continue;
            }
            let small = zstd_compress(&bytes);
            let whole = Some(json!({"type": "batch", "frames": want}));
            for (way, got) in [
                ("binary", decode_binary_frame(&small).map(json_of)),
                ("text", decode_compressed_frame("zstd", &STANDARD.encode(&small)).map(json_of)),
                ("plain", decode_compressed_frame("", &STANDARD.encode(&bytes)).map(json_of)),
                ("chunks", by_chunks(&bytes, None)),
                ("small chunks", by_chunks(&small, Some("zstd"))),
            ] {
                cases += 1;
                if got != whole {
                    wrong.push(format!("{way} {sent:?}: {got:?}"));
                }
            }
        }
    }
    searched(cases, &wrong);
}

/// A single frame is read or dropped like one in a batch; one that ends early, at any byte, or
/// comes in an unknown codec is dropped.
#[test]
fn a_broken_frame_is_dropped() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    let mut check = |what: String, got: Option<Value>, want: Option<&Value>| {
        cases += 1;
        if got.as_ref() != want {
            wrong.push(format!("{what}: {got:?}"));
        }
    };
    for (sent, want) in frames() {
        let bytes = serde_json::to_vec(&sent).unwrap();
        check(sent.to_string(), parse_frame(&bytes).map(json_of), want.as_ref());
    }
    let bytes = serde_json::to_vec(&json!({"type": "batch", "frames": [event("s0")]})).unwrap();
    let small = zstd_compress(&bytes);
    for at in 0..bytes.len() {
        check(format!("text cut at {at}"), parse_frame(&bytes[..at]).map(json_of), None);
    }
    for at in 0..small.len() {
        let part = &small[..at];
        check(format!("binary cut at {at}"), decode_binary_frame(part).map(json_of), None);
        let text = decode_compressed_frame("zstd", &STANDARD.encode(part));
        check(format!("compressed cut at {at}"), text.map(json_of), None);
        if at > 1 {
            check(format!("chunks cut at {at}"), by_chunks(part, Some("zstd")), None);
        }
    }
    for codec in ["ZSTD", "gzip", "zstd ", "é"] {
        let text = STANDARD.encode(&small);
        check(codec.to_owned(), decode_compressed_frame(codec, &text).map(json_of), None);
        check(codec.to_owned(), by_chunks(&small, Some(codec)), None);
    }
    check("raw as binary".to_owned(), decode_binary_frame(&bytes).map(json_of), None);
    check("not base64".to_owned(), decode_compressed_frame("zstd", "é!").map(json_of), None);
    searched(cases, &wrong);
}

fn acked(ack: DaemonFrameDown) -> (String, Option<u32>) {
    match ack {
        DaemonFrameDown::ChunkAck { transfer_id, highest_contiguous_chunk } => {
            (transfer_id, highest_contiguous_chunk)
        }
        other => panic!("not an ack: {other:?}"),
    }
}

/// Each chunk is answered with the last one before the first gap, and a frame comes out exactly
/// when its last chunk is in. Every arrival of up to five chunks, repeats included, of one frame in
/// two chunks and one in three.
#[test]
fn chunks_may_arrive_in_any_order() {
    let transfers = [("two", 2_usize), ("three", 3)].map(|(id, total)| {
        let frame = event(id);
        let bytes = serde_json::to_vec(&frame).unwrap();
        let size = bytes.len().div_ceil(total);
        let chunks: Vec<String> = bytes.chunks(size).map(|part| STANDARD.encode(part)).collect();
        assert_eq!(chunks.len(), total);
        (id, frame, chunks)
    });
    let arrivals = [(0, 0), (0, 1), (1, 0), (1, 1), (1, 2)];
    let mut cases = 0;
    let mut wrong = Vec::new();
    for len in 1..=5_u32 {
        for number in 0..arrivals.len().pow(len) {
            let mut left = number;
            let mut reasm = Reassembler::new(MAX_TRANSFER_BYTES);
            let mut held = [vec![false; 2], vec![false; 3]];
            let mut order = Vec::new();
            for _ in 0..len {
                let (which, index) = arrivals[left % arrivals.len()];
                left /= arrivals.len();
                order.push((which, index));
                let (id, frame, chunks) = &transfers[which];
                held[which][index] = true;
                let before_gap = held[which].iter().take_while(|here| **here).count();
                let whole = before_gap == chunks.len();
                if whole {
                    held[which].fill(false);
                }
                let (ack, got) = handle_chunk(
                    &mut reasm,
                    (*id).to_owned(),
                    index as u32,
                    chunks.len() as u32,
                    &chunks[index],
                    None,
                );
                let want = ((*id).to_owned(), before_gap.checked_sub(1).map(|last| last as u32));
                let ack = acked(ack);
                let got = got.map(json_of);
                if ack != want || got.as_ref() != whole.then_some(frame) {
                    wrong.push(format!("{order:?}: {ack:?} {got:?}"));
                }
            }
            cases += 1;
        }
    }
    searched(cases, &wrong);
}

/// A chunk that cannot belong to its transfer asks for a new start; a whole transfer that cannot be
/// read is acknowledged all the same, or it would be sent for ever.
#[test]
fn a_wrong_chunk_starts_over_and_a_whole_one_never_does() {
    let data = STANDARD.encode(b"{\"type\": \"later\"}");
    let text = data.as_str();
    for (index, total, data) in
        [(0, 0, text), (1, 1, text), (2, 2, text), (0, u32::MAX, text), (0, 1, "é!")]
    {
        let mut reasm = Reassembler::new(MAX_TRANSFER_BYTES);
        let (ack, got) = handle_chunk(&mut reasm, "t".into(), index, total, data, None);
        assert_eq!(acked(ack), ("t".to_owned(), None), "{index} of {total}");
        assert!(got.is_none() && reasm.is_empty());
    }
    for codec in [None, Some(""), Some("zstd"), Some("gzip")] {
        let mut reasm = Reassembler::new(MAX_TRANSFER_BYTES);
        let (ack, got) = handle_chunk(&mut reasm, "t".into(), 0, 1, &data, codec);
        assert_eq!(acked(ack), ("t".to_owned(), Some(0)), "{codec:?}");
        assert!(got.is_none() && reasm.is_empty());
    }
}

/// What a skipped frame is called in the log.
#[test]
fn a_skipped_frame_is_named_by_its_kind() {
    for (frame, want) in [
        (json!({"type": "event", "event": {"kind": "é", "type": "x"}}), "event/é"),
        (json!({"type": "event", "event": {"type": "x"}}), "event/x"),
        (json!({"type": "event", "event": 7}), "event/?"),
        (json!({"type": "event"}), "event"),
        (json!({"type": "later", "event": {"kind": "k"}}), "later"),
        (json!({"type": 7}), "?"),
        (json!([]), "?"),
    ] {
        assert_eq!(frame_kind(&frame), want, "{frame}");
    }
}
