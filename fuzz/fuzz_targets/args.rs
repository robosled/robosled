//! The command line, one argument a line, with its sizes and durations.
#![no_main]
#![allow(dead_code)]

#[path = "../../crates/robosled/src/cli.rs"]
mod cli;
#[path = "../../crates/robosled/src/text.rs"]
mod text;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use libfuzzer_sys::fuzz_target;
use robosled_core::spec::{Mib, need_text, parse_size};

fuzz_target!(|data: &[u8]| {
    // A size has at most six digits (PROTOCOL.md section 5.2), so an amount above 999,999 MiB that is
    // no whole number of GiB has no spelling, and nothing reads back the one need_text gives it.
    let spelled = |s: &Mib| s.0 <= 999_999 || s.0.is_multiple_of(1024);
    if let Some(size) = parse_size(data).filter(spelled) {
        assert_eq!(parse_size(need_text(size).as_bytes()), Some(size));
    }
    let _ = cli::parse_duration(OsStr::from_bytes(data));
    let args = data.split(|&b| b == b'\n');
    if let Err(e) = cli::parse(args.map(|a| OsStr::from_bytes(a).to_owned())) {
        e.text();
    }
});
