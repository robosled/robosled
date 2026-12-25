//! A command for `robosled run` to start: the test executable that includes this file, started
//! again with `MODE` set and running only its test `helper`, which calls [`serve`]. It prints
//! what it inherited and exits.

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use robosled_sys::signal::inherited;

pub const MODE: &str = "ROBOSLED_TEST_HELPER";

#[cfg(target_os = "macos")]
const FDS: &str = "/dev/fd";
#[cfg(target_os = "linux")]
const FDS: &str = "/proc/self/fd";

/// The helper's command line; its environment needs `MODE` set.
pub fn argv() -> Vec<OsString> {
    let exe = std::env::current_exe().unwrap().into_os_string();
    let harness = [
        "--exact",
        "helper",
        "--nocapture",
        "--test-threads=1",
        "--quiet",
    ];
    std::iter::once(exe)
        .chain(harness.map(OsString::from))
        .collect()
}

/// The helper's lines in `out`, without their `helper: ` prefix.
pub fn said(out: &[u8]) -> Vec<String> {
    let out = String::from_utf8_lossy(out);
    let lines = out.lines().filter_map(|l| l.strip_prefix("helper: "));
    lines.map(str::to_owned).collect()
}

/// With `MODE` set, prints one `helper: ` line for each of: its open descriptors (`fds 0 1 2`);
/// when 3 is open, whether it is the file `ROBOSLED_HOLD` names in the state directory's `holds`
/// and whether it is open for reading only (`fd3 hold true readonly true`); `ROBOSLED_HOLD` and
/// `ROBOSLED_UNBUDGETED` (`hold -` when unset); and whether SIGINT and SIGPIPE were ignored.
/// Without `MODE` it does nothing.
pub fn serve() {
    if std::env::var_os(MODE).is_none() {
        return;
    }
    // On a loaded Mac a stat of an open descriptor's path fails now and then with EBADF
    // (seen without Robosled too); asked again it answers.
    let is_open = |n: &i32| (0..3).any(|_| std::fs::metadata(format!("{FDS}/{n}")).is_ok());
    let open = (0..256).filter(is_open);
    let open: Vec<String> = open.map(|n: i32| n.to_string()).collect();
    println!("helper: fds {}", open.join(" "));
    let var = |name| std::env::var_os(name);
    let id = |m: std::fs::Metadata| (m.dev(), m.ino());
    if open.iter().any(|n| n == "3") {
        // Opened, not stat'ed: macOS gives `/dev/fd/3` itself the device of `/dev`.
        let fd3 = std::fs::File::open(format!("{FDS}/3")).and_then(|f| f.metadata());
        let fd3 = fd3.map(id).ok();
        let hold = match (var("ROBOSLED_STATE_DIR"), var("ROBOSLED_HOLD")) {
            (Some(dir), Some(name)) => {
                let path = Path::new(&dir).join("holds").join(name);
                std::fs::metadata(path).map(id).ok()
            }
            _ => None,
        };
        let is_hold = hold.is_some() && fd3 == hold;
        println!("helper: fd3 hold {is_hold} readonly {}", read_only());
    }
    for (word, name) in [
        ("hold", "ROBOSLED_HOLD"),
        ("unbudgeted", "ROBOSLED_UNBUDGETED"),
    ] {
        let value = var(name).map(|v| v.to_string_lossy().into_owned());
        println!("helper: {word} {}", value.as_deref().unwrap_or("-"));
    }
    let i = inherited();
    println!(
        "helper: ignored sigint {} sigpipe {}",
        i.ignored.contains(2),
        i.sigpipe_ignored
    );
}

/// Whether descriptor 3 is open for reading only: macOS refuses to open `/dev/fd/3` for writing
/// then.
#[cfg(target_os = "macos")]
fn read_only() -> bool {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .is_err()
}

/// Whether descriptor 3 is open for reading only, from the access mode `fdinfo` lists.
#[cfg(target_os = "linux")]
fn read_only() -> bool {
    let info = std::fs::read_to_string("/proc/self/fdinfo/3").unwrap_or_default();
    let flags = info.lines().find_map(|l| l.strip_prefix("flags:"));
    let flags = flags.and_then(|f| u32::from_str_radix(f.trim(), 8).ok());
    flags.is_some_and(|f| f & 3 == 0)
}
