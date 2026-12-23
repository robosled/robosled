//! The names of the pool that reach git or a path: git itself says whether a pool name can be the
//! last component of a ref.
#![no_main]
#![allow(dead_code)]

#[path = "../../crates/robosled/src/cmd/pool/wire.rs"]
mod wire;

use std::collections::HashSet;
use std::path::{Component, Path};
use std::process::Command;
use std::sync::Mutex;

use libfuzzer_sys::fuzz_target;
use robosled_core::spec::PoolName;

/// The names git took, so that each is asked about once.
static TAKEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn check(name: &PoolName) {
    let name = name.as_str();
    let mut taken = TAKEN.lock().unwrap();
    if !taken.get_or_insert_default().insert(name.to_owned()) {
        return;
    }
    let git = Command::new("git")
        .args(["check-ref-format", &format!("refs/robosled/last/{name}")])
        .status()
        .expect("git runs");
    assert!(git.success(), "git refuses {name:?}");
    // It names files too, and is an argument of its own to ssh.
    assert!(!name.starts_with(['-', '.']) && !name.contains('/') && name.len() <= 63);
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Some(name) = PoolName::new(&text) {
        check(&name);
    }
    // A repository's name, cut to 50, and the 12 hex digits after it are a pool name too; only a
    // name of nothing but dots, dashes and what becomes a dash gives none.
    match PoolName::lossy(&text, 50) {
        Some(name) => {
            check(&PoolName::new(&format!("{}-0123456789ab", name.as_str())).unwrap());
            check(&name);
        }
        None => assert!(!text.bytes().any(|b| b.is_ascii_alphanumeric()), "{text:?}"),
    }
    if wire::valid_relative(&text) {
        let path = Path::new("/root").join(&*text);
        assert!(path.starts_with("/root") && !path.components().any(|c| c == Component::ParentDir));
    }
    if wire::valid_id(&text) {
        assert!(matches!(text.len(), 40 | 64) && u8::from_str_radix(&text[..2], 16).is_ok());
    }
});
