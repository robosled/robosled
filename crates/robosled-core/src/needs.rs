//! The needs file: one per machine, beside the configuration, with what a labelled run needs when
//! its `--mem` leaves it out.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::fmt;
use std::path::Path;

use crate::config::file::read_followed;
use crate::spec::{Label, Mib, PoolName};

/// A loaded needs file. An entry is read only when its label is looked up, so a bad entry fails
/// only the runs with that label.
#[derive(Debug, Default)]
pub struct Needs {
    entries: toml::Table,
}

/// What the needs file says about one label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The run is never stopped to free memory.
    pub no_restart: bool,
    /// The run's need; `None` when the entry leaves it out.
    pub mem: Option<Mib>,
    /// The hosts of the pool a waiting run may be offered to.
    pub where_: Where,
    /// What the machine that runs it must have, each a program's name or, with a space in it, a
    /// command line that must succeed there ([`is_check`]).
    pub needs: Vec<String>,
    /// `system = "any"`: a machine of another operating system may take the run too.
    pub any_system: bool,
    /// The variables that travel with a sent run.
    pub env: Vec<String>,
    /// The `.env` files the command needs, by path from the repository's top, which travel to the
    /// machines `env_files_to` allows; `None` when the entry does not say.
    pub env_files: Option<Vec<String>>,
    /// Run in that machine's workspace when the files of `prepare_key` changed.
    pub prepare: Option<String>,
    pub prepare_key: Vec<String>,
}

/// Whether one of an entry's `needs` is a command line, not a program's name.
pub fn is_check(need: &str) -> bool {
    need.contains(char::is_whitespace)
}

/// A label's `where`: it permits offering a run to those hosts, never pins it to one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Where {
    #[default]
    Never,
    Anywhere,
    Hosts(Vec<PoolName>),
}

/// Why the needs file, or one of its entries, cannot be read. It holds the file's text as it is: a
/// printer escapes it.
#[derive(Debug, PartialEq, Eq)]
pub struct NeedsError(pub String);

impl fmt::Display for NeedsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NeedsError {}

/// Reads the needs file at `path` as the real configuration is read, through symbolic links and
/// without waiting on a file that is not regular. A missing file is an empty `Needs`.
pub fn load(path: &Path) -> Result<Needs, NeedsError> {
    let Some(data) = read_followed(path).map_err(NeedsError)? else {
        return Ok(Needs::default());
    };
    let text = String::from_utf8(data)
        .map_err(|_| NeedsError("the needs file is not valid UTF-8".into()))?;
    parse(&text)
}

/// Reads the text of a needs file. Only the TOML syntax and the shape of `[needs]` are checked
/// here; an entry is checked when it is looked up.
pub fn parse(text: &str) -> Result<Needs, NeedsError> {
    let mut raw: toml::Table = text
        .parse()
        .map_err(|err: toml::de::Error| NeedsError(err.to_string()))?;
    match raw.remove("needs") {
        None => Ok(Needs::default()),
        Some(toml::Value::Table(entries)) => Ok(Needs { entries }),
        Some(_) => Err(NeedsError("[needs] is not a table".into())),
    }
}

impl Needs {
    /// The entry for `label`. An empty label finds nothing. `mem` is a size above 0, a string or
    /// an integer of GiB; `no_restart` is a boolean. Other keys are ignored; a known key with a
    /// bad value is an error naming the label and the key.
    pub fn lookup(&self, label: &Label) -> Result<Option<Entry>, NeedsError> {
        let Ok(name) = std::str::from_utf8(label.as_bytes()) else {
            return Ok(None);
        };
        if name.is_empty() {
            return Ok(None);
        }
        let Some(value) = self.entries.get(name) else {
            return Ok(None);
        };
        let Some(table) = value.as_table() else {
            return Err(NeedsError(format!("[needs.\"{name}\"] is not a table")));
        };
        let bad = |key: &str, why: String| NeedsError(format!("[needs.\"{name}\"] {key}: {why}"));
        let mut entry = Entry::default();
        if let Some(value) = table.get("mem") {
            entry.mem = Some(size(value).map_err(|why| bad("mem", why))?);
        }
        if let Some(value) = table.get("no_restart") {
            entry.no_restart = value
                .as_bool()
                .ok_or_else(|| bad("no_restart", "want a boolean".into()))?;
        }
        if let Some(value) = table.get("where") {
            let want = r#"want "anywhere", "local" or a list of host names"#;
            entry.where_ = where_(value).ok_or_else(|| bad("where", want.into()))?;
        }
        if let Some(value) = table.get("needs") {
            // A stray space must not make a command line of a name.
            let whole = |n: &str| !n.is_empty() && n.trim() == n && !n.contains('\0');
            let need = |n: &str| whole(n) && (is_check(n) || !n.contains('/'));
            let want = "want a list of program names and command lines";
            entry.needs = strings(value, need).ok_or_else(|| bad("needs", want.into()))?;
        }
        if let Some(value) = table.get("system") {
            entry.any_system = match value.as_str() {
                Some("any") => true,
                Some("same") => false,
                _ => return Err(bad("system", r#"want "same" or "any""#.into())),
            };
        }
        if let Some(value) = table.get("env") {
            let want = "want a list of variable names, not PATH, HOME, LD_*, DYLD_* or ROBOSLED_*";
            entry.env = strings(value, variable).ok_or_else(|| bad("env", want.into()))?;
        }
        if let Some(value) = table.get("env_files") {
            let want =
                "want a list of exact paths of .env or .env.* files, from the repository's top";
            let files = strings(value, env_file).ok_or_else(|| bad("env_files", want.into()))?;
            entry.env_files = Some(files);
        }
        if let Some(value) = table.get("prepare") {
            let line = value.as_str().filter(|s| !s.is_empty());
            let line = line.ok_or_else(|| bad("prepare", "want a command line".into()))?;
            // Linux takes no longer word, its NUL included, and `sh -c` gets `prepare` as one.
            if line.len() >= 128 << 10 {
                return Err(bad(
                    "prepare",
                    "is 128 KiB or longer: put it in a script".into(),
                ));
            }
            entry.prepare = Some(line.to_owned());
        }
        if let Some(value) = table.get("prepare_key") {
            let inside =
                |p: &str| !p.is_empty() && !p.starts_with('/') && !p.split('/').any(|c| c == "..");
            let want = "want a list of paths inside the repository";
            entry.prepare_key =
                strings(value, inside).ok_or_else(|| bad("prepare_key", want.into()))?;
        }
        Ok(Some(entry))
    }
}

/// `where`: "anywhere", "local", or a list of host names, which never sends when empty.
fn where_(value: &toml::Value) -> Option<Where> {
    match value.as_str() {
        Some("anywhere") => Some(Where::Anywhere),
        Some("local") => Some(Where::Never),
        Some(_) => None,
        None => {
            let hosts = value
                .as_array()?
                .iter()
                .map(|v| v.as_str().and_then(PoolName::new));
            let hosts = hosts.collect::<Option<Vec<_>>>()?;
            Some(if hosts.is_empty() {
                Where::Never
            } else {
                Where::Hosts(hosts)
            })
        }
    }
}

/// Whether `path` names one `.env` or `.env.*` file under the repository's top: it is the permission
/// for a secret to travel, so no pattern, folder or other name fits.
pub fn env_file(path: &str) -> bool {
    let plain = |c: char| !c.is_control() && !"*?[]{}\\:".contains(c);
    let name = path.rsplit('/').next().unwrap_or_default();
    path.chars().all(plain)
        && path.split('/').all(|part| !["", ".", ".."].contains(&part))
        && (name == ".env"
            || name
                .strip_prefix(".env.")
                .is_some_and(|rest| !rest.is_empty()))
}

/// Whether a shell could set a variable of this name, and it may travel: not one that decides there
/// which programs are found, how they load, or what Robosled itself does.
fn variable(name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let there = ["PATH", "HOME"].contains(&name)
        || ["ROBOSLED_", "LD_", "DYLD_"]
            .iter()
            .any(|p| name.starts_with(p));
    !there && name.starts_with(|c: char| word(c) && !c.is_ascii_digit()) && name.chars().all(word)
}

/// A list of strings, each of which `ok` takes.
fn strings(value: &toml::Value, ok: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let each = value
        .as_array()?
        .iter()
        .map(|v| v.as_str().filter(|s| ok(s)).map(String::from));
    each.collect()
}

/// A value written as a size above 0, a string or a TOML integer of GiB, in MiB.
fn size(value: &toml::Value) -> Result<Mib, String> {
    let text = match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Integer(n) => n.to_string(),
        other => return Err(format!("want a string or an integer, not {other}")),
    };
    match crate::spec::parse_size(text.as_bytes()) {
        None => Err(format!(
            "\"{text}\" is not a size: want a number of GiB, such as 3 or 2.5G, or of MiB, such as 768M"
        )),
        Some(Mib(0)) => Err("needs more than 0".into()),
        Some(mib) => Ok(mib),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::spec::Untrusted;
    use crate::wire::escape::escape_human;

    fn label(text: &str) -> Label {
        Label::new(text.as_bytes().to_vec()).unwrap()
    }

    /// A fresh directory under the system's temporary one, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir =
                std::env::temp_dir().join(format!("robosled-needs-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // An entry holds a mem pin, as a string or a TOML integer of GiB, and the no_restart mark; a
    // key it does not know is ignored, the removed docker_mem and docker_forward among them even
    // with values they never took, and an empty label finds nothing. Mutation: read only strings
    // → entry "b" red; reject an unknown key → entry "a" red.
    #[test]
    fn needs_entry() {
        let needs = parse(
            r#"
[needs."a"]
mem = "2G"
no_restart = true
colour = "red"
docker_mem = "0"
docker_forward = "yes"
[needs."b"]
mem = 3
[needs.""]
mem = 1
"#,
        )
        .unwrap();
        for (name, want) in [
            (
                "a",
                Entry {
                    mem: Some(Mib(2048)),
                    no_restart: true,
                    ..Entry::default()
                },
            ),
            (
                "b",
                Entry {
                    mem: Some(Mib(3072)),
                    ..Entry::default()
                },
            ),
        ] {
            assert_eq!(needs.lookup(&label(name)), Ok(Some(want)), "{name}");
        }
        for name in ["", "c"] {
            assert_eq!(needs.lookup(&label(name)), Ok(None), "{name:?}");
        }
        let bare = parse("[needs.\"a\"]\nno_restart = false\n").unwrap();
        assert_eq!(bare.lookup(&label("a")), Ok(Some(Entry::default())));
    }

    // A bad value is an error naming the label and the key, the value as it is, for the printer to
    // escape once. Mutations: drop the key from the message → red; quote the value with `Debug` →
    // its backslash is doubled before the printer doubles it.
    #[test]
    fn lookup_bad_value() {
        let needs = parse("[needs.a]\nmem = 'p\\q'\n").unwrap();
        let err = needs.lookup(&label("a")).unwrap_err().0;
        assert!(err.contains(r#"mem: "p\q" is not a size"#), "{err}");
        for key in [
            r#"mem = "x""#,
            r#"mem = "0""#,
            "mem = 0",
            "mem = -1",
            "mem = 1.5",
            r#"no_restart = "no""#,
        ] {
            let needs = parse(&format!("[needs.\"a\"]\n{key}\n")).unwrap();
            let err = needs.lookup(&label("a")).unwrap_err().0;
            let name = key.split_whitespace().next().unwrap();
            assert!(err.contains("\"a\"") && err.contains(name), "{key}: {err}");
        }
        let needs = parse("[needs]\na = 1\n").unwrap();
        assert_eq!(
            needs.lookup(&label("a")),
            Err(NeedsError("[needs.\"a\"] is not a table".into()))
        );
    }

    // The label is in the message as it is, for the printer to escape once. Mutation: quote it with
    // `Debug`, and its backslash is doubled twice.
    #[test]
    fn a_bad_entry_leaves_the_label_to_the_printer() {
        let needs = parse("[needs.'a\\b']\nmem = 0\n[needs]\n'c\\d' = 1\n").unwrap();
        for (name, want) in [
            ("a\\b", r#"[needs."a\\b"] mem"#),
            ("c\\d", r#"[needs."c\\d"] is"#),
        ] {
            let err = needs.lookup(&label(name)).unwrap_err().0;
            let shown = escape_human(&Untrusted::new(err.into_bytes()));
            assert!(shown.starts_with(want), "{shown}");
        }
    }

    // The file is checked as TOML and for a [needs] that is a table, and nothing more: a bad
    // entry fails only its own label. Mutation: check every entry on load → the good label red.
    #[test]
    fn parse_checks_only_the_shape() {
        assert!(parse("[needs\n").is_err());
        assert_eq!(
            parse("needs = 1\n").unwrap_err(),
            NeedsError("[needs] is not a table".into())
        );
        let needs = parse("[other]\nx = 1\n").unwrap();
        assert_eq!(needs.lookup(&label("a")), Ok(None));
        let needs =
            parse("[needs.\"bad\"]\nmem = \"x\"\n[needs.\"good\"]\nmem = \"1G\"\n").unwrap();
        assert!(needs.lookup(&label("bad")).is_err());
        assert_eq!(
            needs.lookup(&label("good")),
            Ok(Some(Entry {
                mem: Some(Mib(1024)),
                ..Entry::default()
            }))
        );
    }

    // The pool keys: `where` is "anywhere", "local", or a list of host names, empty for never;
    // `needs` program names and command lines; `system` "same" or "any"; `env` variable names;
    // `env_files` exact `.env` files, an empty list told from none; `prepare` a command line;
    // `prepare_key` paths inside the repository. Mutations: read
    // `where = []` as anywhere → "d" red; accept a path above the repository in `prepare_key`, a
    // name with a space after it in `needs`, a name of digits first or one of those that stay in
    // `env` → its bad row red.
    #[test]
    fn pool_keys() {
        let needs = parse(
            r#"
[needs."a"]
where = "anywhere"
needs = ["node", "test -d /opt/x"]
system = "any"
env = ["E2E_DEVICE", "_x1"]
env_files = [".env", "web/.env.test"]
prepare = "npm ci"
prepare_key = ["package-lock.json", "sub/x.lock"]
[needs."b"]
where = ["alpha", "beta.local"]
[needs."c"]
where = "local"
system = "same"
[needs."d"]
where = []
env_files = []
"#,
        )
        .unwrap();
        let strings = |s: &[&str]| s.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        let a = Entry {
            where_: Where::Anywhere,
            needs: strings(&["node", "test -d /opt/x"]),
            any_system: true,
            env: strings(&["E2E_DEVICE", "_x1"]),
            env_files: Some(strings(&[".env", "web/.env.test"])),
            prepare: Some("npm ci".into()),
            prepare_key: strings(&["package-lock.json", "sub/x.lock"]),
            ..Entry::default()
        };
        let hosts = ["alpha", "beta.local"].map(|h| PoolName::new(h).unwrap());
        let b = Entry {
            where_: Where::Hosts(hosts.to_vec()),
            ..Entry::default()
        };
        let got = ["a", "b", "c", "d"].map(|n| needs.lookup(&label(n)).unwrap().unwrap());
        let d = Entry {
            env_files: Some(vec![]),
            ..Entry::default()
        };
        assert_eq!(got, [a, b, Entry::default(), d]);
        for path in [
            "",
            ".",
            "/",
            "*",
            ".env*",
            ".env.?",
            ".env.[a]",
            "**/.env",
            ":/.env",
            ".env/",
            ".envs/x",
            ".envrc",
            ".env.",
            "/.env",
            "../.env",
            "a/../.env",
            "./.env",
            "a//.env",
            "id_rsa",
            "a/x.pem",
            "a\\.env",
            ".env\n",
            ".env/id_rsa",
        ] {
            assert!(!env_file(path), "{path:?}");
        }
        for key in [
            r#"where = "somewhere""#,
            "where = 1",
            r#"where = ["Alpha"]"#,
            r#"where = ["-x"]"#,
            r#"needs = "node""#,
            "needs = [1]",
            r#"needs = [""]"#,
            r#"needs = ["bin/node"]"#,
            r#"needs = [" "]"#,
            r#"needs = ["node "]"#,
            r#"needs = ["a\u0000 b"]"#,
            r#"system = "linux""#,
            "system = true",
            r#"env = "A""#,
            r#"env = ["1A"]"#,
            r#"env = ["A=1"]"#,
            r#"env = [""]"#,
            r#"env = ["PATH"]"#,
            r#"env = ["HOME"]"#,
            r#"env = ["LD_PRELOAD"]"#,
            r#"env = ["DYLD_INSERT_LIBRARIES"]"#,
            r#"env = ["ROBOSLED_STATE_DIR"]"#,
            "env_files = true",
            r#"env_files = [".env", ".env*"]"#,
            "prepare = 1",
            r#"prepare = """#,
            &format!("prepare = \"{}\"", "x".repeat(128 << 10)),
            r#"prepare_key = "x""#,
            r#"prepare_key = ["/etc/x"]"#,
            r#"prepare_key = ["a/../../x"]"#,
        ] {
            let needs = parse(&format!("[needs.\"a\"]\n{key}\n")).unwrap();
            let err = needs.lookup(&label("a")).unwrap_err().0;
            let name = key.split_whitespace().next().unwrap();
            assert!(err.contains("\"a\"") && err.contains(name), "{key}: {err}");
        }
    }

    #[test]
    fn load_missing() {
        let dir = TempDir::new("missing");
        let needs = load(&dir.0.join("needs.toml")).unwrap();
        assert_eq!(needs.lookup(&label("a")), Ok(None));
    }

    // A FIFO that nobody writes to is an error at once, also behind a link. Mutation: open the
    // file blocking → red after 3 s.
    #[test]
    fn load_does_not_wait_on_a_fifo() {
        let dir = TempDir::new("fifo");
        let (fifo, link) = (dir.0.join("fifo"), dir.0.join("needs.toml"));
        let made = crate::store::spawn(std::process::Command::new("mkfifo").arg(&fifo)).wait();
        assert!(made.unwrap().success());
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        for path in [fifo, link] {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(load(&path).map(|_| ())));
            let got = rx.recv_timeout(std::time::Duration::from_secs(3));
            assert_eq!(got, Ok(Err(NeedsError("not a regular file".into()))));
        }
    }

    // A dotfile manager links the needs file: it is read through the link. Mutation: refuse a
    // symbolic link → red.
    #[test]
    fn load_through_a_symlink() {
        let dir = TempDir::new("symlink");
        let real = dir.0.join("real.toml");
        std::fs::write(&real, "[needs.\"a\"]\nmem = \"768M\"\n").unwrap();
        let link = dir.0.join("needs.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            load(&link).unwrap().lookup(&label("a")),
            Ok(Some(Entry {
                mem: Some(Mib(768)),
                ..Entry::default()
            }))
        );
        std::fs::write(&real, [0xff, b'\n']).unwrap();
        assert!(load(&link).is_err());
        assert!(load(&dir.0).is_err());
    }
}
