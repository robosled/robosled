//! The strict bodies of the state directory and `FORMAT`: a body that decodes is JSON to serde_json
//! too, and what it decodes to survives being encoded and read again.
#![no_main]

use libfuzzer_sys::fuzz_target;
use robosled_core::spec::{HoldName, Pid, WallNs};
use robosled_core::wire::admitlock::AdmitLock;
use robosled_core::wire::bodies::{Hold, Ticket};
use robosled_core::wire::files::{Cancel, Degraded, Format, Gen, Order};
use robosled_core::wire::strict::{ANY_INT, StrictObject, read_strict};

macro_rules! round_trip {
    ($body:expr, $($t:ty),+) => {$(
        if let Ok(v) = <$t>::decode($body) {
            let again = <$t>::decode(&v.encode().unwrap());
            assert_eq!(again, Ok(v));
        }
    )+};
}

/// The name the hold in `o` must be read under.
fn hold_name(o: &StrictObject) -> Option<HoldName> {
    Some(HoldName {
        start_ns: WallNs(o.int("start_ns", ANY_INT).ok()?),
        pid: Pid::new(o.int("pid", ANY_INT).ok()?)?,
        seq: 0,
        display: Vec::new(),
    })
}

fuzz_target!(|body: &[u8]| {
    if let Ok(format) = Format::decode(body) {
        assert_eq!(Format::decode(&format.encode()).ok(), Some(format));
    }
    let Ok(o) = read_strict(body) else { return };
    serde_json::from_slice::<serde::de::IgnoredAny>(body).unwrap();
    round_trip!(body, Ticket, Gen, Cancel, Order, AdmitLock);
    if let Ok(d) = Degraded::decode(body) {
        // Escaping can take a reason past the largest body, which the writer refuses.
        if let Ok(b) = d.encode() {
            assert_eq!(Degraded::decode(&b), Ok(d));
        }
    }
    if let Some(name) = hold_name(&o)
        && let Ok(hold) = Hold::decode(body, &name)
    {
        let padded = hold.encode_padded(body.len()).unwrap();
        assert_eq!(Hold::decode(&padded, &name), Ok(hold));
    }
});
