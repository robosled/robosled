//! `settings` (PROTOCOL.md section 7.15): this machine's settings, the watchdog's mode over the
//! configuration's and the memory reserve. Its keys match exactly; a key with a value it cannot
//! use is that key's absence alone, and a setting lasts until it is changed.

use std::ffi::OsStr;
use std::io::ErrorKind::NotFound;

use serde_json::{Map, Value};

use crate::config::{Mode, Settings};
use crate::errors::{Op, StateError};
use crate::store::Store;
use crate::store::layout::Entry;
use crate::store::section::Section;

const MAX_SETTINGS_BYTES: usize = 4 << 10;

/// One setting a command changes; no mode and a reserve of 0 clear theirs.
#[derive(Clone, Copy, Debug)]
pub enum Change {
    WatchMode(Option<Mode>),
    ReservePct(u8),
}

/// `watch_mode`'s value, `None` when it is no mode.
fn mode_of(v: &Value) -> Option<Mode> {
    v.as_str().and_then(Mode::named)
}

/// `reserve_pct`'s value, `None` when it is no percent.
fn reserve_of(v: &Value) -> Option<u8> {
    let p = v.as_u64().and_then(|p| u8::try_from(p).ok());
    p.filter(|p| *p <= 100)
}

/// The settings `m` holds, each key read alone.
fn settings_of(m: &Map<String, Value>) -> Settings {
    Settings {
        watch_mode: m.get("watch_mode").and_then(mode_of),
        reserve_pct: m.get("reserve_pct").and_then(reserve_of).unwrap_or(0),
    }
}

impl Store {
    /// The settings: none at all when the file is missing, above 4 KiB, not a JSON object or
    /// cannot be read. Read with no section.
    pub fn settings(&self) -> Settings {
        let file = self.read_object(Entry::Settings, MAX_SETTINGS_BYTES);
        file.ok()
            .flatten()
            .map_or_else(Settings::default, |m| settings_of(&m))
    }
}

impl Section<'_> {
    /// Reads the settings, makes `change` and writes them back with the time they were set, keeping
    /// every other key, one whose value it cannot read included; with none left, no mode and a
    /// reserve of 0, the file is removed, and removing none is no error. No `gen` bump.
    pub fn update_settings(&self, change: Change) -> Result<(), StateError> {
        let file = self
            .store
            .read_object(Entry::Settings, MAX_SETTINGS_BYTES)?;
        let mut kept = file.unwrap_or_default();
        let (key, v) = match change {
            Change::WatchMode(m) => ("watch_mode", m.map(|m| m.name().into())),
            Change::ReservePct(p) => ("reserve_pct", (p > 0).then(|| p.into())),
        };
        match v {
            Some(v) => kept.insert(key.into(), v),
            None => kept.remove(key),
        };
        let reserve = kept.get("reserve_pct");
        if !kept.contains_key("watch_mode") && reserve.is_none_or(|v| reserve_of(v) == Some(0)) {
            let name = OsStr::new(Entry::Settings.row().name);
            return match self.store.root.unlink(name) {
                Err(e) if e.kind() != NotFound => {
                    Err(Op::Remove.at(&self.store.path.join(name), e))
                }
                _ => Ok(()),
            };
        }
        kept.insert("set_ns".into(), self.store.now_ns().0.into());
        let bytes = |m: &Map<String, Value>| serde_json::to_vec(m).unwrap_or_default();
        let mut body = bytes(&kept);
        if body.len() > MAX_SETTINGS_BYTES {
            // The keys kept would make it no override: write it with those it reads alone.
            kept.retain(|k, v| match k.as_str() {
                "watch_mode" => mode_of(v).is_some(),
                "reserve_pct" => reserve_of(v).is_some(),
                k => k == "set_ns",
            });
            body = bytes(&kept);
        }
        self.store.replace(Entry::Settings, OsStr::new(""), &body)
    }
}

#[cfg(fuzzing)]
pub fn fuzz(body: &[u8]) {
    if let Ok(m) = serde_json::from_slice(body) {
        assert!(settings_of(&m).reserve_pct <= 100);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::store::policy::tests::{Scratch, ok, open};
    use crate::store::section::tests::{WAIT, entered};
    use crate::store::trim::tests::padded;

    fn body(p: &std::path::Path) -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    /// Each key round-trips with the time it was set, unknown keys and a key in another case
    /// survive a rewrite, and clearing every key removes the file; removing none is no error.
    /// Mutation: rebuild the body without the keys read.
    #[test]
    fn the_settings_round_trip() {
        let s = Scratch::new();
        let store = open(&s);
        let p = s.state().join("settings");
        assert_eq!(store.settings(), Settings::default());
        std::fs::write(&p, r#"{"watch_mode":"enforce","later":[1],"Mode":"x"}"#).unwrap();
        let sec = entered(store.enter(WAIT));
        let all = Settings {
            watch_mode: Some(Mode::Observe),
            reserve_pct: 25,
        };
        ok(sec.update_settings(Change::WatchMode(all.watch_mode)));
        ok(sec.update_settings(Change::ReservePct(all.reserve_pct)));
        assert_eq!(store.settings(), all);
        let b = body(&p);
        assert_eq!((&b["later"][0], &b["Mode"]), (&1.into(), &"x".into()));
        assert_eq!(b["reserve_pct"], 25);
        assert!(b["set_ns"].as_i64().unwrap() > 1 << 60);
        ok(sec.update_settings(Change::WatchMode(None)));
        ok(sec.update_settings(Change::ReservePct(0)));
        ok(sec.update_settings(Change::ReservePct(0)));
        assert!(!p.exists());
    }

    /// A body that is no object is none, never an error; a key in another case is unknown, and so
    /// is an old end time. Mutations: accept an unknown mode; match keys without regard to case;
    /// drop the size check.
    #[test]
    fn a_lenient_read() {
        let pad = |n| padded(r#"{"watch_mode":"observe""#, n);
        let cases = [
            ("{".into(), None),
            ("[]".into(), None),
            (r#"{"watch_mode":"off"}"#.into(), None),
            (r#"{"Watch_mode":"observe"}"#.into(), None),
            (r#"{"watch_mode":"Observe"}"#.into(), None),
            (pad(MAX_SETTINGS_BYTES + 1), None),
            (pad(MAX_SETTINGS_BYTES), Some(Mode::Observe)),
            (
                r#"{"watch_mode":"enforce","until_ns":-1}"#.into(),
                Some(Mode::Enforce),
            ),
        ];
        let s = Scratch::new();
        let store = open(&s);
        let p = s.state().join("settings");
        for (body, want) in cases {
            std::fs::write(&p, &body).unwrap();
            assert_eq!(store.settings().watch_mode, want, "{body:.40}");
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir(&p).unwrap();
        assert_eq!(store.settings(), Settings::default());
    }

    /// A key whose value cannot be used is that key's absence, never the others'.
    /// Mutation: refuse the whole object on one bad key, and `watch_mode` reads none.
    #[test]
    fn a_bad_key_is_only_that_key() {
        let s = Scratch::new();
        let store = open(&s);
        let p = s.state().join("settings");
        for bad in [r#""huge""#, "-1", "1.5", r#""20%""#, "101", "256"] {
            let text = format!(r#"{{"watch_mode":"observe","reserve_pct":{bad}}}"#);
            std::fs::write(&p, text).unwrap();
            let want = Settings {
                watch_mode: Some(Mode::Observe),
                ..Settings::default()
            };
            assert_eq!(store.settings(), want, "{bad}");
        }
    }

    /// `watch` and `memory`, writing one after the other, keep each other's keys; `watch config`
    /// removes the mode alone. Mutation: rebuild the body from the changed key alone.
    #[test]
    fn watch_and_memory_keep_each_others_keys() {
        let s = Scratch::new();
        let store = open(&s);
        let sec = entered(store.enter(WAIT));
        ok(sec.update_settings(Change::WatchMode(Some(Mode::Observe))));
        ok(sec.update_settings(Change::ReservePct(20)));
        let both = Settings {
            watch_mode: Some(Mode::Observe),
            reserve_pct: 20,
        };
        assert_eq!(store.settings(), both);
        ok(sec.update_settings(Change::WatchMode(None)));
        let reserve = Settings {
            reserve_pct: 20,
            ..Settings::default()
        };
        assert_eq!(store.settings(), reserve);
    }
}
