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
use robosled_core::spec::{need_text, parse_size};

fuzz_target!(|data: &[u8]| {
    if let Some(size) = parse_size(data) {
        assert_eq!(parse_size(need_text(size).as_bytes()), Some(size));
    }
    let _ = cli::parse_duration(OsStr::from_bytes(data));
    let args = data.split(|&b| b == b'\n');
    if let Err(e) = cli::parse(args.map(|a| OsStr::from_bytes(a).to_owned())) {
        e.text();
    }
});
