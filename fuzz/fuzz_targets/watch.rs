//! `watch.json` and `settings`.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|body: &[u8]| {
    robosled_core::store::watch::fuzz(body);
    robosled_core::store::settings::fuzz(body);
});
