//! A run sent to a peer, through the built binary: the home's `robosled run` waits behind a hold
//! of this test's, and its `ssh` is a stand-in that runs the real `pool-serve` on a second state
//! directory, the peer's, in a process group of its own as a remote one is. The pack, the
//! command's output and verdict, the losses after the pack, the requeues before it, the lease
//! while the pack is built, and staging ahead. Nothing touches the network.
#![cfg(feature = "testhooks")]

#[path = "support/home.rs"]
mod home;

use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::time::Duration;

use home::run::{BIN, Scratch};
use home::{ALPHA, ANYWHERE, BOUND, Home, LINE, SETTLE, kill, lines, stdout, until, within};

/// A room of 1000 MiB in a headroom of 4096 MiB, on either side.
const ROOM: &str = "[memory]\nreserve = \"3096M\"\n";
/// A run that has waited 120 s, so that a `ready` passes the confirm test, and needs more than
/// the room: it starts only alone, never here beside the home's hold.
const OLD: [&str; 4] = ["--age", "120000", "--mem", "1500M"];
/// The stand-in `ssh` of `alpha`. Every byte of the session's stdin is appended to `<session>.stdin`
/// on its way to `pool-serve`, by a `tee` that ignores SIGPIPE and reads to the end after
/// `pool-serve` ends; only `pool-serve` holds the session's stdout and stderr, so its exit is the
/// end the home sees, and it runs in a process group of its own, so the home's SIGKILL to ssh's
/// group ends only the `tee`, which closes its stdin. It records its argv, its pid, and
/// `pool-serve`'s pid in `.serve`.
const SSH: &str = r#"#!/bin/sh
d='@SHIM@'
for a; do host=$last; last=$a; done
r="$d/$host.$(ls "$d" | grep -c "^$host\..*\.argv$")"
printf '%s\n' "$@" > "$r.argv"
echo $$ > "$r.pid"
trap '' PIPE
exec 3<&0
tee -a "$r.stdin" <&3 2>/dev/null |
  ROBOSLED_STATE_DIR='@PEER@/state' ROBOSLED_TESTHOOK_DIR='@PEER@/hooks' SHELL=/bin/sh \
  ROBOSLED_TESTHOOK_HEADROOM_MIB=4096 UNSET=there perl -e 'setpgrp; open my $f, ">", shift; print $f "$$\n";
  close $f; exec @ARGV' "$r.serve" '@BIN@' pool-serve &
exec 0<&- 3<&- >/dev/null 2>&1
wait
"#;

/// A home whose label `t` has `needs`, and its peer `alpha`, whose `needs.toml` is `peer_needs`.
fn sent(name: &str, needs: &str, peer_needs: &str) -> (Home, Scratch) {
    let mut h = Home::new(name, &format!("{ALPHA}{ROOM}"), needs, true);
    h.env.push(("ROBOSLED_TESTHOOK_HEADROOM_MIB", "4096"));
    let peer = Scratch(h.s.0.join("peer"));
    std::fs::create_dir_all(peer.0.join("hooks")).unwrap();
    DirBuilder::new().mode(0o700).create(peer.state()).unwrap();
    std::fs::write(peer.state().join("config.toml"), ROOM).unwrap();
    std::fs::write(peer.state().join("needs.toml"), peer_needs).unwrap();
    let ssh = SSH.replace("@SHIM@", h.shim.to_str().unwrap());
    let ssh = ssh.replace("@PEER@", peer.0.to_str().unwrap());
    h.script("ssh", &ssh.replace("@BIN@", BIN));
    (h, peer)
}

/// A `git` first on `PATH` that runs `then` before each `pack-objects` it passes on.
fn slow_git(h: &Home, then: &str) {
    slow(h, "pack-objects", then);
}

/// A `git` first on `PATH` that runs `then` before each `what` it passes on.
fn slow(h: &Home, what: &str, then: &str) {
    let mut real = std::process::Command::new("/bin/sh");
    let real = real.args(["-c", "command -v git"]).output().unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    let at = |name: &str| h.s.0.join(name).to_str().unwrap().to_owned();
    let then = then.replace("AT", &at(""));
    let git = format!(
        "#!/bin/sh\ncase \" $* \" in *\" {what} \"*) {then};; esac\nexec '{}' \"$@\"\n",
        real.trim()
    );
    h.script("git", &git);
}

/// The bytes `alpha`'s session `n` read.
fn read(h: &Home, n: usize) -> String {
    let bytes = std::fs::read(h.shim.join(format!("alpha.{n}.stdin"))).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// How many `go` lines the sessions read.
fn gos(h: &Home) -> usize {
    (0..h.sessions(Some("alpha")))
        .map(|n| read(h, n).matches("\ngo ").count())
        .sum()
}

/// The id of the peer's ticket of `label`, when it has one.
fn ticket(peer: &Scratch, label: &str) -> Option<String> {
    let out = peer.command().args(["status", "--json"]).output().unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let tickets = doc["tickets"].as_array().cloned().unwrap_or_default();
    let ours = tickets.into_iter().find(|t| t["label"] == label)?;
    ours["id"].as_str().map(String::from)
}

/// A run whose command is `script`, `$0` the file `arg` of the test's directory.
fn shell(h: &Home, script: &str, arg: &str) -> home::Run {
    shell_as(h, "--restart=yes", script, arg)
}

/// [`shell`] with `--restart` as `restart` says.
fn shell_as(h: &Home, restart: &str, script: &str, arg: &str) -> home::Run {
    let arg = h.marker(arg).0;
    let command = [restart, "--", "/bin/sh", "-c", script, &arg];
    h.wait("t", &[&OLD[..], &command].concat())
}

/// The last line on stderr of a run that `alpha`, this machine, ran and returned from.
fn report(run: &home::Run) -> String {
    let err = run.stderr();
    let last = err.lines().last().unwrap_or_default();
    let head = format!("robosled: ran on alpha ({})", std::env::consts::OS);
    last.strip_prefix(&head).expect(&err).to_owned()
}

/// The command's own statuses, 75, 69 and 255 included, are the run's here, and the secret-looking
/// names left here are said last, an ignored one not. Mutations: requeue on 75, and that run waits
/// again; list without `icase`, and `B.PEM` is not said.
#[test]
fn exit_passes_exactly() {
    let (h, _peer) = sent("send-exits", ANYWHERE, "");
    for (name, body) in [
        (".gitignore", "ignored.key\n"),
        ("ignored.key", ""),
        (".npmrc", ""),
        ("B.PEM", ""),
    ] {
        std::fs::write(h.repo().join(name), body).unwrap();
    }
    for n in [0, 1, 75, 69, 255] {
        let run = shell(&h, &format!("exit {n}"), "x");
        assert_eq!(run.exited(BOUND), Some(n), "{}", run.stderr());
        assert!(run.stderr().contains("robosled: sent to alpha (waited 2m"));
        assert_eq!(report(&run), "; stayed here: .npmrc, B.PEM");
    }
    assert_eq!(gos(&h), 5);
}

/// Files in the repository, made with their directories.
fn write(h: &Home, files: &[(&str, &str)]) {
    for (name, body) in files {
        let path = h.repo().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

/// `git` commands in the repository.
fn git(h: &Home, commands: &str) {
    let g = "git() { command git -c user.name=t -c user.email=t@example.com \
             -c commit.gpgsign=false \"$@\"; }; set -e; ";
    let mut sh = std::process::Command::new("/bin/sh");
    sh.args(["-c", &format!("{g}{commands}")]);
    assert!(sh.current_dir(h.repo()).status().unwrap().success());
}

/// A tree whose `.env*` files are not all there as they are here keeps the run here and says
/// which: ignored, untracked, edited or staged alone. One in a
/// directory ignored as a whole, or committed as it is, does not. Mutations: look at untracked
/// files alone; look into `node_modules`.
#[test]
fn an_env_file_keeps_the_run_here() {
    let (mut h, _peer) = sent("send-env-file", ANYWHERE, "");
    write(
        &h,
        &[
            (".gitignore", ".env.local\nnode_modules/\n"),
            ("node_modules/p/.env", ""),
            (".env.example", "old"),
        ],
    );
    git(&h, "git add . && git commit -qm x");
    let run = h.wait("t", &OLD);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(report(&run), "");
    let before = h.sessions(None);
    let new = [
        "api/.ENV.d/a",
        "web/.env.local",
        ".env.example",
        ".env.staged",
    ];
    write(&h, &new.map(|name| (name, "new")));
    git(&h, "git add .env.staged");
    let run = h.wait("t", &OLD);
    let line = "robosled: this run stays here: with files that do not travel: .env.example, \
                .env.staged, api/.ENV.d, web/.env.local\n";
    until("the reason", || run.stderr().contains(line));
    std::thread::sleep(SETTLE);
    assert_eq!(h.sessions(None), before);
    h.hold = None;
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
}

/// What runs there in its committed version, or not at all, is named: an edited key, a deleted
/// `.npmrc`, a repository inside the tree. Mutation: name
/// untracked files alone.
#[test]
fn what_differs_there_is_named() {
    let (h, _peer) = sent("send-differs", ANYWHERE, "");
    write(
        &h,
        &[("app.key", "old"), (".npmrc", "old"), ("same.key", "old")],
    );
    git(
        &h,
        "git add . && git commit -qm x && \
         rm .npmrc && git init -q sub && cd sub && git commit -q --allow-empty -m y",
    );
    write(&h, &[("app.key", "new")]);
    let run = shell(&h, "cat app.key .npmrc", "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(stdout(&run), "oldold");
    assert_eq!(report(&run), "; stayed here: .npmrc, app.key, sub/");
}

/// The look at the tree is no part of a start here, and holds up neither `--timeout` nor a signal.
/// Mutation: look before the wait.
#[test]
fn a_slow_look_holds_nothing_up() {
    let (mut h, _peer) = sent("send-slow-look", ANYWHERE, "");
    slow(&h, "status", "touch 'ATlooked'; sleep 20");
    let bound = Duration::from_secs(8);
    let run = h.wait("t", &[&OLD[..], &["--timeout", "2s"]].concat());
    assert_eq!(run.exited(bound), Some(75), "{}", run.stderr());
    std::fs::remove_file(h.s.0.join("looked")).unwrap();
    h.hold = None;
    let run = h.wait("t", &["--mem", "100M"]);
    assert_eq!(run.exited(bound), Some(0), "{}", run.stderr());
    assert!(!h.s.0.join("looked").exists());
}

/// Output without a final newline, and a mark of another nonce, come back byte for byte; the report
/// starts a line of its own even where both streams go to one pipe.
#[test]
fn bytes_pass_exactly() {
    let (h, _peer) = sent("send-bytes", ANYWHERE, "");
    let forged = "\\n\\036robosled-pool ffffffffffffffffffffffffffffffff exit=0\\n";
    let script = format!("printf 'a\\n\\nb{forged}z'; printf 'c{forged}' >&2");
    let run = shell(&h, &script, "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let forged = "\n\x1erobosled-pool ffffffffffffffffffffffffffffffff exit=0\n";
    assert_eq!(stdout(&run), format!("a\n\nb{forged}z"));
    let err = run.stderr();
    let ours = err.split_once(" here)\n").unwrap().1;
    assert!(
        ours.starts_with(&format!("c{forged}\nrobosled: ran on ")),
        "{err:?}"
    );
}

/// What the command changed there is named here, on a line of its own after its output: a file
/// edited, committed there or not, removed, and a new one, but no ignored one; past 20 names, how
/// many more. Mutations: compare with the workspace's `HEAD`, and the committed edit is missing;
/// say nothing, and the run looks whole.
#[test]
fn changes_there_are_named() {
    let (h, _peer) = sent("send-changes", ANYWHERE, "");
    for (name, body) in [
        (".gitignore", "built\n"),
        ("a", "1"),
        ("b", "1"),
        ("c", "1"),
    ] {
        std::fs::write(h.repo().join(name), body).unwrap();
    }
    let git = "git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false";
    let edits = format!("echo 2 > a; {git} commit -qam x; echo 2 > b; rm c; touch built new");
    let run = shell(&h, &format!("{edits}; printf end >&2"), "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(
        report(&run),
        "; changed there, not brought back: a, b, c, new"
    );
    assert!(run.stderr().contains("\nend\nrobosled: ran on "));
    let run = shell(&h, "for i in $(seq 10 32); do touch n$i; done", "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let said = report(&run);
    assert!(said.ends_with(", n28, n29 and 3 more"), "{said}");
}

/// The variables its label names go with the run, one not set here unset there, and are named; a
/// variable it does not name stays, and no value is said or kept on either machine. Mutations:
/// send only what is set here, and the peer's own value is read; print the request.
#[test]
fn named_variables_travel() {
    let needs = format!("{ANYWHERE}env = [\"NAMED\", \"UNSET\"]\n");
    let (mut h, _peer) = sent("send-env", &needs, "");
    h.env.extend([("NAMED", "s3cret v"), ("OTHER", "x")]);
    let run = shell(&h, "echo \"$NAMED,${UNSET-none},${OTHER-none}\"", "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(stdout(&run), "s3cret v,none,none\n");
    assert!(
        run.stderr().contains(" here; with NAMED, UNSET)"),
        "{}",
        run.stderr()
    );
    let mut grep = std::process::Command::new("grep");
    grep.args(["-rl", "s3cret", "state", "peer/state"]);
    let found = grep.current_dir(&h.s.0).output().unwrap();
    assert_eq!((found.status.code(), found.stdout), (Some(1), vec![]));
}

/// A run that needs a variable its label does not send is never offered, and says why; one it
/// sends is no hindrance. Mutation: ignore `--needs-env`.
#[test]
fn a_needed_variable_that_cannot_travel_keeps_the_run_here() {
    let needs = format!("{ANYWHERE}env = [\"NAMED\"]\n");
    let (mut h, _peer) = sent("send-needs-env", &needs, "");
    let run = h.wait("t", &[&OLD[..], &["--needs-env", "NAMED,OTHER"]].concat());
    let line = "robosled: this run stays here: OTHER does not travel (env in needs.toml)\n";
    until("the reason", || run.stderr().contains(line));
    std::thread::sleep(SETTLE);
    assert_eq!(h.sessions(None), 0);
    h.hold = None;
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let run = h.wait("t", &[&OLD[..], &["--needs-env", "NAMED"]].concat());
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
}

/// A label goes only to a machine of this one's system, unless it says `system = "any"`.
/// Mutation: send null always.
#[test]
fn the_system_is_asked_for_unless_any() {
    let any = format!("{ANYWHERE}system = \"any\"\n");
    let own = format!("\"system\":\"{}\"", std::env::consts::OS);
    for (needs, want) in [(ANYWHERE, own.as_str()), (&any, "\"system\":null")] {
        let (h, _peer) = sent("send-system", needs, "");
        assert_eq!(h.wait("t", &OLD).exited(BOUND), Some(0));
        assert!(read(&h, 0).contains(want), "{}", read(&h, 0));
    }
}

/// `alpha` lost mid-run: a run that may be stopped and run again is back in the queue here, says
/// so, is not offered to `alpha` again and runs here once there is room; the time it was away is
/// none of its `--timeout`. It is back at once when `alpha` said that its copy has ended, else only
/// when `alpha` must have ended it. Mutations: 69 for it too; back off from `alpha` only; back at
/// once always; the `--timeout` goes on meanwhile.
#[test]
fn a_repeatable_run_lost_there_runs_here() {
    for said in [true, false] {
        let (mut h, peer) = sent("send-lost-again", ANYWHERE, "");
        let again = h.marker("again").0;
        let script = "echo started; [ -e \"$0\" ] || sleep 2";
        let flags = ["--timeout", "8s", "--", "/bin/sh", "-c", script, &again];
        let run = h.wait("t", &[&OLD[..], &flags].concat());
        until("started", || stdout(&run).starts_with("started"));
        std::fs::write(&again, "").unwrap();
        h.s.readings("BackoffS 1\nLineS 1\n");
        let back = || run.stderr().contains("; back in the queue here\n");
        if said {
            let proxy = peer.hold_of("t").unwrap().1.pid.get().to_string();
            assert!(kill("-KILL", &proxy));
        } else {
            assert!(kill("-KILL", &h.record("alpha", 0, "serve")));
            until("the wait", || {
                run.stderr().contains("; waiting 40 s for its copy there")
            });
            std::thread::sleep(4 * SETTLE);
            assert!(!back(), "{}", run.stderr());
            h.s.hook("realtime-offset", "41s");
        }
        until("the queue here", back);
        std::thread::sleep(2 * SETTLE);
        h.hold = None;
        assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
        assert_eq!((stdout(&run).as_str(), gos(&h)), ("started\nstarted\n", 1));
    }
}

/// A command that leaves `sleep 60` holding the session's stderr: the run ends within 2 s of
/// its command. Mutation: wait for ssh's end after the marks.
#[test]
fn lingering_descendant() {
    let (h, _peer) = sent("send-linger", ANYWHERE, "");
    let run = shell(&h, "sleep 60 >&2 & echo $! > \"$0\"; echo done", "pid");
    until("done", || stdout(&run) == "done\n");
    let code = run.exited(Duration::from_secs(2));
    kill(
        "-KILL",
        &std::fs::read_to_string(h.marker("pid").0).unwrap(),
    );
    assert_eq!(code, Some(0), "{}", run.stderr());
}

/// `pool-serve` killed while the command of a `no_restart` label runs, whatever `--restart` says:
/// 69 and its line once the session ends, and the
/// command never runs here. Mutation: requeue a session that ended without its marks.
#[test]
fn lost_after_pack_is_69() {
    let (h, _peer) = sent("send-lost", &format!("{ANYWHERE}no_restart = true\n"), "");
    let run = shell(&h, "echo started; sleep 2", "x");
    until("started", || stdout(&run).starts_with("started"));
    assert!(kill("-KILL", &h.record("alpha", 0, "serve")));
    assert_eq!(run.exited(BOUND), Some(69), "{}", run.stderr());
    assert!(run.stderr().contains("robosled: alpha lost mid-run ("));
    assert_eq!((stdout(&run).as_str(), gos(&h)), ("started\n", 1));
}

/// The peer's `robosled run` SIGKILLed mid-run: 69 and its line.
#[test]
fn worker_death_is_69() {
    let (h, peer) = sent("send-worker", ANYWHERE, "");
    let run = shell_as(&h, "--restart=no", "echo started; sleep 60", "x");
    until("started", || stdout(&run).starts_with("started"));
    let proxy = peer.hold_of("t").unwrap().1.pid.get().to_string();
    assert!(kill("-KILL", &proxy));
    assert_eq!(run.exited(BOUND), Some(69), "{}", run.stderr());
    let line = "robosled: robosled on alpha died mid-run; the command's group was ended there";
    assert!(run.stderr().contains(line), "{}", run.stderr());
}

/// A run without `--restart` whose label is `no_restart`: its request says `no`, and the peer
/// runs it.
#[test]
fn no_restart_flag_sends_no() {
    let needs = "[needs.\"t\"]\nwhere = \"anywhere\"\nno_restart = true\n";
    let (h, _peer) = sent("send-no-restart", needs, "");
    let args = [&["run", "--label", "t"][..], &OLD, &["--", "true"]].concat();
    let run = h.spawn_in(&h.repo(), &args);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(read(&h, 0).contains(r#""restart":"no""#), "{}", read(&h, 0));
}

/// SIGINT to the sent run: 130, and the command's group there gone within 7 s.
#[test]
fn sigint_ends_remote_group() {
    let (h, _peer) = sent("send-sigint", ANYWHERE, "");
    let run = shell(&h, "sleep 60 & echo $$ $! > \"$0\"; wait", "pids");
    let pids = || std::fs::read_to_string(h.marker("pids").0).unwrap_or_default();
    until("the command's pids", || {
        pids().split_whitespace().count() == 2
    });
    assert!(kill("-INT", &run.child.borrow().id().to_string()));
    assert_eq!(run.exited(BOUND), Some(130), "{}", run.stderr());
    let gone = || pids().split_whitespace().all(|p| !kill("-0", p));
    within(Duration::from_secs(7), "the group's end", gone);
}

/// `cancel` by the id that `status` shows ends a repeatable run here, as it ends a waiting one, and
/// its group there, and the run does not come back; one that is still being packed is not sent, and
/// one whose machine is lost does not wait for its copy there. Mutations: do not close the session's
/// stdin; put a cancelled run back in the queue; look for the cancel only once the run is sent; wait
/// for the copy to its end.
#[test]
fn cancel_ends_a_sent_run() {
    let (h, _peer) = sent("send-cancel", ANYWHERE, "");
    let run = shell(&h, "sleep 60 & echo $$ $! >> \"$0\"; wait", "pids");
    let pids = || std::fs::read_to_string(h.marker("pids").0).unwrap_or_default();
    until("the command's pids", || pids().contains(' '));
    cancel(&h, &run);
    assert!(
        !run.stderr().contains("did not confirm"),
        "{}",
        run.stderr()
    );
    let gone = || pids().split_whitespace().all(|p| !kill("-0", p));
    within(Duration::from_secs(1), "the group's end", gone);
    assert_eq!(pids().lines().count(), 1);

    // The same tree would be the same commit, which the peer has: no pack, and nothing slow.
    std::fs::write(h.repo().join("new"), "").unwrap();
    slow_git(&h, "sleep 3");
    let run = shell(&h, "echo >> \"$0\"", "ran");
    until("the pack", || shown(&h).1[0]["id"].is_string());
    cancel(&h, &run);
    assert_eq!((h.marker("ran").1, gos(&h)), (0, 1));

    let run = h.wait(
        "t",
        &[&OLD[..], &["--", "/bin/sh", "-c", "echo started; sleep 2"]].concat(),
    );
    until("started", || stdout(&run).starts_with("started"));
    let n = h.sessions(Some("alpha")) - 1;
    assert!(kill("-KILL", &h.record("alpha", n, "serve")));
    until("the wait", || {
        run.stderr().contains("; waiting 40 s for its copy")
    });
    cancel(&h, &run);
    let line = "\nrobosled: alpha did not confirm the cancel; it may still be running there";
    assert!(run.stderr().contains(line), "{}", run.stderr());
}

/// A cancel or a signal ends a run at once while it is packed, and a cancel while its pack is on the
/// way to a machine that takes no more of it; the command never starts there. Mutations: look for
/// the cancel, or read the signals, only once the pack is sent.
#[test]
fn nothing_waits_for_the_pack() {
    let (h, _peer) = sent("send-cancel-slow", ANYWHERE, "");
    slow_git(&h, "touch 'ATpacking'; sleep 20");
    let packing = h.s.0.join("packing");
    for signal in [true, false] {
        let run = shell(&h, "echo >> \"$0\"", "ran");
        until("the pack", || packing.exists());
        let began = std::time::Instant::now();
        if signal {
            assert!(kill("-INT", &run.child.borrow().id().to_string()));
            assert_eq!(run.exited(BOUND), Some(130), "{}", run.stderr());
        } else {
            cancel(&h, &run);
        }
        assert!(began.elapsed() < Duration::from_secs(5), "{began:?}");
        std::fs::remove_file(&packing).unwrap();
    }

    slow_git(&h, "touch 'ATpacking'; sleep 2");
    // What does not compress fills each pipe on the way.
    let mut big = vec![0; 3_000_000];
    let mut random = std::fs::File::open("/dev/urandom").unwrap();
    std::io::Read::read_exact(&mut random, &mut big).unwrap();
    std::fs::write(h.repo().join("big"), big).unwrap();
    let run = shell(&h, "echo >> \"$0\"", "ran");
    until("the pack", || packing.exists());
    let n = h.sessions(Some("alpha")) - 1;
    let serve = h.record("alpha", n, "serve");
    assert!(kill("-STOP", &serve));
    let sent = || {
        let file = h.shim.join(format!("alpha.{n}.stdin"));
        std::fs::metadata(file).map_or(0, |m| m.len())
    };
    until("the pack on its way", || sent() > 50_000);
    let began = std::time::Instant::now();
    cancel(&h, &run);
    assert!(began.elapsed() < Duration::from_secs(5), "{began:?}");
    // It may be gone: a stopped group whose parent ends gets SIGHUP.
    kill("-CONT", &serve);
    until("the session's end there", || !kill("-0", &serve));
    assert!(sent() < 3_000_000);
    assert_eq!(h.marker("ran").1, 0);
}

/// Cancels the one sent run, `run`, which then ends as a waiting run does.
fn cancel(h: &Home, run: &home::Run) {
    let id = shown(h).1[0]["id"].as_str().unwrap().to_owned();
    let out = h.s.command().args(["cancel", "--", &id]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}");
    assert_eq!(run.exited(BOUND), Some(75), "{}", run.stderr());
    let line = "\nrobosled: the request was cancelled\n";
    assert!(run.stderr().ends_with(line), "{}", run.stderr());
    let away = std::fs::read_dir(h.s.state().join("pool/away")).unwrap();
    assert_eq!((away.count(), h.tickets().len()), (0, 0));
}

/// The sent run stopped while the peer's wall clock moves 31 s, then continued: 69 and the lease's
/// line.
#[test]
fn caller_stopped_loses_run() {
    let (h, peer) = sent("send-stopped", ANYWHERE, "");
    let run = shell_as(&h, "--restart=no", "echo started; sleep 60", "x");
    until("started", || stdout(&run).starts_with("started"));
    let pid = run.child.borrow().id().to_string();
    assert!(kill("-STOP", &pid));
    peer.hook("realtime-offset", "31s");
    until("the lease's end there", || peer.hold_of("t").is_none());
    assert!(kill("-CONT", &pid));
    assert_eq!(run.exited(BOUND), Some(69), "{}", run.stderr());
    let line = "robosled: alpha ended the run: no word from this machine for 30 s";
    assert!(run.stderr().contains(line), "{}", run.stderr());
}

/// A run sent once to seed the peer's store, then a second one whose `go` names that base after
/// the peer lost its store while the proxy waited there behind a hold, with a run `later`
/// published here meanwhile: the second run, its stdout and that later run. From the refusal on,
/// the peer is backed off for 4 s, not 60, and a waiting line comes every 2 s, not 30.
fn refused_once(name: &str) -> (Home, Scratch, home::Run, home::Run) {
    let (h, peer) = sent(name, ANYWHERE, "");
    assert_eq!(h.wait("t", &OLD).exited(BOUND), Some(0));
    let held = peer.publish_hold(b"holder").1;
    let run = h.wait("t", &[&OLD[..], &["--", "echo", "ran"]].concat());
    until("the proxy's ticket", || ticket(&peer, "t").is_some());
    // Moved out in one step, since a stage may be writing the store: it cannot fail on a write.
    let repos = peer.state().join("pool/repos");
    std::fs::rename(&repos, repos.with_extension("lost")).unwrap();
    let later = h.wait("later", &[]);
    until("the later run's line", || lines(&later) == 1);
    h.s.readings("BackoffS 4\nLineS 2\n");
    drop(held);
    (h, peer, run, later)
}

/// A `go` refused there: back in the queue ahead of a run published meanwhile, its first arrival
/// kept, and offered again from it once the backoff ends. Mutation: requeue with no arrival, and
/// it is behind that run.
#[test]
fn refused_requeues_at_first_arrival() {
    let (h, _peer, run, _later) = refused_once("send-refused");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let err = run.stderr();
    let second = err.lines().filter(|l| l.starts_with(LINE)).nth(1).unwrap();
    assert!(second.contains(": position 1 "), "{err}");
    let age = |n| read(&h, n).split("\"age_ms\":").nth(1).unwrap()[..6].to_owned();
    assert!(age(2) >= age(1), "{} {}", age(1), age(2));
}

/// A `go` against a base the peer lacks: `refused`, the run back in the queue and offered again
/// once the backoff ends, now with a whole pack, and run there once.
#[test]
fn checkout_failure_requeues() {
    let (h, _peer, run, _later) = refused_once("send-checkout");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let err = run.stderr();
    assert!(err.contains("robosled: alpha did not take the run; back in the queue here"));
    assert_eq!((stdout(&run).as_str(), gos(&h)), ("ran\n", 3));
}

/// A stage, then the staged file edited, then `go`: the command reads the file as it is at `go`.
#[test]
fn edit_after_stage_runs_new_tree() {
    let (h, peer) = sent("send-edit", ANYWHERE, "");
    let held = peer.publish_hold(b"holder").1;
    std::fs::write(h.repo().join("f"), "old").unwrap();
    let run = h.wait("t", &[&OLD[..], &["--", "cat", "f"]].concat());
    until("the stage", || read(&h, 1).contains("\npack "));
    until("the stage's end", || {
        !kill("-0", &h.record("alpha", 1, "pid"))
    });
    std::thread::sleep(SETTLE);
    std::fs::write(h.repo().join("f"), "new").unwrap();
    drop(held);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(stdout(&run), "new");
}

/// `pack-objects` takes 20 s while the peer's wall clock moves 2 s a second: the lease is fed
/// throughout, one `go`, and the run ends 0. Mutation: start the beat after the pack, and the
/// peer has let go of the session before `go`.
#[test]
fn slow_pack_keeps_lease() {
    let (h, peer) = sent("send-slow-pack", ANYWHERE, "");
    slow_git(&h, "touch 'ATpack-started'; sleep 20; touch 'ATpack-done'");
    let run = h.wait("t", &OLD);
    until("the pack's start", || h.s.0.join("pack-started").exists());
    let mut offset = 0;
    while !h.s.0.join("pack-done").exists() {
        std::thread::sleep(Duration::from_secs(1));
        offset += 1;
        peer.hook("realtime-offset", &format!("{offset}s"));
    }
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(gos(&h), 1);
}

/// `pack-objects` fails after 6 s: the peer's `pool-serve` sees the session end within 1.5 s, no
/// beat keeps it open, and the run says it failed here and goes back to the queue.
#[test]
fn pack_failure_stops_the_beat() {
    let (h, _peer) = sent("send-pack-fails", ANYWHERE, "");
    slow_git(&h, "sleep 6; touch 'ATpack-failed'; exit 1");
    let run = h.wait("t", &OLD);
    until("the pack's failure", || h.s.0.join("pack-failed").exists());
    let serve = h.record("alpha", 0, "serve");
    within(Duration::from_millis(1500), "pool-serve's end", || {
        !kill("-0", &serve)
    });
    let line = "robosled: the run's snapshot or pack for alpha failed here; back in the queue here";
    until("its line", || run.stderr().contains(line));
}

/// A stage whose `prepare` ran to its stamp there while the proxy waited, then `go`: `prepare` ran
/// once, in the stage, and the command once. Its `prepare` is longer than a pipe holds, fits
/// beside the peer's hold where the run does not, is enqueued there after a pack of 2 s, and
/// prints on stdout and stderr before its mark, as `npm ci` does; it reads a
/// variable that travels.
/// Mutations: write the stage's line into its pipe before the stage runs, and it is cut:
/// `prepare` runs at `go` instead; enqueue the stage's `prepare` at the run's age, behind its
/// proxy, and it does not start while the hold lives; give it a stdout or stderr it cannot write,
/// and it fails at its first line.
#[test]
fn staged_run_skips_prepare_end_to_end() {
    let (mut h, peer) = sent("send-staged", "", "[needs.\"t:prepare\"]\nmem = \"100M\"\n");
    let needs = format!(
        "[needs.\"t\"]\nwhere = \"anywhere\"\nenv = [\"NAMED\"]\nprepare = \"test $NAMED = v && echo out && echo err >&2 && echo >> '{}' # {}\"\n\
         prepare_key = [\"k.lock\"]\n",
        h.marker("prepared").0,
        "x".repeat(100 << 10)
    );
    h.env.push(("NAMED", "v"));
    std::fs::write(h.s.state().join("needs.toml"), needs).unwrap();
    std::fs::write(h.repo().join("k.lock"), "1").unwrap();
    slow_git(&h, "sleep 2");
    let held = peer.publish_hold(b"holder").1;
    let run = shell(&h, "echo >> \"$0\"", "ran");
    // Ahead of the proxy in the peer's queue, the stage's `prepare` starts beside the hold.
    until("the stage's prepare", || {
        h.marker("prepared").1 == 1 && peer.hold_of("t:prepare").is_none()
    });
    std::thread::sleep(SETTLE);
    drop(held);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!((h.marker("prepared").1, h.marker("ran").1), (1, 1));
    assert_eq!(h.stages("alpha"), 1);
}

/// A peer with room says `ready` with a `prepare` still to run there, 10 s before the confirm
/// test's bar for one that never ran there: the home declines it and stages there at once. The stage's `prepare`, which
/// prints on stdout and stderr before its mark, runs to its stamp as a run of its own on the peer,
/// the peer's next answer says `prepared`, which passes, and `go` runs no `prepare`. One stage.
/// Mutation: stage only on a peer that said `queued`, and the run is sent unprepared at the bar
/// and `go` runs `prepare`: the peer has no `t:prepare` run.
#[test]
fn ready_peer_staged_and_sent_prepared() {
    let (h, peer) = sent(
        "send-ready-staged",
        "",
        "[needs.\"t:prepare\"]\nmem = \"100M\"\n",
    );
    let needs = format!(
        "[needs.\"t\"]\nwhere = \"anywhere\"\nprepare = \"echo out && echo err >&2 && echo >> '{}'\"\n\
         prepare_key = [\"k.lock\"]\n",
        h.marker("prepared").0
    );
    std::fs::write(h.s.state().join("needs.toml"), needs).unwrap();
    std::fs::write(h.repo().join("k.lock"), "1").unwrap();
    let ran = h.marker("ran").0;
    let script = ["--", "/bin/sh", "-c", "echo >> \"$0\"", &ran];
    let run = h.wait(
        "t",
        &[&["--age", "110000", "--mem", "1500M"][..], &script].concat(),
    );
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    let log = std::fs::read_to_string(peer.state().join("log/runs.jsonl")).unwrap_or_default();
    assert!(log.contains("\"label\":\"t:prepare\""), "{log}");
    assert_eq!((h.marker("prepared").1, h.marker("ran").1), (1, 1));
    assert_eq!(h.stages("alpha"), 1);
}

/// The home's `status` as text, and the `sent` of its document.
fn shown(h: &Home) -> (String, serde_json::Value) {
    let out = |args: &[&str]| h.s.command().args(args).output().unwrap().stdout;
    let doc: serde_json::Value = serde_json::from_slice(&out(&["status", "--json"])).unwrap();
    (
        String::from_utf8(out(&["status"])).unwrap(),
        doc["sent"].clone(),
    )
}

/// While its command runs there, until the release file, the run is listed as sent in the home's
/// `status`, as text and in the document; once it has ended, it is not.
#[test]
fn status_lists_sent_while_running() {
    let (h, _peer) = sent("send-status", ANYWHERE, "");
    let run = shell(
        &h,
        "echo started; while [ ! -e \"$0\" ]; do sleep 0.1; done",
        "release",
    );
    until("started", || stdout(&run).starts_with("started"));
    let (text, sent) = shown(&h);
    let line = text.lines().find(|l| l.starts_with("sent: "));
    assert!(line.is_some_and(|l| l.starts_with("sent: t to alpha (")));
    let now = i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()).unwrap();
    let since = sent[0]["since_ns"].as_i64().unwrap_or(0);
    assert!(now - 60_000_000_000 < since && since <= now, "{sent}");
    let id = sent[0]["id"].as_str().unwrap_or("");
    assert!(line.is_some_and(|l| l.ends_with(id)), "{line:?}");
    let want = serde_json::json!([{"id": id, "label": "t", "host": "alpha", "since_ns": since}]);
    assert_eq!(sent, want);
    assert_eq!(run.finish(), 0, "{}", run.stderr());
    let (text, sent) = shown(&h);
    assert!(!text.contains("\nsent: "), "{text}");
    assert_eq!(sent, serde_json::json!([]));
    let away = std::fs::read_dir(h.s.state().join("pool/away")).unwrap();
    assert_eq!(away.count(), 0);
}

/// The away file of a run killed while sent, its lock free: `status` does not list it, and the
/// next send removes it. Mutation: never remove one.
#[test]
fn stale_away_removed() {
    let (h, _peer) = sent("send-stale-away", ANYWHERE, "");
    let stale = h.s.state().join("pool/away/1-0");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, r#"{"label":"t","host":"alpha","since_ns":1}"#).unwrap();
    assert_eq!(shown(&h).1, serde_json::json!([]));
    assert_eq!(h.wait("t", &OLD).exited(BOUND), Some(0));
    assert!(!stale.exists());
}

/// A sent run is in the run log of the peer that ran it, never in the home's.
#[test]
fn stats_does_not_count_sent() {
    let (h, peer) = sent("send-stats", ANYWHERE, "");
    assert_eq!(h.wait("t", &OLD).exited(BOUND), Some(0));
    let stats = |s: &Scratch| {
        s.command()
            .args(["stats", "--label", "t"])
            .output()
            .unwrap()
    };
    let none = |s: &Scratch| String::from_utf8_lossy(&stats(s).stdout).contains("no runs recorded");
    until("the peer's run log", || !none(&peer));
    assert!(none(&h.s));
}

/// An invented secret.
const SECRET: &str = "invented-7f3a91";

/// A home whose label `t` needs two `.env` files, which `alpha` may get, one of them ignored, and has
/// this `prepare`; and the peer.
fn with_env_files(name: &str, prepare: &str) -> (Home, Scratch) {
    let needs = "where = \"anywhere\"\nenv_files = [\".env.test\", \"web/.env\", \".env.none\"]";
    let needs = format!("[needs.\"t\"]\n{needs}\nprepare = '''{prepare}'''\n");
    let (h, peer) = sent(name, &needs, "");
    let config = ALPHA.replacen('\n', "\nenv_files_to = [\"alpha\"]\n", 1);
    std::fs::write(h.s.state().join("config.toml"), config + ROOM).unwrap();
    std::fs::create_dir(h.repo().join("web")).unwrap();
    for (file, body) in [
        (".gitignore", ".env.test\nout/\n"),
        (".env.test", SECRET),
        ("web/.env", SECRET),
        ("web/.env.other", ""),
    ] {
        std::fs::write(h.repo().join(file), body).unwrap();
    }
    (h, peer)
}

/// A run that is not repeated when its machine is lost, whose command is `script`.
fn once(h: &Home, script: &str) -> home::Run {
    let args = ["--restart=no", "--", "/bin/sh", "-c", script];
    h.wait("t", &[&OLD[..], &args].concat())
}

/// What `/bin/sh -c SCRIPT` prints.
fn sh(script: &str) -> String {
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", script])
        .output();
    String::from_utf8(out.unwrap().stdout).unwrap()
}

/// The files under the peer's `pool/` that hold the secret.
fn secrets(peer: &Scratch) -> String {
    sh(&format!("grep -rl {SECRET} '{}'", peer.state().display()))
}

/// How many sessions' directories the peer has, a closed one too.
fn runs(peer: &Scratch) -> usize {
    std::fs::read_dir(peer.state().join("pool/run")).map_or(0, Iterator::count)
}

/// Fails when the secret is in a file of either state directory or in what `run` said, or when the
/// peer still has a file of a workspace or of a run.
fn leaves_nothing(h: &Home, peer: &Scratch, run: &home::Run) {
    assert_eq!(runs(peer), 0, "{}", run.stderr());
    let (here, there) = (h.s.state(), peer.state());
    let pool = there.join("pool");
    let left = "-type f ! -name '*.lock' ! -name '*.stamp'";
    let left = sh(&format!("cd '{}' && find ws run {left}", pool.display()));
    let here = sh(&format!("grep -rl {SECRET} '{}'", here.display()));
    assert_eq!((&*secrets(peer), &*here, &*left), ("", "", ""));
    assert!(![run.stderr(), stdout(run)].concat().contains(SECRET));
}

/// The arguments of the processes that `root` started, all of them; `None` when `ps` gives a name alone,
/// in parentheses, for one, as it does now and then on macOS.
fn args_under(root: u32) -> Option<String> {
    let all = sh("ps -axo pid=,ppid=,args=");
    let mut tree = vec![root.to_string()];
    let mut args = String::new();
    // A child may be listed before its parent.
    for _ in 0..12 {
        for line in all.lines() {
            let words: Vec<_> = line.split_whitespace().collect();
            let (pid, parent) = (words[0].to_owned(), words[1].to_owned());
            if tree.contains(&parent) && !tree.contains(&pid) {
                if words.len() < 3 || words[2].starts_with('(') {
                    return None;
                }
                tree.push(pid);
                args += line;
            }
        }
    }
    Some(args)
}

/// The command there finds the named files, for the owner only, and `prepare` does not. Whatever ends
/// the run, the values are gone there after it, what a build made of them in a folder it closed
/// included, and they are in no output, offer, record or argument. A file that is not here is not
/// made up. Mutations: put the files in the tree before `prepare`; make them with the usual mode;
/// do not open what is closed to delete it, the session's own directory included, or to
/// read the command's group from it; leave them when the run is lost, or after a crash; give
/// the run a workspace that another gets.
#[test]
fn env_files_reach_the_command_and_go() {
    let (h, peer) = with_env_files("send-env-files", "! ls .env.test && ! ls web/.env");
    let build =
        "for d in out/ro ../beside/ro; do mkdir -p $d; cp .env.test $d/built; chmod 555 $d; done
        echo started";
    let script = "ls -l .env.test web/.env | cut -c1-10 > \"$0\"; cat .env.test web/.env >> \"$0\"
        ls .env.none;";
    let run = shell(
        &h,
        &format!("{script} {build}; until [ -e \"$0.seen\" ]; do sleep 0.2; done; exit 3"),
        "got",
    );
    let started = |run: &home::Run| until("started", || stdout(run).starts_with("started"));
    started(&run);
    let mut args = String::new();
    until("the arguments of all its processes", || {
        args = args_under(run.child.borrow().id()).unwrap_or_default();
        args.contains("pool-serve")
    });
    assert!(!args.contains(SECRET), "{args}");
    std::fs::write(h.marker("got").0 + ".seen", "").unwrap();
    assert_eq!(run.exited(BOUND), Some(3), "{}", run.stderr());
    let got = std::fs::read_to_string(h.marker("got").0).unwrap();
    assert_eq!(got, format!("-rw-------\n-rw-------\n{SECRET}{SECRET}"));
    let line =
        "(macos); went there for the run: .env.test, web/.env; stayed here: web/.env.other\n";
    let line = line.replace("macos", std::env::consts::OS);
    assert!(run.stderr().ends_with(&line), "{}", run.stderr());
    let session = read(&h, 0);
    assert!(!session.split("\ngo ").next().unwrap().contains(SECRET));
    leaves_nothing(&h, &peer, &run);

    // It ignores SIGTERM, and closes the directory that names its group there.
    let command = h.marker("pid").0;
    for (sig, code) in [("-INT", 130), ("-KILL", 69)] {
        let held =
            format!("echo $$ $PPID > {command}; trap '' TERM; {build}; chmod 000 ..; sleep 60");
        let run = once(&h, &held);
        started(&run);
        let pids = std::fs::read_to_string(&command).unwrap();
        let (command, proxy) = pids.trim().split_once(' ').unwrap();
        let here = run.child.borrow().id().to_string();
        assert!(kill(sig, if sig == "-INT" { &here } else { proxy }));
        assert_eq!(run.exited(BOUND), Some(code), "{}", run.stderr());
        let told = run.stderr().contains("; went there: .env.test, web/.env; ");
        assert_eq!(told, code == 69, "{}", run.stderr());
        // After the signal here the peer ends the group in 5 s, with nobody to tell.
        let over = || runs(&peer) == 0;
        within(Duration::from_secs(9), "the session's end there", over);
        assert!(!kill("-0", command), "{sig}");
        leaves_nothing(&h, &peer, &run);
    }

    // As a crash of that machine while a run of another label waits there: that one never gets the
    // files, and the next session deletes them.
    let run = once(&h, "echo started; chmod 000 ..; sleep 4");
    started(&run);
    let needs = ANYWHERE.to_owned() + "env_files = []\n";
    std::fs::write(h.s.state().join("needs.toml"), needs).unwrap();
    let waits = shell(&h, "ls -aR . > \"$0\"", "seen");
    until("the ticket there", || ticket(&peer, "t").is_some());
    assert!(kill("-KILL", &h.record("alpha", 3, "serve")));
    assert_eq!(run.exited(BOUND), Some(69), "{}", run.stderr());
    assert_eq!(waits.exited(BOUND), Some(0), "{}", waits.stderr());
    let line = "stayed here: web/.env, web/.env.other, .env.test\n";
    assert!(waits.stderr().ends_with(line), "{}", waits.stderr());
    let seen = std::fs::read_to_string(h.marker("seen").0).unwrap();
    assert!(!seen.contains(".env"), "{seen}");
    let next = shell(&h, "echo started; sleep 2", "x");
    started(&next);
    assert_eq!((runs(&peer), &*secrets(&peer)), (1, ""));
    assert_eq!(next.exited(BOUND), Some(0), "{}", next.stderr());
}

/// What `prepare` leaves under a file's name gives way to it, and a folder outside that `prepare` or
/// the command links into the tree is neither written nor emptied, on a machine whose `git` has no
/// templates too. Files that cannot be put there are said, and the command does not start.
/// Mutations: `cp` the files; delete them by name; start whatever `tar` did, first or second.
#[test]
fn env_files_follow_no_link() {
    let out = std::env::temp_dir().join(format!("robosled-env-out-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join(".env"), "kept").unwrap();
    let link = format!("rm -rf web; ln -s '{}' web", out.display());
    let prepare = format!("echo old > .env.test; {link}");
    let (h, _peer) = with_env_files("send-env-link", &prepare);
    slow(
        &h,
        "init",
        "set -- -c init.templateDir=ATnone \"$@\"; touch ATinit",
    );
    let script = format!("ls -l .env.test | cut -c1-10; cat .env.test > \"$0\"; {link}");
    let run = shell(&h, &script, "got");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(stdout(&run), "-rw-------\n");
    assert_eq!(std::fs::read_to_string(h.marker("got").0).unwrap(), SECRET);
    assert_eq!(std::fs::read_to_string(out.join(".env")).unwrap(), "kept");
    std::fs::remove_dir_all(out).unwrap();
    assert!(h.s.0.join("init").exists());

    // Closed, nothing new can be made there any more.
    let closed = "rm -r ../files; chmod 555 ..";
    for (i, prepare) in ["mkdir -p .env.test/x", "rm -r ../files", closed]
        .iter()
        .enumerate()
    {
        let (h, _peer) = with_env_files(&format!("send-env-unput-{i}"), prepare);
        let run = shell(&h, "echo >> \"$0\"", "ran");
        let line = "robosled: cannot put the .env files there\n";
        until(line, || run.stderr().contains(line));
        until("its return", || {
            run.stderr().contains("alpha did not take the run")
        });
        assert_eq!(h.marker("ran").1, 0, "{}", run.stderr());
    }
}

/// A link that stops halfway through the files, for a cancel and for Ctrl-C: the other machine has
/// nothing of them on its disk, before the run's end or after it, and the command never starts.
/// Mutation: keep there what has arrived.
#[test]
fn half_sent_env_files_are_nowhere() {
    let (h, peer) = with_env_files("send-env-half", "true");
    // Each of these is six bytes on the way: more than the pipes hold.
    let body = SECRET.to_owned() + &"\u{1}".repeat(60_000);
    std::fs::write(h.repo().join(".env.test"), body).unwrap();
    let ssh = std::fs::read_to_string(h.shim.join("ssh")).unwrap();
    let tee = "tee -a \"$r.stdin\" <&3 2>/dev/null";
    assert!(ssh.contains(tee));
    h.script("ssh", &ssh.replace(tee, "link \"$r.half\" <&3"));
    let link = r#"#!/usr/bin/perl
while (sysread STDIN, my $b, 4096) {
    syswrite STDOUT, $b;
    $all .= $b;
    my $at = index $all, '{".env.test"';
    if ($at >= 0 && length($all) - $at > 150_000) { open F, '>', $ARGV[0]; sleep 100 }
}
"#;
    h.script("link", link);
    for signal in [false, true] {
        let before = h.sessions(Some("alpha"));
        let run = shell(&h, "echo >> \"$0\"", "ran");
        until("the files on their way", || {
            let n = h.sessions(Some("alpha"));
            n > before && h.shim.join(format!("alpha.{}.half", n - 1)).exists()
        });
        std::thread::sleep(SETTLE);
        assert_eq!((runs(&peer), &*secrets(&peer)), (1, ""));
        if signal {
            assert!(kill("-INT", &run.child.borrow().id().to_string()));
            assert_eq!(run.exited(BOUND), Some(130), "{}", run.stderr());
        } else {
            cancel(&h, &run);
        }
        until("the session's end there", || runs(&peer) == 0);
        leaves_nothing(&h, &peer, &run);
        assert_eq!(h.marker("ran").1, 0);
    }
}

/// A Mac that `ssh` woke with its lid closed takes no run, and the same Mac in use does. It is no
/// refusal for good, so the run says nothing of it. Mutations: do not look there; take its answer
/// for a refusal.
#[test]
fn a_half_awake_mac_takes_nothing() {
    let (h, _peer) = sent("send-half-awake", ANYWHERE, "");
    // 9 is what a closed Mac said while `ssh` had it awake, 15 one in use.
    for (bits, code) in [(9, None), (15, Some(0))] {
        h.capabilities(bits);
        let before = h.sessions(Some("alpha"));
        let run = shell(&h, "echo >> \"$0\"", "ran");
        until("a session", || h.sessions(Some("alpha")) > before);
        let bound = if code.is_some() { BOUND } else { SETTLE * 3 };
        assert_eq!(run.exited(bound), code, "{}", run.stderr());
        assert_eq!(gos(&h), usize::from(code.is_some()));
        assert!(!run.stderr().contains("waiting here;"), "{}", run.stderr());
    }
}

/// A command that puts a link in the place of its session's directory: what the link leads to keeps
/// its files, at the run's end and, when `pool-serve` is killed there, at the next session's
/// cleaning; the link goes, and the files that were sent with it. Mutations: list or empty the
/// directory by its path.
#[test]
fn cleaning_follows_no_link() {
    let out = std::env::temp_dir().join(format!("robosled-clean-out-{}", std::process::id()));
    std::fs::create_dir_all(out.join("sub")).unwrap();
    let files = ["kept", "sub/kept", ".lock2"].map(|f| out.join(f));
    let all_there = || files.iter().all(|f| f.exists());
    files
        .iter()
        .for_each(|f| std::fs::write(f, "kept").unwrap());
    let (h, peer) = with_env_files("send-clean-link", "true");
    let runs = peer.state().join("pool/run");
    let ids = || std::fs::read_dir(&runs).map_or(0, Iterator::count);
    let swap = format!(
        "d=$(cd .. && pwd); mv $d $d.aside; ln -s '{}' $d",
        out.display()
    );

    let run = once(&h, &swap);
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(all_there());
    assert!(
        !runs
            .read_dir()
            .unwrap()
            .flatten()
            .any(|e| e.path().is_symlink())
    );

    let run = once(&h, &format!("{swap}; echo started; sleep 3"));
    until("started", || stdout(&run).starts_with("started"));
    let n = h.sessions(Some("alpha")) - 1;
    assert!(kill("-KILL", &h.record("alpha", n, "serve")));
    assert_eq!(run.exited(BOUND), Some(69), "{}", run.stderr());
    // As old as a directory without a lock must be to go.
    let old = format!(
        "touch -t 202001010000 '{}' '{}'/*",
        out.display(),
        runs.display()
    );
    sh(&old);
    let run = once(&h, "true");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(all_there());
    assert_eq!((ids(), &*secrets(&peer)), (0, ""));
    std::fs::remove_dir_all(out).unwrap();
}

/// What a command leaves in its workspace never leads the next run's `git` out: a link in the place of
/// the workspace, of its `.git` or of a part of that, a work tree set elsewhere, a hook. The other
/// repository keeps its branch, its edits and its files, the next run finds its own files, a
/// repository of its own, and what `prepare` made. Mutations: work in the workspace's own `.git`;
/// take a link for the workspace; keep the stamp of one made anew.
#[test]
fn no_workspace_leads_git_out() {
    let mut bad = Vec::new();
    for (i, leave) in [
        "d=$PWD; mv $d $d.aside; ln -s OUT $d",
        "git config core.worktree OUT",
        "rm -rf .git; ln -s OUT/.git .git",
        "rm -rf .git; echo 'gitdir: OUT/.git' > .git",
        "rm -rf .git/objects; ln -s OUT/.git/objects .git/objects",
        "mv sub sub.aside; ln -s OUT sub",
        "ln -sf OUT/f .git/objects/info/alternates; ln -sf OUT/untracked .git/index",
        "for h in post-checkout reference-transaction; do
           printf '#!/bin/sh\necho >> OUT/f\n' > .git/hooks/$h; chmod +x .git/hooks/$h; done
         git config core.fsmonitor .git/hooks/post-checkout",
    ]
    .iter()
    .enumerate()
    {
        let needs = "prepare = \"echo >> made\"\nprepare_key = [\"key\"]\n";
        let (h, _peer) = sent(
            &format!("send-git-out-{i}"),
            &(ANYWHERE.to_owned() + needs),
            "",
        );
        let write = |name: &str, text: &str| std::fs::write(h.repo().join(name), text).unwrap();
        std::fs::create_dir(h.repo().join("sub")).unwrap();
        write("sub/f", "ours\n");
        write("key", "");
        write(".gitignore", "made\n");
        let out = h.s.0.join("other").to_str().unwrap().to_owned();
        sh(&format!(
            "git init -q '{out}' && cd '{out}' && echo old > f && git add f && \
             git -c user.name=t -c user.email=t@example.com commit -qm a && \
             echo edit > f && echo new > untracked"
        ));
        let state = || {
            sh(&format!(
                "cd '{out}' && ls -A . .git/objects/info; cat f untracked; git status -sb; git log --all"
            ))
        };
        let before = state();
        assert!(before.contains("edit"), "{before}");
        let run = shell(&h, &leave.replace("OUT", &out), "x");
        assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
        write("mine", "");
        let run = shell(
            &h,
            "ls; cat sub/f; git status --porcelain; git log --oneline | grep -c .",
            "x",
        );
        let ended = (run.exited(BOUND), stdout(&run));
        if state() != before || ended != (Some(0), "key\nmade\nmine\nsub\nours\n2\n".into()) {
            bad.push(format!("{leave}: {ended:?}\n{}\n{}", run.stderr(), state()));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// `prepare` moves its workspace and leaves a link there, or one in the place of the stamp: the `.env`
/// files do not go where the link leads, and the command does not start; a file outside keeps its
/// text. Mutations: put them there whatever the place is; write the stamp through the link.
#[test]
fn prepare_leads_no_file_out() {
    let out = std::env::temp_dir().join(format!("robosled-prepare-out-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    let kept = [".env.test", "stamp"].map(|f| out.join(f));
    kept.iter().for_each(|f| std::fs::write(f, "kept").unwrap());
    let all_kept = || {
        kept.iter()
            .all(|f| std::fs::read_to_string(f).unwrap() == "kept")
    };
    let link = |what: &str| what.replace("OUT", out.to_str().unwrap());

    let moved = link("d=$PWD; mv $d $d.aside; ln -s OUT $d");
    let (h, _peer) = with_env_files("send-prepare-moves", &moved);
    let run = shell(&h, "echo >> \"$0\"", "ran");
    let line = "robosled: cannot put the .env files there\n";
    until("a word", || {
        run.stderr().contains(line) || h.marker("ran").1 > 0
    });
    assert!(all_kept());
    assert_eq!(
        (h.marker("ran").1, std::fs::read_dir(&out).unwrap().count()),
        (0, 2)
    );

    let stamp = link("ln -s OUT/stamp ../${PWD##*/}.stamp");
    let needs = format!("{ANYWHERE}prepare = '''{stamp}'''\nprepare_key = [\"key\"]\n");
    let (h, _peer) = sent("send-prepare-stamp", &needs, "");
    std::fs::write(h.repo().join("key"), "").unwrap();
    let run = shell(&h, "true", "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert!(all_kept());
    std::fs::remove_dir_all(out).unwrap();
}

/// While `prepare` runs the session's directory says that the command has not started: on a disk that
/// `prepare` filled the wrapper could not write that any more. The command does not find it. Mutations:
/// do not write it before; leave it for the command.
#[test]
fn a_command_not_started_is_marked_before() {
    let out = std::env::temp_dir().join(format!("robosled-mark-{}", std::process::id()));
    let prepare = format!("cat ../verdict > '{}'", out.display());
    let (h, _peer) = with_env_files("send-env-mark", &prepare);
    let run = shell(&h, "test ! -e ../verdict", "x");
    assert_eq!(run.exited(BOUND), Some(0), "{}", run.stderr());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "not started\n");
    std::fs::remove_file(out).unwrap();
}

/// `prepare` leaves the disk full, or with less room than an `.env` file takes: that is missing or cut, it
/// cannot be written down, and the command does not start; the run waits here again. Mutations: do not
/// say before that the command has not started; start it whatever `tar` said.
#[cfg(target_os = "macos")]
#[test]
fn a_full_disk_starts_no_command() {
    struct Volume(std::path::PathBuf);
    impl Drop for Volume {
        fn drop(&mut self) {
            let mut detach = std::process::Command::new("hdiutil");
            let detach = detach.args(["detach", "-quiet", "-force"]).arg(&self.0);
            let _ = detach.status();
        }
    }
    for (i, (system, left)) in [("APFS", 0), ("HFS+", 0), ("HFS+", 2), ("HFS+", 10)]
        .into_iter()
        .enumerate()
    {
        // Files of 4 KiB until none fits, then `left` of them away again; the peer's directory, off
        // the volume, then has `filled`.
        let fill = format!(
            "exec 2>/dev/null; for i in 1 2 3 4 5 6 7 8 9; do cat /dev/zero > fill$i; sync; done
             i=0; while [ $i -lt 400 ] && head -c 4096 /dev/zero > s$i; do i=$((i+1)); done
             rm s$i; n=0; while [ $n -lt {left} ]; do i=$((i-1)); rm s$i; n=$((n+1)); done; sync; : > ../../../../../filled"
        );
        let (h, peer) = with_env_files(&format!("send-env-full-{i}"), &fill);
        std::fs::write(h.repo().join(".env.test"), "x=1234567\n".repeat(6000)).unwrap();
        let (at, image) = (peer.state().join("pool/run"), h.s.0.join("small.dmg"));
        std::fs::create_dir_all(&at).unwrap();
        let create = format!("hdiutil create -quiet -size 12m -fs {system} -volname robosledtest");
        let attach = "hdiutil attach -quiet -nobrowse -mountpoint";
        let (image, mount) = (image.display(), at.display());
        let volume = Volume(at.clone());
        sh(&format!(
            "{create} '{image}' && {attach} '{mount}' '{image}'"
        ));
        let run = shell(&h, "wc -c .env.test; echo >> \"$0\"", "ran");
        // `sync` waits for every disk of the machine, over a minute beside other tests that write.
        within(Duration::from_secs(180), "full volume", || {
            peer.0.join("filled").exists()
        });
        until("its return", || {
            run.stderr().contains("alpha did not take the run") || h.marker("ran").1 > 0
        });
        let said = format!("{system}, {left} left: {}{}", stdout(&run), run.stderr());
        assert_eq!(h.marker("ran").1, 0, "{said}");
        assert!(said.contains("cannot put the .env files there"), "{said}");
        drop(volume);
    }
}

/// A checkout there that fails twice is a refusal that says why. Mutation: drop the reason.
#[test]
fn a_failed_checkout_says_why() {
    let (h, _peer) = sent("send-no-checkout", ANYWHERE, "");
    slow(&h, "checkout", "echo 'no checkout today' >&2; exit 1");
    let run = shell(&h, "echo >> \"$0\"", "ran");
    let why = "robosled: pool: cannot set the run up there: git: no checkout today\n";
    until("its return", || {
        run.stderr().contains("alpha did not take the run")
    });
    assert!(run.stderr().contains(why), "{}", run.stderr());
    assert_eq!(h.marker("ran").1, 0);
}

/// A signal ends the run while `prepare` runs there, as a memory stop does: that is the run's end and no
/// refusal, after which it would wait here again. Mutation: take every end before the command for a
/// refusal.
#[test]
fn a_signal_in_prepare_is_the_runs_end() {
    let needs = format!("{ANYWHERE}prepare = \"kill -TERM $PPID; sleep 5\"\n");
    let (h, _peer) = sent("send-prepare-signal", &needs, "");
    let run = shell_as(&h, "--restart=no", "true", "x");
    assert_eq!(run.exited(BOUND), Some(143), "{}", run.stderr());
}

/// A part of `pool/` that is a link, on the machine that would take the run or on the one that would
/// send it: no run goes, the reason names the part, and what the link leads to stays. Mutations: look
/// at `pool/` alone; look on one machine only.
#[test]
fn a_linked_part_of_pool_takes_and_sends_nothing() {
    let mut bad = Vec::new();
    for (i, (there, part)) in [
        (true, "pool"),
        (true, "pool/run"),
        (true, "pool/ws"),
        (true, "pool/ws/repo"),
        (true, "pool/repos/repo.git"),
        (false, "pool/away"),
        (false, "pool/out"),
        (false, "pool/away"),
    ]
    .into_iter()
    .enumerate()
    {
        // One that lacks something here asks at once, and would write in `away/` before that.
        let lacks = if i == 7 {
            "needs = [\"no-such-program\"]\n"
        } else {
            ""
        };
        let needs = ANYWHERE.to_owned() + lacks;
        let (h, peer) = sent(&format!("send-linked-part-{i}"), &needs, "");
        let state = if there { peer.state() } else { h.s.state() };
        let (at, out) = (state.join(part), h.s.0.join("out"));
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::create_dir_all(out.join("yarn")).unwrap();
        let kept = ["yarn.lock", "yarn/kept", "old"].map(|f| out.join(f));
        kept.iter().for_each(|f| std::fs::write(f, "kept").unwrap());
        sh(&format!(
            "touch -t 202001010000 '{0}' '{0}'/*",
            out.display()
        ));
        std::os::unix::fs::symlink(&out, &at).unwrap();
        let run = shell(&h, "true", "x");
        let line = match there {
            true => "waiting here; alpha: ",
            false => "this run stays here: ",
        };
        let line = format!("robosled: {line}{part} there is not a directory of its own\n");
        let line = if there {
            line
        } else {
            line.replace(" there", "")
        };
        let line = match lacks {
            "" => line,
            _ => format!("it may not leave: {part} is not a directory of its own\n"),
        };
        until("a word", || {
            run.stderr().contains(&line) || run.exited(Duration::ZERO).is_some()
        });
        let all = kept.iter().all(|f| f.exists());
        if !run.stderr().contains(&line) || !all || gos(&h) > 0 {
            bad.push(format!("{part}: kept {all}, {}", run.stderr()));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
