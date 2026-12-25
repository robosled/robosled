//! A run this machine cannot take, through the built binary with a canned `ssh` first on `PATH`:
//! its label's `needs` are checked here first, and it goes at once to a machine that has them, by
//! the order, or is refused with what is missing where. Nothing is held here, so a run that this
//! machine can take starts at once.
#![cfg(feature = "testhooks")]

#[path = "support/home.rs"]
mod home;

use std::time::Duration;

use home::run::calm;
use home::{ALPHA, ANYWHERE, BOUND, Home, OFFER, POOL, READY, Run, SETTLE, kill, until};

const LACKS: &str =
    "robosled: cannot run here: test -d /no-such-dir failed, no-such-program not found";
const QUEUED: &str = r#"{"ev":"queued","exp_s":5,"arrival":1}"#;
/// A run that has waited 120 s: a `ready` passes the confirm test.
const OLD: [&str; 2] = ["--age", "120000"];

/// A home whose label `t` has `needs`, this machine idle; its command makes the file `ran`.
fn home(name: &str, pool: &str, needs: &str) -> (Home, String) {
    let h = Home::new(name, pool, &format!("{ANYWHERE}needs = [{needs}]\n"), false);
    h.s.readings(&calm(0));
    let ran = h.marker("ran").0;
    (h, ran)
}

fn failing(name: &str, pool: &str) -> (Home, String) {
    home(name, pool, r#""test -d /no-such-dir", "no-such-program""#)
}

/// With what the label needs here nobody is asked; with a failed check the run goes at once to the
/// first machine of the order that admits it, though another comes first by name and answered first,
/// and never starts here. Mutations: start here whatever failed; leave the order out.
#[test]
fn a_failed_check_here_sends() {
    let (h, ran) = home("away-has", POOL, r#""sh", "test -d /""#);
    let run = h.wait("t", &["--mem", "1M", "--", "touch", &ran]);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!((h.sessions(None), h.marker("ran").1), (0, 0));
    assert!(std::path::Path::new(&ran).exists());

    let (h, ran) = failing("away-sends", POOL);
    let order = r#"{"order":{"machines":["BETA","ALPHA"]}}"#;
    h.script("shuntman", &format!("#!/bin/sh\necho '{order}'\n"));
    for host in ["alpha", "beta"] {
        let machine = format!(r#","machine":"{}"}}"#, host.to_uppercase());
        let offer = OFFER.replace('}', &machine);
        h.set(host, "answer", &format!("{offer}\n{READY}"));
    }
    h.set("beta", "delay", "0.5");
    let run = h.wait("t", &["--mem", "1M", "--", "touch", &ran]);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let err = run.stderr();
    assert!(
        err.contains(&format!("{LACKS}; asking alpha, beta\n")),
        "{err}"
    );
    assert!(err.contains("robosled: sent to beta"), "{err}");
    assert!(
        h.record("alpha", 0, "stdin")
            .lines()
            .all(|l| !l.contains("go "))
    );
    assert!(!std::path::Path::new(&ran).exists());
}

/// A machine that admits the run is not kept waiting by an earlier one that only queued it; with
/// only queued ones the run waits there. Mutation: wait for the first of the order alone.
#[test]
fn waits_there_and_takes_the_first_admitted() {
    let (h, ran) = failing("away-waits", POOL);
    h.set("alpha", "answer", &format!("{OFFER}\n{QUEUED}"));
    h.set(
        "beta",
        "answer",
        &format!("{OFFER}\n{QUEUED}\nsync\n{READY}"),
    );
    let run = h.wait("t", &["--", "touch", &ran]);
    until("both queued", || {
        ["alpha", "beta"]
            .iter()
            .all(|n| h.record(n, 0, "said").contains("queued"))
    });
    std::thread::sleep(SETTLE);
    assert_eq!((h.gos(), h.tickets().len()), (0, 0), "{}", run.stderr());
    h.set("beta", "sync", "");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(run.stderr().contains("robosled: sent to beta"));
}

/// `robosled run FLAGS -- touch RAN` is refused, its last line LACKS and `why`; RAN is never made.
fn refused(h: &Home, flags: &[&str], ran: &str, why: &str) {
    let run = h.wait("t", &[flags, &["--", "/usr/bin/touch", ran]].concat());
    is_refused(&run, ran, why);
}

fn is_refused(run: &Run, ran: &str, why: &str) {
    let (code, err) = (run.exited(BOUND * 3), run.stderr());
    let last = format!("{LACKS}; {why}");
    assert_eq!((code, err.lines().last()), (Some(75), Some(&*last)));
    assert!(!std::path::Path::new(ran).exists());
}

/// With nobody to take it the run is refused, 75, and the line names what is missing where; so is
/// one whose `--timeout` ends, here or in a peer, `--on-timeout run` included, and one that the only
/// machine left did not take after all. A pack that fails here is not the peer's doing.
/// Mutations: run it here on a timeout; ask that machine again; name every hand-back alike.
#[test]
fn nobody_can_refuses_by_name() {
    let missing =
        r#"{"ev":"offer","missing":["docker info"],"bases":[],"prepared":false,"system":"x"}"#;
    let ready = format!("{OFFER}\n{READY}");
    let (h, ran) = failing("away-nobody", &POOL.replace("\"alpha\"", "\"down\""));
    h.set("beta", "answer", missing);
    let why = "alpha: asleep, unreachable or without Robosled; beta: missing docker info";
    refused(&h, &[], &ran, why);

    let (h, ran) = failing("away-timeout", POOL);
    h.set("alpha", "answer", &format!("{OFFER}\n{QUEUED}"));
    h.set("beta", "answer", r#"{"ev":"withdrawn","why":"timeout"}"#);
    let late = "no room within the --timeout";
    let why = format!("alpha: {late}; beta: {late}");
    refused(&h, &["--timeout", "3s", "--on-timeout", "run"], &ran, &why);

    let (h, ran) = failing("away-dropped", POOL);
    h.set("alpha", "answer", &ready);
    h.set("alpha", "verdict", "refused");
    h.set("beta", "answer", missing);
    let why = "alpha: did not take the run; beta: missing docker info";
    refused(&h, &[], &ran, why);
    assert_eq!(h.sessions(Some("alpha")), 1);

    let path = std::env::var("PATH").unwrap();
    let git = format!("PATH='{path}' exec git \"$@\"\n");
    let (h, ran) = failing("away-snapshot", ALPHA);
    let fails = "case \"$*\" in *pack-objects*) exit 1;; esac";
    h.script("git", &format!("#!/bin/sh\n{fails}\n{git}"));
    h.set("alpha", "answer", &ready);
    let why = "alpha: the run's snapshot or pack for alpha failed here";
    refused(&h, &[], &ran, why);
}

/// A run this machine cannot take that may not leave either is refused, and the line says why: an
/// `.env*` file, there from the start or made while the run waits elsewhere, or a variable its
/// label does not send. Nobody is asked before that is known. Mutations: start it here; ask first.
#[test]
fn what_may_not_leave_is_refused_with_the_reason() {
    let ready = format!("{OFFER}\n{READY}");
    for (name, flags, why) in [
        (
            "away-env-file",
            &[][..],
            "with files that do not travel: .env",
        ),
        (
            "away-variable",
            &["--needs-env", "A"],
            "A does not travel (env in needs.toml)",
        ),
    ] {
        let (h, ran) = failing(name, ALPHA);
        if flags.is_empty() {
            std::fs::write(h.repo().join(".env"), "").unwrap();
        }
        h.set("alpha", "answer", &ready);
        let run = h.wait("t", &[flags, &["--", "/usr/bin/touch", &ran]].concat());
        is_refused(&run, &ran, &format!("it may not leave: {why}"));
        let err = run.stderr();
        assert!(
            !err.contains("asking") && !err.contains("stays here"),
            "{err}"
        );
        assert_eq!(h.sessions(None), 0);
    }
    let (h, ran) = failing("away-env-later", POOL);
    let waits = format!("{OFFER}\n{QUEUED}");
    h.set("alpha", "answer", &format!("{waits}\nsync\n{READY}"));
    h.set("beta", "answer", &waits);
    let run = h.wait("t", &["--", "/usr/bin/touch", &ran]);
    until("queued", || h.record("alpha", 0, "said").contains("queued"));
    std::fs::write(h.repo().join(".env"), "").unwrap();
    h.set("alpha", "sync", "");
    assert_eq!(run.exited(BOUND), Some(75), "{}", run.stderr());
    let why = "; it may not leave: with files that do not travel: .env";
    assert!(run.stderr().contains(why), "{}", run.stderr());
    assert_eq!((h.gos(), std::path::Path::new(&ran).exists()), (0, false));
}

/// A repeatable run lost with its machine never starts here either: the machines left are asked,
/// and it is refused when none is. Mutation: back in the queue here.
#[test]
fn a_lost_run_never_starts_here() {
    let (h, ran) = failing("away-lost-run", ALPHA);
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    h.set("alpha", "verdict", "lost=worker");
    let run = h.wait("t", &["--", "/usr/bin/touch", &ran]);
    is_refused(&run, &ran, "alpha: lost mid-run");
    assert!(!run.stderr().contains("queue here"), "{}", run.stderr());
    assert_eq!(h.sessions(None), 1);
}

/// A run handed back that can no longer be offered is refused, with room here too. Mutation: wait
/// here when there is no pool any more.
#[test]
fn a_run_handed_back_never_starts_here() {
    let (h, ran) = failing("away-back", ALPHA);
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    h.set("alpha", "verdict", "refused");
    h.set("alpha", "hold", "6");
    let run = h.wait("t", &["--mem", "1M", "--", "touch", &ran]);
    until("the go", || h.gos() == 1);
    std::fs::write(h.s.state().join("config.toml"), "pool = 1\n").unwrap();
    let why = "it can no longer be sent; alpha: did not take the run";
    is_refused(&run, &ran, why);
}

/// A check that does not answer counts for nothing here: the run says so and starts here; and the
/// time it took is not the run's `--timeout`, for one that goes away either. Mutations: count such a
/// check as failed; count the checks in the `--timeout` of the wait here, or of the one there.
#[test]
fn a_check_without_an_answer_stays_here() {
    let (h, ran) = home("away-hangs", POOL, r#""sleep 60""#);
    let (away, _) = home("away-too", POOL, r#""sleep 60", "test -d /no-such-dir""#);
    away.set("beta", "answer", &format!("{OFFER}\n{READY}"));
    let flags = ["--mem", "1M", "--timeout", "9s", "--", "touch", &ran];
    let (run, sent) = (h.wait("t", &flags), away.wait("t", &flags));
    let (code, err) = (run.exited(BOUND), run.stderr());
    assert_eq!((code, h.sessions(None)), (Some(0), 0), "{err}");
    let line = "robosled: sleep 60 gave no answer here, so it is not counted as missing";
    assert!(err.contains(line), "{err}");
    assert!(std::path::Path::new(&ran).exists());
    assert_eq!(sent.exited(BOUND), Some(0), "{}", sent.stderr());
    assert!(sent.stderr().contains("sent to beta"));
}

/// A machine that is reached but slow, or whose check gave no answer, is asked again, for a minute in
/// all, and then named with what it did not answer. Mutations: drop it at once; ask without an end.
#[test]
fn a_slow_machine_is_asked_again() {
    let (slow, ran) = failing("away-slow", ALPHA);
    slow.set("alpha", "delay", "17");
    let (never, not) = failing("away-never", ALPHA);
    let silent = r#"["docker info gave no answer"]"#;
    never.set("alpha", "answer", &OFFER.replace("[]", silent));
    let told = never.wait("t", &["--", "touch", &not]);
    let run = slow.wait("t", &["--", "touch", &ran]);
    let line = "alpha: no answer to the offer; asking it again for up to a minute";
    until("the first answer's end", || run.stderr().contains(line));
    slow.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    slow.set("alpha", "delay", "0");
    // The next session may have read the delay already.
    let (code, err) = (run.exited(BOUND * 2), run.stderr());
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(err.matches(line).count(), 1, "{err}");
    is_refused(&told, &not, "alpha: docker info gave no answer");
    let n = never.sessions(None);
    assert!((2..20).contains(&n), "{n}");
}

/// A machine lost while the run waited there has a minute to come back, each time: one that cannot be
/// reached at first is asked again, and so is one lost anew after it had the run for over a minute.
/// Mutations: drop it when the next session cannot connect; count one minute for the whole run.
#[test]
fn a_lost_machine_has_its_own_minute() {
    let (h, ran) = failing("away-lost", ALPHA);
    h.set("alpha", "answer", &format!("{OFFER}\n{QUEUED}"));
    let run = h.wait("t", &["--", "touch", &ran]);
    let queued = |n| h.record("alpha", n, "said").contains("queued");
    until("queued there", || queued(0));
    let ssh = std::fs::read_to_string(h.shim.join("ssh")).unwrap();
    h.script("ssh", "#!/bin/sh\nexit 255\n");
    kill("-KILL", &h.record("alpha", 0, "pid"));
    std::thread::sleep(Duration::from_secs(8));
    h.script("ssh", &ssh);
    until("queued there again", || queued(1));
    std::thread::sleep(Duration::from_secs(61));
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    kill("-KILL", &h.record("alpha", 1, "pid"));
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let line = "alpha: lost while the run waited there; asking it again for up to a minute";
    assert_eq!(run.stderr().matches(line).count(), 2, "{}", run.stderr());
}

/// A machine whose ssh does not start is asked again, for the same minute. Mutations: drop it at the
/// first failure; wait without counting one.
#[test]
fn ssh_that_does_not_start_is_tried_again() {
    let (mut h, ran) = failing("away-no-ssh", ALPHA);
    let path = format!("#!/bin/sh\nPATH='{}'\n", std::env::var("PATH").unwrap());
    h.script("git", &format!("{path}exec git \"$@\"\n"));
    let ssh = std::fs::read_to_string(h.shim.join("ssh")).unwrap();
    std::fs::remove_file(h.shim.join("ssh")).unwrap();
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    let shim = h.shim.to_str().unwrap().to_owned();
    h.env.push(("PATH", shim.leak()));
    let run = h.wait("t", &["--", "/usr/bin/touch", &ran]);
    let line = "alpha: ssh did not start here; asking it again for up to a minute";
    until("the first try", || run.stderr().contains(line));
    h.script("ssh", &ssh.replace("#!/bin/sh\n", &path));
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
}

/// While it waits there the run shows in `status`, and a machine lost meanwhile is asked again; a
/// signal ends the run and its sessions, and the local record has how it ended. Mutations: drop a
/// machine once it is lost; publish nothing until it is sent; record no end of a run without a ticket.
#[test]
fn a_run_away_is_seen_and_ends() {
    let config = format!("{ALPHA}[telemetry]\nenabled = true\n");
    let (h, ran) = failing("away-seen", &config);
    // The first run ever makes the state directory one that a record goes into.
    let first = h.wait("plain", &["--mem", "1M"]);
    assert_eq!(first.exited(BOUND), Some(0), "{}", first.stderr());
    h.set("alpha", "answer", &format!("{OFFER}\n{QUEUED}"));
    let queued = |n| {
        until("queued there", || {
            h.record("alpha", n, "said").contains("queued")
        })
    };
    let logged = |event: &str| {
        let log = std::fs::read_to_string(h.s.state().join("telemetry/events.jsonl")).unwrap();
        assert!(log.contains(&format!("\"e\":\"{event}\"")), "{log}");
    };
    let run = h.wait("t", &["--", "touch", &ran]);
    queued(0);
    std::thread::sleep(SETTLE);
    let status = h.s.command().arg("status").output().unwrap().stdout;
    let status = String::from_utf8_lossy(&status);
    assert!(status.contains("asking alpha to run t ("), "{status}");
    kill("-KILL", &h.record("alpha", 0, "pid"));
    queued(1);
    kill("-TERM", &run.child.borrow().id().to_string());
    assert_eq!(run.exited(BOUND), Some(143), "{}", run.stderr());
    assert!(h.ended("alpha", 1));
    logged("interrupted");
    h.set("alpha", "answer", r#"{"ev":"withdrawn","why":"cancelled"}"#);
    refused(&h, &[], &ran, "alpha: withdrawn: cancelled");
    h.set("alpha", "answer", r#"{"ev":"withdrawn","why":"asleep"}"#);
    refused(&h, &[], &ran, "alpha: asleep");
    logged("refused");
}

/// A run that this machine cannot take and whose `.env` files no machine may get is refused, and one
/// machine that may not get them is named and not asked. Mutation: let such a run wait here.
#[test]
fn env_files_that_nobody_may_get_refuse() {
    for (to, why) in [
        (
            "",
            "it may not leave: no machine may get its .env files (env_files_to)",
        ),
        (
            "beta",
            "alpha: may not get .env files (env_files_to); beta: missing node",
        ),
    ] {
        let to = if to.is_empty() {
            "[]".into()
        } else {
            format!("[\"{to}\"]")
        };
        let pool = POOL.replacen('\n', &format!("\nenv_files_to = {to}\n"), 1);
        let needs = r#""test -d /no-such-dir", "no-such-program""#;
        let needs = format!("{ANYWHERE}env_files = [\".env\"]\nneeds = [{needs}]\n");
        let h = Home::new("away-env", &pool, &needs, false);
        h.s.readings(&calm(0));
        h.set(
            "beta",
            "answer",
            r#"{"ev":"offer","missing":["node"],"bases":[],"prepared":false,"system":"x"}"#,
        );
        refused(&h, &[], &h.marker("ran").0, why);
        assert_eq!(h.sessions(Some("alpha")), 0);
    }
}

/// A machine that shuntman says takes no jobs is not asked, once it has said its name, and never gets
/// a run, whether this machine can take the run or not; with nobody else the run is refused, that
/// machine named as asleep. An old look, which has this machine as away too, says nothing. Mutations:
/// ask it all the same; send to it when it answers for the first time; believe an old look.
#[test]
fn a_sleeping_machine_gets_nothing() {
    let here = robosled_sys::host::machine_name().unwrap();
    let says = |h: &Home, awake: &[&str]| {
        let machine = |m: &str| serde_json::json!({"machine": m, "available": awake.contains(&m)});
        let machines = [&*here, "ALPHA", "BETA"].map(machine);
        let doc = serde_json::json!({ "machines": machines });
        h.script("shuntman", &format!("#!/bin/sh\necho '{doc}'\n"));
        for host in ["alpha", "beta"] {
            let name = format!(r#","machine":"{}"}}"#, host.to_uppercase());
            let offer = OFFER.replace('}', &name);
            h.set(host, "answer", &format!("{offer}\n{READY}"));
        }
    };
    let asked = |h: &Home| ["alpha", "beta"].map(|n| h.sessions(Some(n)));

    let (h, ran) = failing("away-asleep", POOL);
    says(&h, &[&here]);
    let asleep = "asleep or its pool is off, says shuntman";
    let why = format!("alpha: {asleep}; beta: {asleep}");
    // Their names are not known before they answer; after that nobody wakes them.
    for _ in 0..2 {
        refused(&h, &[], &ran, &why);
        assert_eq!((asked(&h), h.gos()), ([1, 1], 0));
    }
    for (awake, sessions) in [(&[&*here, "BETA"][..], [1, 2]), (&[], [2, 3])] {
        says(&h, awake);
        let run = h.wait("t", &["--", "touch", &ran]);
        assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
        assert_eq!(asked(&h), sessions, "{}", run.stderr());
    }

    // The same for a run that waits here.
    let mut waits = Home::new("away-asleep-waits", POOL, ANYWHERE, true);
    says(&waits, &[&here]);
    let run = waits.wait("t", &OLD);
    until("both answers", || {
        ["alpha", "beta"].iter().all(|n| waits.ended(n, 0))
    });
    std::thread::sleep(SETTLE);
    assert_eq!(waits.gos(), 0, "{}", run.stderr());
    drop(waits.hold.take());
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(!run.stderr().contains("sent to"), "{}", run.stderr());
}

/// A run that asks the other machines is cancelled by the id `status` shows: it ends as a waiting
/// one does, and its session with it. Mutation: do not look for the cancel while asking.
#[test]
fn cancel_ends_an_asking_run() {
    let (h, ran) = failing("away-cancel", ALPHA);
    h.set("alpha", "answer", &format!("{OFFER}\n{QUEUED}"));
    let run = h.wait("t", &["--", "touch", &ran]);
    h.first("alpha", "said");
    let robosled = |args: &[&str]| h.s.command().args(args).output().unwrap();
    let doc = robosled(&["status", "--json"]).stdout;
    let doc: serde_json::Value = serde_json::from_slice(&doc).unwrap();
    let id = doc["sent"][0]["id"].as_str().unwrap();
    assert!(robosled(&["cancel", "--", id]).status.success());
    assert_eq!(run.exited(BOUND), Some(75), "{}", run.stderr());
    assert!(
        run.stderr()
            .ends_with("\nrobosled: the request was cancelled\n")
    );
    assert!(h.ended("alpha", 0) && h.gos() == 0);
}
