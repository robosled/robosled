//! Executables that a test writes and then has run.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `text` as the executable `path`, through a shell: this process never has it open for
/// writing, so no other test's spawn copies such a descriptor into its child, where it would make
/// running `path` fail with ETXTBSY until that child execs.
pub fn script(path: &Path, text: &str) {
    let mut sh = Command::new("/bin/sh");
    sh.args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path);
    let mut sh = sh.stdin(Stdio::piped()).spawn().unwrap();
    let mut to = sh.stdin.take().unwrap();
    to.write_all(text.as_bytes()).unwrap();
    drop(to);
    assert!(sh.wait().unwrap().success(), "{}", path.display());
}
