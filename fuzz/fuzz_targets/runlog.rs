//! A line of the run log.
#![no_main]

libfuzzer_sys::fuzz_target!(|line: &[u8]| robosled_core::store::runlog::fuzz(line));
