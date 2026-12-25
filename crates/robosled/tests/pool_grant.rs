//! A waiting run's grant to one peer, through the built binary with the canned `ssh` first on
//! `PATH`: exactly one `go` among sessions that answer `ready` together, none once the run
//! was admitted here, the place a refused run comes back to, and a forced start. Every run waits
//! behind a hold of this test's until the test lets go of it.
#![cfg(feature = "testhooks")]

#[path = "support/home.rs"]
mod home;

use std::os::unix::fs::DirBuilderExt;
use std::time::{Duration, Instant};

use home::{
    ALPHA, ANYWHERE, BOUND, Home, LINE, OFFER, POOL, READY, SETTLE, kill, lines, settled, until,
    within,
};

/// A run that has waited 120 s: a `ready` passes the confirm test.
const OLD: [&str; 2] = ["--age", "120000"];

/// Both peers answer `ready` in the same step: one `go` in all, and the other session ends within
/// 1 s of it, while the granted run still waits 2 s for its end mark. Mutation: leak the other
/// sessions (`mem::forget` instead of drop), and the other stays open past the run.
#[test]
fn one_grant_under_two_ready() {
    let h = Home::new("two-ready", POOL, ANYWHERE, true);
    for host in ["alpha", "beta"] {
        h.set(host, "answer", &format!("{OFFER}\n{READY}"));
        h.set(host, "hold", "2");
    }
    let run = h.wait("t", &OLD);
    until("a go", || h.gos() == 1);
    let other = || h.ended("alpha", 0) || h.ended("beta", 0);
    within(Duration::from_secs(1), "the other session's end", other);
    assert_eq!(run.exited(Duration::ZERO), None, "{}", run.stderr());
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(h.gos(), 1);
}

/// A `ready` that comes before the confirm test passes is declined, and the peer is offered the
/// run again once it would pass, not at the next waiting line: a run that has waited 57 s, whose
/// `prepare` takes 60 s there, goes about 61 s after its arrival, under 80 s. Mutations: offer only
/// at the waiting lines, and it goes at the next, 87 s or later; leave out what the peer says of
/// `prepare`, and it goes after 120 s. The local record has what kept it here, and that the machine
/// was lost.
#[test]
fn early_ready_offered_again_when_due() {
    let needs = format!("{ANYWHERE}prepare = \"true\"\n");
    let config = format!("{ALPHA}[telemetry]\nenabled = true\n");
    let h = Home::new("early-ready", &config, &needs, true);
    h.set("alpha", "verdict", "lost=lease");
    let offer = OFFER.replace('}', r#","prepare_s":60}"#);
    h.set("alpha", "answer", &format!("{offer}\n{READY}"));
    let run = h.wait("t", &["--age", "57000", "--restart=no"]);
    assert_eq!(
        run.exited(Duration::from_secs(40)),
        Some(69),
        "{}",
        run.stderr()
    );
    let err = run.stderr();
    let waited = err
        .split("sent to alpha (waited 1m")
        .nth(1)
        .and_then(|r| r.get(..2));
    let secs: u64 = waited.and_then(|s| s.parse().ok()).expect(&err);
    assert!(secs < 20, "{err}");
    assert_eq!(h.gos(), 1);
    assert!(event(&h, "declined")["ship_s"].as_f64() > Some(60.0));
    assert_eq!(event(&h, "returned")["end"], "lost");
}

/// With room here the run starts here and no peer is asked. Without, it goes to a peer with room as
/// soon as that has answered, and the local record says what was compared and how long it took.
/// Mutations: open the sessions before the first step; a least wait before a run may go.
#[test]
fn here_first_then_at_once() {
    let config = format!("{ALPHA}[telemetry]\nenabled = true\n");
    let mut h = Home::new("at-once", &config, ANYWHERE, true);
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    let at = Instant::now();
    let run = h.wait("t", &[]);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(at.elapsed() < Duration::from_secs(10), "{:?}", at.elapsed());
    assert_eq!((h.gos(), h.sessions(None)), (1, 1), "{}", run.stderr());
    assert!(event(&h, "sent")["ship_s"].as_f64() > Some(0.0));
    let returned = event(&h, "returned");
    assert_eq!(
        (&returned["end"], &returned["exit"]),
        (&"exit".into(), &0.into())
    );
    h.hold = None;
    let run = h.wait("t", &["--mem", "1M"]);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(h.sessions(None), 1, "{}", run.stderr());
}

/// Of two peers with room the first in shuntman's order takes the run, though the other answered
/// first and comes first by name; one that has not answered 3 s after it was asked is passed over.
/// This machine, first in the order, is not one to wait for. Mutations: take the first `ready`; wait
/// for the first in the order without a bound; keep this machine in the order.
#[test]
fn the_order_picks_between_equals() {
    let here = robosled_sys::host::machine_name().unwrap();
    let rows = [
        (["GAMMA", "BETA", "ALPHA"], "1", "beta", 25),
        (["GAMMA", "BETA", "ALPHA"], "12", "alpha", 25),
        ([&here, "ALPHA", "BETA"], "12", "alpha", 2),
    ];
    for (i, (machines, delay, to, within_s)) in rows.into_iter().enumerate() {
        let order = serde_json::json!({"order": {"set_ms": 1, "machines": machines}});
        let h = Home::new(&format!("order-{i}"), POOL, ANYWHERE, true);
        h.script(
            "shuntman",
            &format!("#!/bin/sh\n[ \"$*\" = 'status --json' ] && echo '{order}'\n"),
        );
        for host in ["alpha", "beta"] {
            let machine = format!(r#","machine":"{}"}}"#, host.to_uppercase());
            let offer = OFFER.replace('}', &machine);
            h.set(host, "answer", &format!("{offer}\n{READY}"));
        }
        h.set("beta", "delay", delay);
        let run = h.wait("t", &[]);
        h.first("alpha", "said");
        let ended = run.exited(Duration::from_secs(within_s));
        assert_eq!(ended, Some(0), "row {i}: {}", run.stderr());
        assert!(
            run.stderr().contains(&format!("sent to {to} ")),
            "{}",
            run.stderr()
        );
        assert_eq!(h.gos(), 1);
    }
}

/// The first event `e` that the runs of `h` recorded.
fn event(h: &Home, e: &str) -> serde_json::Value {
    let events = std::fs::read_to_string(h.s.state().join("telemetry/events.jsonl")).unwrap();
    let mut all = (events.lines()).map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
    all.find(|l| l["e"] == e).expect(&events)
}

/// A run started by hand here while a peer says `ready` runs in one place. Stopped meanwhile, it wakes
/// to both: the step that admits it here wins, every session ends within 1 s and no `go` is written;
/// a step that finds the admission section held admits nothing, and the run goes there and never
/// starts here. Mutations: ask for the taken run before the step's result, and a `go` is written;
/// wait here again once a sent run has ended there, and it runs in both places.
#[test]
fn local_admission_races_ready() {
    for (held, want) in [(false, (1, 0)), (true, (0, 1))] {
        let h = Home::new(&format!("local-race-{held}"), ALPHA, ANYWHERE, true);
        h.set("alpha", "answer", &format!("{OFFER}\nsync\n{READY}"));
        let ran = h.marker("ran").0;
        let command = ["--", "/bin/sh", "-c", "echo >> \"$0\"", &ran];
        let run = h.wait("t", &[&OLD[..], &command].concat());
        h.first("alpha", "req");
        let pid = run.child.borrow().id().to_string();
        // Stopped outside the admission section, which the test holds meanwhile: stopped inside it,
        // the run would keep it held, and `start` would refuse.
        let store = h.s.store();
        let section = store.enter(BOUND).ok().unwrap();
        assert!(kill("-STOP", &pid));
        // The signal takes effect at the run's next return from the kernel, which may be from taking
        // the section.
        until("the stop", || {
            let mut ps = std::process::Command::new("ps");
            let stat = ps.args(["-o", "stat=", "-p", &pid]).output().unwrap();
            stat.stdout.trim_ascii_start().starts_with(b"T")
        });
        drop(section);
        let out = h.s.command().args(["status", "--json"]).output().unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let id = doc["tickets"][0]["id"].as_str().unwrap().to_owned();
        // `start` waits for the run to start; its request is what the run's next step reads.
        let mut start = h.s.command().args(["start", &id]).spawn().unwrap();
        let requests = || std::fs::read_dir(h.s.state().join("start")).map(Iterator::count);
        until("the start request", || requests().unwrap_or(0) == 1);
        // `start` publishes its request inside the section: once the test has it, `start` is out, and
        // nothing but the test keeps the run's step from it.
        let section = store.enter(BOUND).ok().unwrap();
        let section = held.then_some(section);
        h.set("alpha", "sync", "");
        until("the ready", || {
            h.record("alpha", 0, "said").contains("ready")
        });
        assert!(kill("-CONT", &pid));
        if held {
            until("the go", || h.gos() == 1);
        } else {
            within(Duration::from_secs(1), "the session's end", || {
                h.ended("alpha", 0)
            });
        }
        drop(section);
        assert!(start.wait().unwrap().success());
        assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
        // How often the command ran here, and was sent there.
        let places = (h.marker("ran").1, h.gos());
        assert_eq!(places, want, "held: {held}: {}", run.stderr());
    }
}

/// The first `go` is refused there: the run comes back ahead of a run published meanwhile, its
/// first arrival kept, and alpha, backed off, is offered nothing at that line or the next, so one
/// pack in all. Mutations: requeue with no arrival, and it comes back behind that run; no backoff
/// on `refused`, and alpha is offered the run again at once.
#[test]
fn requeue_keeps_first_arrival() {
    let h = Home::new("requeue-place", ALPHA, ANYWHERE, true);
    h.set("alpha", "answer", &format!("{OFFER}\nsync\n{READY}"));
    h.set("alpha", "verdict", "refused");
    let run = h.wait("t", &OLD);
    h.first("alpha", "req");
    let later = h.wait("later", &[]);
    until("the later run's line", || lines(&later) == 1);
    h.set("alpha", "sync", "");
    until("the second wait's line", || lines(&run) == 2);
    let err = run.stderr();
    let second = err.lines().filter(|l| l.starts_with(LINE)).nth(1).unwrap();
    assert!(second.contains(": position 1 "), "{err}");
    assert!(
        err.contains("alpha did not take the run; back in the queue here"),
        "{err}"
    );
    std::thread::sleep(SETTLE);
    assert_eq!(h.sessions(Some("alpha")), 1, "{err}");
    settled(&run, 3);
    assert_eq!((h.sessions(Some("alpha")), h.gos()), (1, 1));
}

/// A machine that does not say that it ended a cancelled run: the run ends here after 10 s, and says
/// so. Mutation: end it here as if the machine had.
#[test]
fn unconfirmed_cancel_is_said() {
    let h = Home::new("unconfirmed", ALPHA, ANYWHERE, true);
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    h.set("alpha", "hold", "60");
    let run = h.wait("t", &[]);
    until("the send", || run.stderr().contains("sent to alpha"));
    let away = std::fs::read_dir(h.s.state().join("pool/away")).unwrap();
    let id = away.last().unwrap().unwrap().file_name();
    let out = h.s.command().arg("cancel").arg(id).output().unwrap();
    assert!(out.status.success());
    assert_eq!(run.exited(BOUND), Some(75), "{}", run.stderr());
    let line = "robosled: alpha did not confirm the cancel; it may still be running there";
    assert!(run.stderr().contains(line), "{}", run.stderr());
}

/// A forced start there, 1 s after the run's arrival here, is granted without the confirm test. Its
/// pack follows `go`, and none of it is read as a line, which would hide `go` from the count.
/// Mutation: the shim takes the last number of `go` alone, and the pack is empty.
#[test]
fn forced_ready_skips_test() {
    let h = Home::new("forced", ALPHA, ANYWHERE, true);
    let forced = r#"{"ev":"ready","d_s":null,"prepared":false,"forced":true}"#;
    h.set("alpha", "answer", &format!("{OFFER}\n{forced}"));
    let at = Instant::now();
    let run = h.wait("t", &[]);
    until("a go", || h.gos() == 1);
    assert!(at.elapsed() < Duration::from_secs(5), "{:?}", at.elapsed());
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let pack = std::fs::read(h.shim.join("alpha.0.pack")).unwrap();
    assert!(pack.starts_with(b"PACK"), "{} bytes", pack.len());
}

/// `alpha` takes the run and loses it after 11 s; `beta`, whose `prepare` takes 8 s, gets it once it
/// has waited those 8 s here, the 11 s not among them. Mutation: count them, and `beta` passes the
/// comparison at once.
#[test]
fn time_with_a_lost_peer_is_not_waited() {
    let needs = format!("{ANYWHERE}prepare = \"true\"\n");
    let h = Home::new(
        "lost-time",
        &format!("{POOL}[telemetry]\nenabled = true\n"),
        &needs,
        true,
    );
    let there = READY.replace("\"prepared\":false", "\"prepared\":true");
    h.set("alpha", "answer", &format!("{OFFER}\n{there}"));
    h.set("alpha", "hold", "11");
    h.set("alpha", "verdict", "lost=worker");
    let offer = OFFER.replace('}', r#","prepare_s":8}"#);
    h.set("beta", "answer", &format!("{offer}\n{READY}"));
    let run = h.wait("t", &[]);
    assert_eq!(
        run.exited(Duration::from_secs(60)),
        Some(0),
        "{}",
        run.stderr()
    );
    let events = std::fs::read_to_string(h.s.state().join("telemetry/events.jsonl")).unwrap();
    let (_, after) = events.split_once(r#""end":"lost""#).expect(&events);
    let kept = after
        .lines()
        .find(|l| l.contains(r#""e":"declined""#))
        .expect(&events);
    let kept: serde_json::Value = serde_json::from_str(kept).unwrap();
    assert!(
        kept["host"] == "beta" && kept["waited_s"].as_f64() < Some(8.0),
        "{events}"
    );
    let last = after.lines().rfind(|l| l.contains(r#""e":"sent""#));
    assert!(
        last.is_some_and(|l| l.contains(r#""host":"beta""#)),
        "{events}"
    );
}

/// Twenty logged runs of `t` here, 200 s each: its typical run time is known.
fn history(h: &Home) {
    let log = h.s.state().join("log");
    let made = std::fs::DirBuilder::new().mode(0o700).create(&log);
    made.unwrap();
    let line = r#"{"time_ns":1,"label":"t","waited_s":0,"ran_s":200,"mem_peak_kib":1,"mem_sustained_kib":1,"exit":0,"fail_open":""}"#;
    std::fs::write(log.join("runs.jsonl"), format!("{line}\n").repeat(20)).unwrap();
}

/// A `ready` for a run whose wait here is known and short, 100 s, behind a run that waits for the
/// hold's end: declined, with no stage there, since the run starts here. Mutation: stage on every
/// `ready` the confirm test declines (`!confirm`), and one stage is sent.
#[test]
fn short_known_wait_stages_nothing() {
    let room = "[memory]\nreserve = \"3096M\"\n";
    let needs = format!("{ANYWHERE}prepare = \"true\"\n");
    let mut h = Home::new("short-wait", &format!("{ALPHA}{room}"), &needs, false);
    h.env.push(("ROBOSLED_TESTHOOK_HEADROOM_MIB", "4096"));
    history(&h);
    h.hold = Some(h.s.publish_hold_of(b"holder", 100).1);
    h.set("alpha", "answer", &format!("{OFFER}\n{READY}"));
    let head = h.wait("head", &["--age", "200000", "--mem", "1000M"]);
    settled(&head, 1);
    let run = h.wait("t", &["--mem", "1M"]);
    settled(&run, 1);
    until("the session's end", || h.ended("alpha", 0));
    assert_eq!((h.stages("alpha"), h.sessions(None)), (0, 1));
    h.hold = None;
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(h.gos(), 0);
}

/// A `ready` whose run time there is more than a clock can add is declined, and the run goes on
/// waiting here. Mutation: add it to the clock unchecked, and the run panics.
#[test]
fn endless_run_time_there_is_declined() {
    let mut h = Home::new("endless-d-s", ALPHA, ANYWHERE, true);
    history(&h);
    let ready = READY.replace("null", &i64::MAX.to_string());
    h.set("alpha", "answer", &format!("{OFFER}\n{ready}"));
    let run = h.wait("t", &OLD);
    until("the decline", || h.ended("alpha", 0));
    std::thread::sleep(SETTLE);
    assert_eq!(run.exited(Duration::ZERO), None, "{}", run.stderr());
    h.hold = None;
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
}
