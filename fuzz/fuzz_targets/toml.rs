//! The two files a person writes: `config.toml` and the needs file, with the entries `a` and `b`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use robosled_core::{config, needs, spec::Label};

fuzz_target!(|data: &[u8]| {
    config::file::fuzz(data);
    if let Ok(text) = std::str::from_utf8(data)
        && let Ok(needs) = needs::parse(text)
    {
        for label in ["a", "b"] {
            let _ = needs.lookup(&Label::new(label.into()).unwrap());
        }
    }
});
