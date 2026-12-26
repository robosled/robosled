//! `robosled memory` through the built binary on a temporary state directory, with the headroom
//! fixed by its hook: a reserve set while a run waits reaches that run at its next attempt, a
//! value that is no whole percent is a usage error, and the reserve is printed with no state
//! directory too. Every command ends by itself within 30 s.
#![cfg(feature = "testhooks")]

#[path = "support/run.rs"]
mod support;

use std::cell::RefCell;
use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::process::Stdio;
use std::time::{Duration, Instant};

use support::{Run, Scratch, until};

/// What each run needs, and a headroom that holds both runs and 256 MiB more.
const NEED: &str = "512M";
const HEADROOM: &str = "1280";
/// A command that touches `$0.started` and waits for the file `$0`, at most 30 s.
const WAIT: &str = "touch \"$0.started\"; i=0; while [ ! -e \"$0\" ] && [ $i -lt 300 ]; do \
                    sleep 0.1; i=$((i+1)); done";

impl Scratch {
    /// `robosled run --mem 512M --label LABEL -- /bin/sh -c WAIT LABEL.release` under the
    /// headroom hook, its stderr in a file.
    fn job(&self, label: &str) -> Run {
        self.job_of(label, &["--mem", NEED])
    }

    /// [`Scratch::job`] with `mem` in place of its `--mem`.
    fn job_of(&self, label: &str, mem: &[&str]) -> Run {
        let (release, err) = (self.0.join(format!("{label}.release")), self.0.join(label));
        let mut cmd = self.command();
        cmd.env("ROBOSLED_TESTHOOK_HEADROOM_MIB", self.headroom());
        cmd.args(["run", "--restart=no", "--label", label])
            .args(mem);
        cmd.args(["--", "/bin/sh", "-c", WAIT]).arg(&release);
        cmd.stdin(Stdio::null()).stdout(Stdio::null());
        let child = cmd.stderr(File::create(&err).unwrap()).spawn().unwrap();
        Run {
            child: RefCell::new(child),
            err,
            release,
        }
    }

    /// The headroom its commands read: what the file `headroom` says, else `HEADROOM`.
    fn headroom(&self) -> String {
        std::fs::read_to_string(self.0.join("headroom")).unwrap_or(HEADROOM.into())
    }

    /// Whether the command of the run of `label` has started.
    fn started(&self, label: &str) -> bool {
        self.0.join(format!("{label}.release.started")).exists()
    }

    /// `robosled ARGS` to its end: its exit code, stdout and stderr.
    fn robosled(&self, args: &[&str]) -> (i32, String, String) {
        let mut cmd = self.command();
        cmd.env("ROBOSLED_TESTHOOK_HEADROOM_MIB", self.headroom());
        let out = cmd.args(args).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (
            out.status.code().unwrap(),
            text(out.stdout),
            text(out.stderr),
        )
    }

    /// Sets the memory with `args` and checks that it said so.
    fn memory(&self, args: &[&str]) {
        let (code, out, err) = self.robosled(&[&["memory"], args].concat());
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {out}");
    }

    /// Whether a ticket waits in `queue/`.
    fn waiting(&self) -> bool {
        let queue = std::fs::read_dir(self.state().join("queue"));
        queue.into_iter().flatten().count() > 0
    }

    /// A holding, then B waiting under `hold` for 3 s with its ticket queued, then B starting
    /// within 1.5 s of `free`.
    fn waits_then_starts(&self, hold: &[&str], free: &[&str]) {
        let a = self.job("A");
        until("A's command", || self.started("A"));
        self.memory(hold);
        let b = self.job("B");
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            assert!(
                !self.started("B"),
                "B started under {hold:?}: {}",
                b.stderr()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(self.waiting(), "B's ticket is not waiting: {}", b.stderr());
        self.memory(free);
        let end = Instant::now() + Duration::from_millis(1500);
        while !self.started("B") {
            assert!(Instant::now() < end, "B still waits after {free:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!((a.finish(), b.finish()), (0, 0), "{}", b.stderr());
    }
}

/// 25 % keeps a quarter of the machine free, so B waits beside A, which runs on; back at 0 %,
/// B's next attempt admits it. Mutation: the verb skips the write, and B starts at once.
#[test]
fn memory_percent_then_zero_admits() {
    Scratch::new("percent").waits_then_starts(&["25%"], &["0%"]);
}

/// What is no whole percent from 0 to 100 written with `%` is a usage error that writes nothing.
#[test]
fn memory_values() {
    let s = Scratch::new("values");
    for arg in ["101%", "20", "max", "config", "-1%", "+5%", "--reserve=4G"] {
        let (code, out, err) = s.robosled(&["memory", arg]);
        assert_eq!((code, out.as_str()), (64, ""), "{arg}: {err}");
        assert!(!s.state().exists(), "{arg}");
    }
}

/// With no state directory, `robosled memory` prints the reserve and what everything outside
/// robosled uses, and creates nothing; a setting creates the directory, as a run does, and writes
/// the percent, which the print then shows.
#[test]
fn memory_print_needs_no_state_dir() {
    let s = Scratch::new("fresh");
    let (code, out, err) = s.robosled(&["memory"]);
    let (head, outside) = (
        "robosled: memory reserve 0 % of ",
        " (0 MiB) kept free; everything outside robosled uses ",
    );
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(out.starts_with(head) && out.contains(outside), "{out}");
    assert!(!s.state().exists());
    s.memory(&["20%"]);
    let settings = std::fs::read_to_string(s.state().join("settings")).unwrap();
    assert!(settings.contains(r#""reserve_pct":20"#), "{settings}");
    let (_, out, _) = s.robosled(&["memory"]);
    assert!(
        out.starts_with("robosled: memory reserve 20 % of "),
        "{out}"
    );
}

/// A hold that cannot be opened costs the print what everything outside robosled uses, and a line
/// says so; a setting still refuses. Mutation: refuse the print too (75).
#[test]
fn memory_prints_without_the_holds() {
    let s = Scratch::new("holds");
    s.memory(&["20%"]);
    let holds = s.state().join("holds");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&holds)
        .unwrap();
    let mut hold = std::fs::OpenOptions::new();
    let name = holds.join("01791720000000000000-0000004711-000001-x");
    hold.write(true)
        .create(true)
        .mode(0o000)
        .open(name)
        .unwrap();
    let (code, out, err) = s.robosled(&["memory"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("robosled: memory reserve 20 % of ") && !out.contains("outside"));
    assert!(
        err.starts_with("robosled: memory: the running jobs cannot be read: "),
        "{err}"
    );
    assert_eq!(s.robosled(&["memory", "30%"]).0, 75);
}

/// `stats --fit` counts what admission does, under a reserve set as a user sets it: of three runs
/// with the learned need, the two it says have room run and the third waits; it says two while they
/// run, and what a running job uses is room. Mutations: round the count up; read the configuration
/// without the settings; count in the room of this moment; leave the live holds out → 2 at the end.
#[test]
fn the_count_that_fits_is_what_admission_starts() {
    let s = Scratch::new("fit");
    s.memory(&["10%"]);
    let kept = robosled_core::config::machine().ok().unwrap().total.0 / 10;
    std::fs::write(s.0.join("headroom"), (kept + 1280).to_string()).unwrap();
    let now = s.store().now_ns().0;
    let labels = ["a", "b", "c"].map(|repo| format!("npm test@{repo}"));
    let rest = r#""waited_s":0,"ran_s":1,"mem_peak_kib":524288}"#;
    let line = |l| format!("{{\"time_ns\":{now},\"label\":\"{l}\",{rest}\n");
    let runs = labels.each_ref().map(line).concat().repeat(3);
    let log = s.state().join("log");
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&log);
    std::fs::write(log.join("runs.jsonl"), runs).unwrap();
    let fits = |n, when| {
        let (code, out, err) = s.robosled(&["stats", "--fit"]);
        assert_eq!((code, err.as_str()), (0, ""), "{when}");
        assert!(
            out.contains(&format!("\n    {n}  npm test  512 MiB each\n")),
            "{when}: {out}"
        );
    };
    fits(2, "before");
    let [a, b, c] = labels.each_ref().map(|l| {
        let run = s.job_of(l, &[]);
        until("a run's start or wait", || {
            s.started(l) || run.stderr().contains("waiting for mem")
        });
        run
    });
    assert_eq!(labels.each_ref().map(|l| s.started(l)), [true, true, false]);
    fits(2, "while two run");
    assert_eq!([a, b, c].map(|r| r.finish()), [0, 0, 0]);
    let _hold = s.publish_hold(b"other");
    let mut holds = std::fs::read_dir(s.state().join("holds")).unwrap();
    let path = holds.next().unwrap().unwrap().path();
    let body = std::fs::read_to_string(&path).unwrap();
    let body = body.replace(r#""footprint_mib":0"#, r#""footprint_mib":512"#);
    std::fs::write(path, body).unwrap();
    fits(3, "while a job uses 512 MiB");
}
