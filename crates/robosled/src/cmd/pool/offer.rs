//! A peer's answer to an offer: whether it can take the run, what its store already has, and
//! whether a workspace is prepared for it; and the checks of a label's `needs`, which both machines
//! run for themselves.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::time::Duration;

use robosled_core::needs::{is_check, variable};
use robosled_core::spec::{Label, PoolName};
use robosled_sys::signal::SIGKILL;
use robosled_sys::spawn::{
    Exit, Input, Output, Search, capture, is_executable, kill_group, resolve,
};

use super::corner::{Corner, class};
use super::wire::{OfferRequest, PeerEvent, valid_id, valid_relative};

/// How long a check may take: less than an offer may.
const CHECK_DEADLINE: Duration = Duration::from_secs(10);

/// What a check without an answer is named with, here and in a peer's `missing`.
pub const NO_ANSWER: &str = " gave no answer";

/// Validates the offer and answers it: `missing` names each need this machine [`lacks`], one whose
/// check gave no answer too, and the command's program when it has no slash and is not found;
/// `bases` are the store's of `repo` when there is one; `prepared` says a free workspace is stamped
/// with the key.
pub fn answer_offer(req: &OfferRequest, corner: &Corner) -> PeerEvent {
    // Checks against a caller bug, not an adversary: names and paths that stay in the corner, a
    // key that is an object id or none, and the label as `robosled run` takes it.
    let valid = PoolName::new(&req.caller).is_some()
        && PoolName::new(&req.repo).is_some()
        && valid_relative(&req.subdir)
        && matches!(req.restart.as_str(), "yes" | "no")
        && Label::new(req.label.clone().into_bytes()).is_ok()
        && req.key.as_deref().is_none_or(valid_id)
        && req.env.keys().all(|n| variable(n));
    let Some(program) = req.argv.first().filter(|_| valid) else {
        return PeerEvent::Withdrawn {
            why: "invalid".into(),
        };
    };
    let system = std::env::consts::OS;
    if req.system.as_deref().is_some_and(|s| s != system) {
        return PeerEvent::Withdrawn {
            why: "system".into(),
        };
    }
    if cfg!(target_os = "macos") && half_awake() {
        return PeerEvent::Withdrawn {
            why: "asleep".into(),
        };
    }
    let lacks = lacks(&req.needs);
    let mut missing = lacks.failed;
    missing.extend(lacks.silent);
    if !program.contains('/') && !found(program) && !missing.contains(program) {
        missing.push(program.clone());
    }
    let class = class(req.prepare.as_deref());
    let key = req.key.as_deref();
    let prepared = !req.env_files && key.is_some_and(|key| corner.prepared(&req.repo, &class, key));
    let bases = corner.bases(&req.repo).unwrap_or_default();
    PeerEvent::Offer {
        missing,
        bases,
        prepared,
        prepare_s: corner.prepare_s(&req.repo, &class),
        machine: robosled_sys::host::machine_name(),
        system: system.into(),
    }
}

/// What a machine lacks of a label's `needs`.
#[derive(Debug, Default, PartialEq)]
pub struct Lacks {
    /// Programs not found, and checks that ran and said no.
    pub failed: Vec<String>,
    /// Each check that could not run, crashed or was ended at its deadline, said so: it tells
    /// nothing of the machine.
    pub silent: Vec<String>,
}

/// Checks `needs` on this machine, anew each time: a program is looked up on `PATH`, a command line
/// is run. They go side by side, so that none that hangs hides another's answer.
pub fn lacks(needs: &[String]) -> Lacks {
    let mut lacks = Lacks::default();
    std::thread::scope(|scope| {
        let running = needs.iter().map(|n| (n, scope.spawn(|| passes(n))));
        let running: Vec<_> = running.collect();
        for (need, answer) in running {
            match answer.join() {
                Ok(Ok(Exit::Code(0))) => {}
                // Above 128 a signal ended what the shell ran.
                Ok(Ok(Exit::Code(1..=128))) => lacks.failed.push(need.clone()),
                _ => lacks.silent.push(format!("{need}{NO_ANSWER}")),
            }
        }
    });
    lacks
}

/// How the command line `need` ended, its group killed at the deadline, or 0 or 1 for a program. The
/// line is the user's own, from their configuration, and runs in `/`, so that no file of a repository
/// answers it.
fn passes(need: &str) -> io::Result<Exit> {
    if !is_check(need) {
        return Ok(Exit::Code(i32::from(!found(need))));
    }
    let null = File::options().write(true).open("/dev/null")?;
    let script = r#"exec 2>/dev/null; cd / && eval "$1""#;
    let args = ["-c", script, "sh", need].map(Into::into);
    let env: Vec<_> = std::env::vars_os().collect();
    let output = Output::Fd(null.as_fd());
    let sh = OsStr::new("/bin/sh");
    let got = capture(sh, &args, &env, Input::Null, output, CHECK_DEADLINE, 0)?;
    // What it left running ends with it.
    let _ = kill_group(got.group, SIGKILL);
    Ok(got.exit)
}

/// Whether this Mac is in a maintenance wake: `ssh` wakes one with its lid closed so, and it falls
/// asleep again within a minute, in the middle of a run. Not when it cannot be told.
fn half_awake() -> bool {
    let args = ["-rd1", "-c", "IOPMrootDomain"].map(Into::into);
    let env: Vec<_> = std::env::vars_os().collect();
    let (input, output, name) = (Input::Null, Output::Captured, OsStr::new("ioreg"));
    let said = capture(
        name,
        &args,
        &env,
        input,
        output,
        Duration::from_secs(2),
        1 << 20,
    );
    said.is_ok_and(|said| no_screen(&String::from_utf8_lossy(&said.stdout)))
}

/// Whether `ioreg` says that the system can do some things now, but not graphics, the bit 2.
fn no_screen(said: &str) -> bool {
    let bits = said.split("\"System Capabilities\" = ").nth(1);
    let bits = bits.and_then(|s| s.lines().next()?.trim().parse::<u32>().ok());
    bits.is_some_and(|bits| bits & 2 == 0)
}

/// Whether `name` is found as the spawn primitive finds a program, and is executable.
fn found(name: &str) -> bool {
    resolve(OsStr::new(name), Search::NoRelativeEntries).is_ok_and(|p| is_executable(&p))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::corner::fixture::{Scratch, until};
    use super::super::corner::{Want, class};
    use super::super::wire::POOL;
    use super::*;

    const REPO: &str = "examplemac";

    fn offer() -> OfferRequest {
        OfferRequest {
            pool: POOL,
            nonce: "ab".repeat(16),
            caller: "alpha".into(),
            repo: REPO.into(),
            label: "unit".into(),
            argv: vec!["sh".into()],
            subdir: String::new(),
            restart: "no".into(),
            mem_mib: None,
            timeout_s: None,
            age_ms: 0,
            needs: vec![],
            env_files: false,
            system: None,
            env: Default::default(),
            prepare: Some("make deps".into()),
            key: Some("ab".repeat(32)),
            stage: false,
            ahead_of: None,
        }
    }

    /// The offer's `missing`, `bases` and `prepared`; it panics on another answer.
    fn read(req: &OfferRequest, corner: &Corner) -> (Vec<String>, Vec<String>, bool) {
        match answer_offer(req, corner) {
            PeerEvent::Offer {
                missing,
                bases,
                prepared,
                ..
            } => (missing, bases, prepared),
            other => panic!("{other:?}"),
        }
    }

    /// A need missing from `PATH` is named, and so is a command whose program has no slash; a
    /// program with one is not looked up. Mutation: look up no need.
    #[test]
    fn missing_need_named() {
        let s = Scratch::new("missing");
        let corner = Corner::new(&s.state());
        let mut req = offer();
        req.needs = vec!["sh".into(), "no-such-need".into()];
        req.argv = vec!["no-such-program".into()];
        assert_eq!(read(&req, &corner).0, ["no-such-need", "no-such-program"]);
        (req.needs, req.argv) = (vec!["sh".into()], vec!["./no-such-program".into()]);
        assert!(read(&req, &corner).0.is_empty());
    }

    /// A command line passes by its exit status, run in `/` and not in the caller's directory, and is
    /// asked anew each time; one that crashes gives no answer. Mutations: run it where the caller is;
    /// count a crash as failed; leave what a check started.
    #[test]
    fn checks_answer_by_status() {
        let s = Scratch::new("checks");
        let has = format!("test -e {}", s.state().display());
        let check = |need: &str| lacks(&[need.to_owned()]);
        assert_eq!(check("test \"$(pwd)\" = /"), Lacks::default());
        assert_eq!(
            (check(&has).failed, check(&has).silent),
            (vec![has.clone()], vec![])
        );
        std::fs::create_dir_all(s.state()).unwrap();
        assert_eq!(check(&has), Lacks::default());
        let crash = "sh -c 'kill -9 $$'; exit $?";
        assert_eq!(check(crash).silent, [format!("{crash} gave no answer")]);
        // Many at once: a signal can miss a helper that is only starting.
        let pids: Vec<_> = (0..64).map(|n| s.state().join(format!("pid{n}"))).collect();
        let helper = |p: &std::path::PathBuf| format!("sleep 300 & echo $! > {}", p.display());
        let helpers: Vec<_> = pids.iter().map(helper).collect();
        assert_eq!(lacks(&helpers), Lacks::default());
        until(|| !pids.iter().any(|p| alive(p)));
    }

    /// Checks that hang are ended side by side at the deadline, their children too, and a peer names
    /// them as missing. Mutation: run each check in turn.
    #[test]
    fn checks_that_hang_are_ended() {
        let s = Scratch::new("hang");
        std::fs::create_dir_all(s.state()).unwrap();
        let pid = s.state().join("pid");
        let hang = format!("sleep 300 & echo $! > {}; wait", pid.display());
        let mut req = offer();
        req.needs = vec![hang.clone(), "sleep 301".into(), "sleep 302".into()];
        let begun = std::time::Instant::now();
        let missing = read(&req, &Corner::new(&s.state())).0;
        assert!(
            begun.elapsed() < Duration::from_secs(14),
            "{:?}",
            begun.elapsed()
        );
        assert_eq!(missing.len(), 3);
        assert_eq!(missing[0], format!("{hang} gave no answer"));
        until(|| !alive(&pid));
    }

    /// Whether the process named in the file `pid` lives.
    fn alive(pid: &Path) -> bool {
        let pid = std::fs::read_to_string(pid).unwrap();
        let mut kill = std::process::Command::new("/bin/kill");
        let kill = kill.args(["-0", "--", pid.trim()]).output();
        kill.unwrap().status.success()
    }

    /// No bases for a new repository, whose directory is not made, and the store's for a known
    /// one; `prepared` only for a free workspace stamped with the key. Mutations: open the store
    /// to read it; count a held workspace.
    #[test]
    fn bases_and_prepared() {
        let s = Scratch::new("answer");
        let corner = Corner::new(&s.state());
        let req = offer();
        assert_eq!(read(&req, &corner), (vec![], vec![], false));
        assert!(!s.state().exists());
        let repo = s.repo();
        let snap = repo.snapshot(&[("a", "1")]);
        let store = corner.store(REPO).unwrap();
        let (pack, n) = repo.pack(&snap, &[]);
        store.add_pack(&pack, n, "alpha", &snap).unwrap();
        let ws = corner.take(REPO, &class(Some("make deps")), Want::default());
        let ws = ws.unwrap();
        std::fs::write(&ws.stamp, format!("{} 3\n", "ab".repeat(32))).unwrap();
        assert_eq!(read(&req, &corner), (vec![], vec![snap.clone()], false));
        drop(ws);
        until(|| read(&req, &corner) == (vec![], vec![snap.clone()], true));
        let other = OfferRequest {
            key: Some("cd".repeat(32)),
            ..offer()
        };
        assert!(!read(&other, &corner).2);
        // What `prepare` took is told for another key too: that is what the next one is like.
        let answer = answer_offer(&other, &corner);
        assert!(
            matches!(
                answer,
                PeerEvent::Offer {
                    prepare_s: Some(3),
                    ..
                }
            ),
            "{answer:?}"
        );
    }

    /// What a Mac with its lid closed said while `ssh` had it awake, and one in use; an answer that
    /// does not say is no sleep. Mutation: look at another bit.
    #[test]
    fn a_maintenance_wake_shows_no_screen() {
        let said =
            |bits: &str| format!("      \"IOPMSystemSleepType\" = 7\n{bits}      \"X\" = 1\n");
        let bits = |n: u32| said(&format!("      \"System Capabilities\" = {n}\n"));
        assert!(no_screen(&bits(9)));
        assert!(!no_screen(&bits(15)));
        assert!(!no_screen(&said("")) && !no_screen(""));
    }

    /// A caller, subdir, key or label that `robosled run` would not take is `invalid`. Mutation:
    /// take a key unchecked.
    #[test]
    fn offer_answers_its_protocol() {
        let corner = Corner::new(Path::new("/nonexistent"));
        let why = |change: fn(&mut OfferRequest)| {
            let mut req = offer();
            change(&mut req);
            match answer_offer(&req, &corner) {
                PeerEvent::Withdrawn { why } => why,
                other => panic!("{other:?}"),
            }
        };
        let invalid: [fn(&mut OfferRequest); 4] = [
            |r| r.caller = "../x".into(),
            |r| r.subdir = "/a".into(),
            |r| r.key = Some(format!("-x{}", "0".repeat(62))),
            |r| r.label = "x".repeat(129),
        ];
        for change in invalid {
            assert_eq!(why(change), "invalid");
        }
    }
}
