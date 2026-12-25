//! The pool's wire, under one fixed nonce: the offer a peer reads, the marked lines a home reads
//! before `go`, and the marks that end the command's output after it. The first byte says where
//! the rest is split in two reads.
#![no_main]
#![allow(dead_code)]

#[path = "../../crates/robosled/src/cmd/pool/wire.rs"]
mod wire;

use libfuzzer_sys::fuzz_target;
use wire::{MarkReader, OfferRequest, PeerEvent, StreamFilter, Verdict, marked};

const N: &str = "0123456789abcdef0123456789abcdef";

/// What `reads`, one after another, pass on, with what is held back when they end without a mark,
/// and the mark.
fn filtered(reads: &[&[u8]]) -> (Vec<u8>, Option<Vec<u8>>) {
    let (mut filter, mut out, mut mark) = (StreamFilter::new(N), Vec::new(), None);
    for read in reads {
        let (passed, found) = filter.feed(read);
        out.extend(passed);
        mark = mark.or(found);
    }
    if mark.is_none() {
        out.extend(filter.finish());
    }
    (out, mark)
}

fn events(reads: &[&[u8]]) -> Vec<PeerEvent> {
    let mut reader = MarkReader::new(N);
    reads.iter().flat_map(|read| reader.feed(read)).collect()
}

fuzz_target!(|data: &[u8]| {
    let Some((&at, data)) = data.split_first() else {
        return;
    };
    let (head, tail) = data.split_at(usize::from(at).min(data.len()));

    // An offer that reads is written and read back the same, through a value as the peer does.
    if let Ok(offer) = serde_json::from_slice::<OfferRequest>(data) {
        let value = serde_json::to_value(&offer).unwrap();
        assert_eq!(
            serde_json::from_value::<OfferRequest>(value).unwrap(),
            offer
        );
    }

    // The events do not depend on the split, and each is written and read back the same.
    let whole = events(&[data]);
    assert_eq!(events(&[head, tail]), whole);
    for event in whole {
        let line = marked(N, &serde_json::to_vec(&event).unwrap());
        assert_eq!(events(&[&line]), [event]);
    }

    // Nothing said before hides the event of the line that follows.
    let last = PeerEvent::Withdrawn { why: "x".into() };
    let line = marked(N, &serde_json::to_vec(&last).unwrap());
    assert_eq!(events(&[data, b"\n", &line]).pop(), Some(last));

    // The output passes byte for byte up to the mark, whatever the split.
    let (out, mark) = filtered(&[data]);
    assert_eq!(filtered(&[head, tail]), (out.clone(), mark.clone()));
    match &mark {
        Some(mark) => assert!(data.starts_with(&[&out, &b"\n"[..], mark, b"\n"].concat())),
        None => assert_eq!(out, data),
    }
    if let Some(verdict) = mark.and_then(|m| Verdict::parse_trailer(&m, N)) {
        let (out, mark) = filtered(&[&verdict.trailer(N)]);
        assert_eq!(
            (out.len(), Verdict::parse_trailer(&mark.unwrap(), N)),
            (0, Some(verdict))
        );
    }

    // No output without the nonce's mark hides the verdict that follows it.
    let begun = marked(N, b"");
    if !data
        .windows(begun.len() - 1)
        .any(|w| w == &begun[..begun.len() - 1])
    {
        let (out, mark) = filtered(&[data, &Verdict::Exit(3, None).trailer(N)]);
        assert_eq!(out, data);
        assert_eq!(
            Verdict::parse_trailer(&mark.unwrap(), N),
            Some(Verdict::Exit(3, None))
        );
    }
});
