//! The machine order: which of the peers that would take a run equally well gets it. A person sets it
//! for shuntman's CI jobs (`shuntman order`), and its pool on this machine says it, so there is one
//! order for both. Without shuntman, or without an order, the peers go by name.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::time::Duration;

use robosled_sys::host::machine_name;
use robosled_sys::spawn::{Input, Output, capture};
use serde_json::Value;

/// Where shuntman's installer puts it, under the home: seldom on the `PATH`.
#[cfg(target_os = "macos")]
const INSTALLED: &str = "Library/Application Support/shuntman/bin/shuntman";
#[cfg(target_os = "linux")]
const INSTALLED: &str = ".local/share/shuntman/bin/shuntman";
/// It answers in milliseconds, and the run's wait stands still meanwhile.
const DEADLINE: Duration = Duration::from_secs(1);

/// The names of the other machines in their order, from shuntman on this machine: the one on the
/// `PATH`, else the installed one. Empty when it says none.
pub fn ask(env: &[(OsString, OsString)]) -> Vec<String> {
    let args = ["status".into(), "--json".into()];
    let run = |program: &OsStr| {
        let (input, output) = (Input::Null, Output::Captured);
        capture(program, &args, env, input, output, DEADLINE, 1 << 20)
    };
    let said = run(OsStr::new("shuntman")).or_else(|e| match std::env::home_dir() {
        Some(home) if e.kind() == ErrorKind::NotFound => run(home.join(INSTALLED).as_os_str()),
        _ => Err(e),
    });
    let doc: Value = said.map_or(Value::Null, |c| {
        serde_json::from_slice(&c.stdout).unwrap_or_default()
    });
    let machines = doc["order"]["machines"].as_array();
    let names = machines.into_iter().flatten().filter_map(Value::as_str);
    // This machine is not one to wait for.
    let here = machine_name();
    let others = names.filter(|&n| Some(n) != here.as_deref());
    others.map(String::from).collect()
}
