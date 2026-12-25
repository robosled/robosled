//! `robosled doctor`, `doctor --clear` and `doctor --reset` as the binary prints them, over state
//! directories built with the store's own functions under a temporary `ROBOSLED_STATE_DIR`, with
//! `PATH` the test's directory of fake programs, `bin`.

#[path = "support/script.rs"]
mod script;

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use robosled_core::errors::StateError;
use robosled_core::spec::{FORMAT, HoldName, Label, Mib, Pid, WallNs};
use robosled_core::store::Store;
use robosled_core::wire::bodies::{Hold, Ticket};

/// A directory holding the state directory `state`, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("robosled-doctor-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        Scratch(dir)
    }

    /// The fake program `bin/<name>`: `/bin/sh` running `body`.
    fn fake(&self, name: &str, body: &str) {
        let p = self.0.join("bin").join(name);
        script::script(&p, &format!("#!/bin/sh\n{body}\n"));
    }

    fn state(&self) -> PathBuf {
        self.0.join("state dir")
    }

    fn write(&self, name: &str, body: &str) {
        let p = self.state().join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `robosled doctor <args>` with `ROBOSLED_STATE_DIR` set to `state`, `PATH` its sibling `bin` and
/// 1536 MiB of headroom: its exit code, stdout and stderr. It is killed, and the test fails, past
/// 30 s.
fn doctor(state: &Path, args: &[&str]) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_robosled"));
    cmd.arg("doctor")
        .args(args)
        .env("ROBOSLED_STATE_DIR", state)
        .env("PATH", state.parent().unwrap().join("bin"));
    cmd.env("ROBOSLED_TESTHOOK_HEADROOM_MIB", "1536");
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("doctor {args:?} still runs after 30 s");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    let code = out.status.code().unwrap_or(-1);
    (code, text(out.stdout), text(out.stderr))
}

fn ok<T>(r: Result<T, StateError>) -> T {
    r.unwrap_or_else(|e| panic!("{}", e.text()))
}

/// Every path below `dir` with its contents, in name order: what a refused action must not change.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    for p in names {
        match p.is_dir() {
            true => out.extend(tree(&p)),
            false => out.push((p.clone(), std::fs::read(&p).unwrap())),
        }
    }
    out
}

fn has(out: &str, wants: &[&str]) {
    for want in wants {
        assert!(out.contains(want), "no {want:?} in:\n{out}");
    }
}

const FIX: &str = "`robosled doctor --clear` removes the record";

/// Each exit status with the lines that go with it: 0 healthy; 3 for a degraded record alone, the
/// section's holder named; 70 for a clear while another client is inside the section; 1 for an
/// invalid configuration, another or a malformed `FORMAT` and a directory open to group or others,
/// which is named with the `chmod` that fixes it; 75 for a clear under another or a malformed
/// format, in doctor's own words, which changes nothing; 1 for a clear or a reset of a directory
/// that cannot be used, and a reset that went ahead exits 0 though the report after it finds a
/// problem. Mutations: leave the `chmod` out, and the mode row reddens; map the unusable
/// directory's state error back to 75, and its rows read 75; give a held section 75, or print the
/// malformed `FORMAT` as the engine's state error, and their rows redden; exit with the report's
/// status after a reset, and the reset row reads 1.
#[test]
fn each_exit_status_says_why() {
    let s = Scratch::new("exits");
    let st = ok(Store::open(&s.state()));
    s.write("config.toml", "[watch]\nmode = \"enforce\"\n");
    let (code, out, err) = doctor(&s.state(), &[]);
    let dir = s.state().display().to_string();
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    has(
        &out,
        &[
            &format!("state directory: {dir} (ROBOSLED_STATE_DIR)\nfilesystem: host-local\n"),
            "\npermissions: every entry of the layout is the user's, a regular file or directory, \
         not group- or world-writable\n",
            "\nformat: FORMAT not written yet (the first client writes 8)\n",
            &format!("\nconfiguration: {dir}/config.toml (present)\n"),
            "\nlocal record: off (`enabled = true` in [telemetry] turns it on; anything else is off)\n",
            "\ndegraded: no\n",
            "\nnewest machine sample: none yet (no job has run)\n",
            "\nno problems found\n",
        ],
    );
    if cfg!(feature = "testhooks") {
        // A present configuration at a reserve of 0: free is the whole headroom.
        has(&out, &["\nmem: reserved 0 MiB, free 1.5 GiB\n"]);
    }
    s.write("config.toml", "[telemetry]\nenabled = true\n");
    has(
        &doctor(&s.state(), &[]).1,
        &["\nlocal record: on, for runs started from now on\n"],
    );

    let sec = st.enter(Duration::from_secs(5)).ok().unwrap();
    ok(sec.write_degraded(b"fail-open: test\x1b[2J"));
    let (code, out, _) = doctor(&s.state(), &[]);
    let me = std::process::id();
    assert!(code == 3 && !out.contains("no problems"), "{code} {out}");
    has(
        &out,
        &[
            "\ndegraded: fail-open: test\\x1b[2J (1 fail-open run since ",
            &format!("; {FIX}\n"),
            &format!("\nadmission section: held by pid {me} for "),
        ],
    );
    let (code, _, err) = doctor(&s.state(), &["--clear"]);
    let held = "robosled: doctor --clear: cannot enter the admission section: another client \
                held it for 2s\n";
    assert_eq!((code, err.as_str()), (70, held));
    drop(sec);
    let (code, out, _) = doctor(&s.state(), &["--clear"]);
    assert_eq!(code, 0, "{out}");
    has(
        &out,
        &["clear: removed the degraded record\n", "\ndegraded: no\n"],
    );
    assert!(!s.state().join("degraded").exists());
    has(
        &doctor(&s.state(), &["--clear"]).1,
        &["clear: no degraded record\n"],
    );

    s.write("config.toml", "[watch]\nmode = \"lots\"\n");
    let (code, out, _) = doctor(&s.state(), &[]);
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        &[
            &format!(
                "\nPROBLEM: configuration {dir}/config.toml: [watch] mode \"lots\": want \
                  \"enforce\" or \"observe\"\n"
            ),
            "\n1 problem found\n",
        ],
    );
    let (code, out, _) = doctor(&s.state(), &["--reset"]);
    assert_eq!(code, 0, "{out}");
    has(&out, &["reset: removed ", "\nPROBLEM: configuration "]);
    std::fs::remove_file(s.state().join("config.toml")).unwrap();

    let sec = st.enter(Duration::from_secs(5)).ok().unwrap();
    ok(sec.write_degraded(b"test"));
    drop(sec);
    for (format, line) in [
        (
            "0",
            "format: 0, which this client does not implement; runs fail open until \
               `robosled doctor --reset`\n",
        ),
        ("x", "format: FORMAT is malformed (malformed FORMAT "),
    ] {
        s.write("FORMAT", &format!("robosled-protocol {format}\n"));
        let (code, out, _) = doctor(&s.state(), &[]);
        assert!(
            code == 1 && out.contains(&format!("\nPROBLEM: {line}")),
            "{code} {out}"
        );
    }
    for (format, why) in [
        ("x", "refused: FORMAT is malformed (malformed FORMAT "),
        (
            "9",
            "refused: state format 9 is not supported; run robosled doctor --reset\n",
        ),
    ] {
        s.write("FORMAT", &format!("robosled-protocol {format}\n"));
        let before = tree(&s.state());
        let (code, _, err) = doctor(&s.state(), &["--clear"]);
        assert!(
            code == 75 && err.contains(&format!("doctor --clear {why}")),
            "{code} {err}"
        );
        assert_eq!(tree(&s.state()), before);
    }

    let mode = |m| std::fs::set_permissions(s.state(), PermissionsExt::from_mode(m)).unwrap();
    mode(0o750);
    let (code, out, _) = doctor(&s.state(), &[]);
    mode(0o700);
    let want = format!(
        "\nPROBLEM: permissions and layout: state error: {dir} is open to group or others (mode \
         0750); `chmod go= '{dir}'` fixes it\n"
    );
    assert_eq!(code, 1, "{out}");
    has(
        &out,
        &[
            &want,
            "\nconfiguration: ",
            " (not checked)\n1 problem found\n",
        ],
    );
    for state in [s.state(), PathBuf::from("relative/state")] {
        mode(0o750);
        for (args, want) in [
            (&["--clear"][..], "robosled: doctor --clear: state error: "),
            (&["--reset"], "robosled: doctor --reset: state error: "),
            (&[], ""),
        ] {
            let (code, _, err) = doctor(&state, args);
            assert!(code == 1 && err.starts_with(want), "{args:?} {code} {err}");
        }
        mode(0o700);
    }
}

/// An entry that cannot be read: `doctor --reset` and `--clear` exit 1 with the I/O error's own
/// text.
#[test]
#[ignore = "the I/O error's own text (`open …`) arrives with a later engine change"]
fn an_unreadable_entry_is_a_problem() {
    let s = Scratch::new("unreadable");
    let st = ok(Store::open(&s.state()));
    let sec = st.enter(Duration::from_secs(5)).ok().unwrap();
    ok(sec.bump_gen());
    ok(sec.write_degraded(b"fail-open: test"));
    drop(sec);
    s.write("queue/.keep", "");
    s.write("holds/.keep", "");
    for (entry, arg) in [
        ("queue", "--reset"),
        ("holds", "--reset"),
        ("gen", "--clear"),
        ("degraded", "--clear"),
        ("FORMAT", "--clear"),
    ] {
        let p = s.state().join(entry);
        let mode = |m| std::fs::set_permissions(&p, PermissionsExt::from_mode(m)).unwrap();
        mode(0);
        let (code, _, err) = doctor(&s.state(), &[arg]);
        mode(0o700);
        let want = format!("robosled: doctor {arg}: open ");
        let read = err.starts_with(&want) && err.contains("permission denied");
        assert!(code == 1 && read, "{entry} {arg}: {code} {err}");
    }
}

/// A hold of this process started now, labelled `label`.
fn hold_body(st: &Store, label: &str) -> Hold {
    let (start, me) = (st.now_ns().0, std::process::id());
    let l = Label::new(label.as_bytes().to_vec()).unwrap();
    let name = HoldName::new(WallNs(start), Pid::new(me.into()).unwrap(), 0, &l).unwrap();
    let label = serde_json::to_string(label).unwrap();
    let body = format!(
        r#"{{"label":{label},"pid":{me},"start_ns":{start},"arrival_ns":{start},"d_user_ns":0,
        "d_sys_ns":0,"d_page_wait_ns":0,"normal_share":0,"learned":false,"child_exited":false,
        "sampled_ns":{start},"need_mib":256,"footprint_mib":0,"stops":0,"victim":false}}"#
    );
    Hold::decode(body.as_bytes(), &name).unwrap()
}

/// A reset refuses while a hold and a ticket are live (their locks held by this process), naming
/// each by its pid and label, and while another client is inside the section, naming its pid;
/// either way it exits 75 and changes nothing, `admit.lock`'s stale record included. Once nothing
/// is live it goes ahead. Mutation (the plan's): exit 0 when the reset was refused, and the first
/// row reads 0.
#[test]
fn a_reset_refuses_what_is_live_and_removes_nothing() {
    let s = Scratch::new("live");
    let st = ok(Store::open(&s.state()));
    let sec = st.enter(Duration::from_secs(5)).ok().unwrap();
    let hold = ok(sec.publish_hold(&hold_body(&st, "hold:three")));
    drop(sec);
    let label = Label::new(b"ticket:one".to_vec()).unwrap();
    let (need, created_ns, restart) = (Mib(128), st.now_ns(), false);
    let t = Ticket {
        label,
        need,
        created_ns,
        restart,
        pool_from: None,
    };
    let ticket = ok(st.publish_ticket(&t, 1));
    s.write("admit.lock", r#"{"pid":7,"entered_ns":1}"#);
    let before = tree(&s.state());
    let (code, out, err) = doctor(&s.state(), &["--reset"]);
    let me = std::process::id();
    assert_eq!((code, out.as_str()), (75, ""), "{err}");
    has(
        &err,
        &[&format!(
            "robosled: doctor --reset refused: 1 live hold (pid {me}, hold:three); 1 live ticket \
         (pid {me}, ticket:one)\n"
        )],
    );
    assert_eq!(tree(&s.state()), before);
    drop((hold, ticket));

    let sec = st.enter(Duration::from_secs(5)).ok().unwrap();
    let before = tree(&s.state());
    let (code, _, err) = doctor(&s.state(), &["--reset"]);
    assert_eq!(code, 75, "{err}");
    has(
        &err,
        &[&format!(
            "robosled: doctor --reset refused: another client is inside the admission section \
         (admit.lock records pid {me})\n"
        )],
    );
    assert_eq!(tree(&s.state()), before);
    drop(sec);
    let (code, out, err) = doctor(&s.state(), &["--reset"]);
    assert_eq!(code, 0, "{err}{out}");
    assert!(
        std::fs::read_dir(s.state().join("holds"))
            .unwrap()
            .next()
            .is_none()
    );
}

/// A reset of a format-7 directory recreates it as format 8: `vmwait/` and `yield.json` go with
/// the per-job entries and the degraded record; `admit.lock` (the same file), the configuration,
/// `log/` and `telemetry/` stay; the report after it is clean. Then a reset that cannot remove a
/// stray directory removes the rest, says how much it could not, and exits 1. Mutation: keep
/// `log/` out of the run-log wording, and the kept line reads `admit.lock and config.toml`.
#[test]
fn a_reset_recreates_an_older_format() {
    let s = Scratch::new("format7");
    drop(ok(Store::open(&s.state())));
    for (name, body) in [
        ("FORMAT", "robosled-protocol 7\n"),
        ("config.toml", "[memory]\nreserve = \"0\"\n"),
        ("yield.json", "{}"),
        ("vmwait/00000000000000000001-0000000001-000001", "{}"),
        ("gen", r#"{"gen":3,"reconciled_ns":1}"#),
        ("degraded", "{}"),
        ("log/runs.jsonl", "{}\n"),
        ("telemetry/samples.jsonl", "{}\n"),
    ] {
        s.write(name, body);
    }
    let inode = |p: &Path| std::fs::metadata(p).unwrap().ino();
    let lock = inode(&s.state().join("admit.lock"));
    let (code, out, err) = doctor(&s.state(), &["--reset"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    has(
        &out,
        &[
            "reset: removed ",
            " entries; kept admit.lock, config.toml and the run log; wrote FORMAT\n",
            "\nformat: 8\n",
            "\nno problems found\n",
        ],
    );
    let format = std::fs::read_to_string(s.state().join("FORMAT")).unwrap();
    assert_eq!(format, "robosled-protocol 8\n");
    for (name, kept) in [
        ("vmwait", false),
        ("yield.json", false),
        ("gen", false),
        ("degraded", false),
        ("config.toml", true),
        ("log/runs.jsonl", true),
        ("telemetry/samples.jsonl", true),
    ] {
        assert_eq!(s.state().join(name).exists(), kept, "{name}");
    }
    assert_eq!(inode(&s.state().join("admit.lock")), lock);

    s.write("queue/stuck/x", "");
    s.write("gen", r#"{"gen":3,"reconciled_ns":1}"#);
    let (code, out, err) = doctor(&s.state(), &["--reset"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    has(
        &err,
        &["robosled: doctor --reset: removed 1 entries; 1 could not be removed: "],
    );
    assert!(!s.state().join("gen").exists());
}

/// Where nothing has run, `doctor`, `--clear` and `--reset` exit 0, say so, and create nothing;
/// on an empty directory `doctor` and `--clear` create nothing either. Mutation: enter the section
/// for `--clear` before reading the record, and the empty directory gains `admit.lock`.
#[test]
fn nothing_has_run_and_nothing_is_created() {
    let s = Scratch::new("nothing");
    for (args, want) in [
        (&[][..], "no state directory yet (nothing has run)\n"),
        (&["--clear"], "clear: no degraded record\n"),
        (
            &["--reset"],
            "reset: nothing to reset, no state directory yet (nothing has run)\n",
        ),
    ] {
        let (code, out, err) = doctor(&s.state(), args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?} {out}");
        has(
            &out,
            &[
                want,
                "\npermissions: nothing to check yet\n",
                "\nno problems found\n",
            ],
        );
        assert!(tree(&s.0).is_empty(), "{args:?}");
    }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(s.state())
        .unwrap();
    for args in [&[][..], &["--clear"]] {
        let (code, out, _) = doctor(&s.state(), args);
        assert_eq!(code, 0, "{args:?} {out}");
        let names: Vec<_> = std::fs::read_dir(s.state()).unwrap().collect();
        assert!(names.is_empty(), "{args:?}");
    }
}

/// `doctor --reset` leaves `pool/`, which is no part of the format. Mutation: count `pool` among
/// the leftovers a reset removes.
#[test]
fn reset_leaves_corner() {
    let s = Scratch::new("reset-pool");
    drop(ok(Store::open(&s.state())));
    let kept = [
        "pool/repos/examplemac.git/HEAD",
        "pool/ws/examplemac/plain-1.lock",
        "pool/run/x/.lock",
    ];
    for rel in kept {
        s.write(rel, "");
    }
    let (_, out, _) = doctor(&s.state(), &["--reset"]);
    assert!(out.contains("reset: removed "), "{out}");
    for rel in kept {
        assert!(s.state().join(rel).exists(), "{rel}");
    }
}

/// A healthy state directory with `claude` listing `list`: doctor's exit code and stdout.
fn with_claude(name: &str, list: &str) -> (i32, String) {
    let s = Scratch::new(name);
    drop(ok(Store::open(&s.state())));
    s.fake("claude", &format!("echo '{list}'"));
    let (code, out, _) = doctor(&s.state(), &[]);
    (code, out)
}

const PLUGIN: &str = "plugin robosled@robosled";
const NOT: &str = "not installed or disabled (robosled setup)";
const NO_PYTHON: &str =
    "python3: not found; the hook cannot run (on macOS: xcode-select --install)";

/// With only `claude` on `PATH`, doctor names claude and not codex; without `python3`, it says
/// the hook cannot run, which is no problem (`missing_python_is_info_only`). Mutations: list both
/// agents; count the missing `python3` as a problem (exit 1).
#[test]
fn agents_section_names_found_agents() {
    let (code, out) = with_claude("agents", "[]");
    let ok = out.contains("\nclaude: plugin ") && !out.contains("codex");
    assert!(ok && code == 0 && out.contains(NO_PYTHON), "{out}");
}

/// The plugin is installed when an entry has exactly its id and is enabled: in Claude Code's
/// array, or in Codex's `installed`; another marketplace's plugin of that name is not it. Codex's
/// line says its hook waits for trust. A plugin enabled for the project alone is
/// not the user's. Mutations: match the id by its prefix (the `robosled@other` row says installed);
/// give Codex Claude's line; leave the scope unread.
#[test]
fn plugin_enabled_and_absent_named() {
    let rows = [
        (
            r#"[{"id":"robosled@robosled","enabled":true}]"#,
            "installed",
        ),
        (
            r#"[{"id":"robosled@robosled","scope":"project","enabled":true},
                {"id":"robosled@robosled","scope":"user","enabled":true}]"#,
            "installed",
        ),
        (
            r#"[{"id":"robosled@robosled","scope":"local","enabled":true}]"#,
            "enabled for this project only, not for the user (robosled setup)",
        ),
        (r#"[{"id":"robosled@other","enabled":true}]"#, NOT),
        (r#"[{"id":"robosled@robosled","enabled":false}]"#, NOT),
    ];
    for (list, want) in rows {
        let (out, line) = (with_claude("plugin", list).1, format!("{PLUGIN} {want}\n"));
        assert!(out.contains(&format!("\nclaude: {line}")), "{out}");
    }
    let s = Scratch::new("codex");
    let list = r#"{"installed":[{"pluginId":"robosled@robosled","enabled":true}],"available":[]}"#;
    s.fake("codex", &format!("echo '{list}'"));
    let out = doctor(&s.state(), &[]).1;
    let trust = "installed; Codex runs its hook once you trust it in /hooks, and again after each";
    assert!(
        out.contains(&format!("\ncodex: {PLUGIN} {trust} plugin update\n")),
        "{out}"
    );
}

/// A `plugin list` that does not end is given up after 10 s with its whole process group, the
/// shape of an agent's wrapper whose own child holds the output: doctor ends within 12 s, says it
/// could not tell, and the child is gone. Mutations: no time limit (doctor runs on for 30 s); kill
/// the direct child alone (its child lives on).
#[test]
fn slow_plugin_list_could_not_tell() {
    let s = Scratch::new("slow");
    let script = "/bin/sleep 30 & echo $! > \"$0.child\"; /bin/sleep 30";
    s.fake("claude", script);
    let started = Instant::now();
    let (code, out, _) = doctor(&s.state(), &[]);
    assert!(started.elapsed() < Duration::from_secs(12), "{out}");
    let said = "\nclaude: plugin robosled@robosled could not tell (no answer within 10s)\n";
    assert!(code == 0 && out.contains(said), "{out}");
    let child = std::fs::read_to_string(s.0.join("bin/claude.child")).unwrap();
    let kill = |sig| {
        let mut kill = Command::new("/bin/kill");
        kill.args([sig, child.trim()]).status().unwrap()
    };
    let gone = Instant::now() + Duration::from_secs(2);
    while kill("-0").success() && Instant::now() < gone {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left = kill("-0").success();
    kill("-9");
    assert!(!left, "the plugin list's child outlived doctor");
}

/// A `python3` older than 3.9 is named; 3.10 is newer, compared as numbers. Mutation: compare the
/// version as a string (`"3.10" < "3.9"`).
#[test]
fn old_python_named() {
    for (version, want) in [("3.8.10", "the hook needs 3.9 or newer"), ("3.10.1", "ok")] {
        let s = Scratch::new("python");
        s.fake("claude", "echo '[]'");
        s.fake("python3", &format!("echo 'Python {version}'"));
        let (out, line) = (doctor(&s.state(), &[]).1, format!("{version}: {want}"));
        assert!(out.contains(&format!("\npython3 {line}\n")), "{out}");
    }
}

/// A probe that fails says how it ended in words. Mutation: print the exit's `Debug` form.
#[test]
fn failed_probe_says_how_it_ended() {
    let s = Scratch::new("probe");
    s.fake("claude", "echo broken >&2; exit 1");
    s.fake("python3", "echo gone >&2; kill -9 $$");
    let out = doctor(&s.state(), &[]).1;
    let claude = format!("\nclaude: {PLUGIN} could not tell (exited 1: broken)\n");
    let python = "\npython3: could not tell its version (was killed by signal 9: gone)\n";
    assert!(out.contains(&claude) && out.contains(python), "{out}");
}

/// Without an agent, `python3` is not checked. Mutation: always check it.
#[test]
fn no_agent_no_python_check() {
    let s = Scratch::new("no-agent");
    s.fake("python3", "echo 'Python 3.8.10'");
    let out = doctor(&s.state(), &[]).1;
    assert!(!out.contains("python3"), "{out}");
}

/// A state directory whose configuration pools the host `alpha` and a fake `ssh` that writes its
/// arguments to `bin/ssh.argv` and answers as `bin/ssh.mode` says.
fn pooled(name: &str) -> Scratch {
    let s = Scratch::new(name);
    drop(ok(Store::open(&s.state())));
    let pool = "[pool]\nname = \"here\"\n[pool.hosts]\nalpha = \"alpha.example\"\n";
    s.write("config.toml", pool);
    let ssh = format!(
        r#"for a in "$@"; do printf '%s\n' "$a"; done > "$0.argv"
read mode < "$0.mode"
case "$mode" in
127) exit 127 ;;
255) echo 'ssh: connection refused' >&2; exit 255 ;;
killed) exit 255 ;;
silent) exit 3 ;;
hangs) kill -STOP $$ ;;
126) echo 'zsh: permission denied' >&2; exit 126 ;;
other) echo 'robosled 9 (protocol formats: 99)' ;;
*) echo 'robosled 9 (protocol formats: {FORMAT})' ;;
esac"#
    );
    s.fake("ssh", &ssh);
    s
}

/// Each pool peer is named with what its probe found: its robosled, none on its `PATH` (127),
/// no answer (the time limit, or 255: ssh's own failure, or the command there was killed, when the
/// line on stderr can be the far shell's), a robosled that failed there, or another format;
/// doctor's exit status is the same in each. Mutations: take 127 for a reachable peer; leave out
/// ssh's message; end a failure without a message in a colon.
#[test]
fn pool_peer_without_robosled_named() {
    const OTHER: &str = "not this version's format";
    const KILLED: &str = "no answer (ssh exited 255 without a message: the command there may have \
                          been killed)";
    let s = pooled("pool");
    let rows = [
        ("ok", format!("robosled 9 (protocol formats: {FORMAT})")),
        ("127", "no robosled on its PATH".into()),
        (
            "255",
            "no answer (ssh exited 255: ssh: connection refused)".into(),
        ),
        ("killed", KILLED.into()),
        ("hangs", "no answer within 10s".into()),
        ("silent", "reached, but robosled version exited 3".into()),
        (
            "126",
            "reached, but robosled version exited 126: zsh: permission denied".into(),
        ),
        (
            "other",
            format!("answers robosled 9 (protocol formats: 99), {OTHER}"),
        ),
    ];
    let mut wrong = Vec::new();
    for (mode, want) in rows {
        std::fs::write(s.0.join("bin/ssh.mode"), mode).unwrap();
        let (code, out, _) = doctor(&s.state(), &[]);
        let said = out.lines().find(|l| l.starts_with("pool peer "));
        let said = said.unwrap_or_default().to_owned();
        if code != 0 || said != format!("pool peer alpha: {want}") {
            wrong.push((mode, code, said));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The probe goes over the pool's own ssh: its options, the host, and the login-shell wrapper of
/// `pool-serve` with `version` in its place. Mutation: send a bare `robosled version`.
#[test]
fn pool_probe_uses_the_login_shell_wrapper() {
    let s = pooled("wrapper");
    std::fs::write(s.0.join("bin/ssh.mode"), "ok").unwrap();
    doctor(&s.state(), &[]);
    let argv = std::fs::read_to_string(s.0.join("bin/ssh.argv")).unwrap();
    let args: Vec<&str> = argv.lines().collect();
    let remote = r#"exec $SHELL -lc 'PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$HOME/.local/bin" exec robosled version'"#;
    assert_eq!(args[args.len() - 2..], ["alpha.example", remote], "{argv}");
    assert!(args.contains(&"BatchMode=yes") && args.contains(&"ConnectTimeout=3"));
}

/// Without `[pool]` there is no pool section and no ssh. Mutation: always probe.
#[test]
fn no_pool_no_ssh() {
    let s = pooled("no-pool");
    std::fs::remove_file(s.state().join("config.toml")).unwrap();
    let out = doctor(&s.state(), &[]).1;
    assert!(!out.contains("pool peer") && !s.0.join("bin/ssh.argv").exists());
}
