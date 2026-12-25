//! The granted run sent: its snapshot and pack, then the command's output and verdict.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufRead, PipeWriter, Read, Seek, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::Thread;
use std::time::{Duration, Instant, SystemTime};

use robosled_core::config;
use robosled_core::engine::report::SentRun;
use robosled_core::spec::{Label, PoolName};
use robosled_sys::event::{Event, EventLoop};
use robosled_sys::spawn::{Exit, Input, Output, capture, set_nonblocking};
use serde::Deserialize;

use super::caller::{BEAT_EVERY, Session, drain, ssh_command};
use super::wire::{
    Changed, LINE_MAX, OfferRequest, StreamFilter, Verdict, go_line, nonce, valid_id,
};
use crate::cmd::run::label::repo_name;
use crate::cmd::run::signals;
use crate::cmd::run::wait::Taken;
use crate::exit::{ExitStatus, Io};
use crate::support::{self, RealClock};
use crate::text::{duration_text, escaped};

/// The longest the sendability check's `git` may take, in all.
const GIT_DEADLINE: Duration = Duration::from_secs(2);
/// The longest one `git` building a snapshot or a pack may take.
const BUILD_DEADLINE: Duration = Duration::from_secs(600);
/// The secret-looking names a snapshot leaves out, at any depth: tracked ones as spelt here, untracked
/// ones in any case, with what is untracked in an `.env*` directory.
const SECRETS: [&str; 7] = [
    ".env*", ".npmrc", ".netrc", "*.pem", "*.key", "id_*", "*.p12",
];
/// A file in `out/` unchanged this long is a killed run's.
const STALE: Duration = Duration::from_secs(3600);
/// A pack over this many bytes is named in the `sent to` line, since untracked files travel unless
/// ignored: this repository packs to about 8 MB, with its build directory unignored to 124 MB.
const BIG_PACK: u64 = 50_000_000;
/// The snapshot's identity and date: one tree on one `HEAD` is one commit.
const IDENTITY: [(&str, &str); 6] = [
    ("GIT_AUTHOR_NAME", "robosled"),
    ("GIT_AUTHOR_EMAIL", "robosled@localhost"),
    ("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z"),
    ("GIT_COMMITTER_NAME", "robosled"),
    ("GIT_COMMITTER_EMAIL", "robosled@localhost"),
    ("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z"),
];

/// The caller's working tree as a commit on top of its `HEAD`, the directory's prefix in it, and
/// the untracked files and `.env*` directories it left here.
pub struct Snapshot {
    pub commit: String,
    pub left_out: Vec<String>,
}

/// Why a run cannot go to another machine, which it says once before it stays here.
#[derive(Clone, Copy, Debug)]
pub struct NotSendable(pub &'static str);

/// The repository id of the work tree at `dir`, and `dir`'s prefix in it: the repository's name
/// in the pool name grammar, `-`, and the first 12 hex of its oldest root commit, which linked
/// worktrees share. A tree another machine could not rebuild without credentials or history is
/// not sendable: outside a work tree, shallow, an unborn `HEAD`, submodules or LFS at the top.
pub fn repo_id(dir: &Path) -> Result<(String, String), NotSendable> {
    let end = Instant::now() + GIT_DEADLINE;
    let flags = [
        "--is-shallow-repository",
        "--show-toplevel",
        "--show-prefix",
        "--git-common-dir",
    ];
    let parsed = git(
        dir,
        &[&["rev-parse"][..], &flags, &["--verify", "HEAD"]].concat(),
        &[],
        end,
    );
    let parsed = parsed.ok_or(NotSendable("not in a git work tree with a commit"))?;
    let [shallow, top, prefix, common, _head] = parsed.lines().collect::<Vec<_>>()[..] else {
        return Err(NotSendable("not in a git work tree with a commit"));
    };
    if shallow != "false" {
        return Err(NotSendable("a shallow repository"));
    }
    let top = Path::new(top);
    if top.join(".gitmodules").exists() {
        return Err(NotSendable("submodules at the top of the repository"));
    }
    let attributes = std::fs::read_to_string(top.join(".gitattributes")).unwrap_or_default();
    if attributes.contains("filter=lfs") {
        return Err(NotSendable("an LFS filter at the top of the repository"));
    }
    let roots = git(dir, &["rev-list", "--max-parents=0", "HEAD"], &[], end);
    let root = roots
        .as_deref()
        .and_then(|r| r.lines().last())
        .and_then(|r| r.get(..12));
    let root = root.ok_or(NotSendable("its history cannot be read"))?;
    let name = repo_name(dir, common.as_bytes()).unwrap_or_default();
    // At most 50 characters, so that the id is at most 63 bytes.
    let name = PoolName::lossy(&String::from_utf8_lossy(&name), 50);
    let id = name.map_or_else(|| root.to_owned(), |n| format!("{}-{root}", n.as_str()));
    Ok((id, prefix.to_owned()))
}

/// The `.env*` files of the work tree `dir` is in, and directories of that name, that no commit
/// has and so stay here, ignored or not. A wholly ignored directory, a `node_modules`, is not
/// looked into.
pub fn env_files(dir: &Path) -> Result<BTreeSet<String>, NotSendable> {
    let args = "status --porcelain -z --no-renames --untracked-files=all --ignored=matching";
    let args: Vec<_> = args.split(' ').collect();
    let listed = git(dir, &args, &[], Instant::now() + BUILD_DEADLINE)
        .ok_or(NotSendable("its .env files could not be listed"))?;
    let env = |name: &str| name.to_ascii_lowercase().starts_with(".env");
    let found = listed.split('\0').filter_map(|entry| {
        let path = entry.strip_prefix("?? ").or(entry.strip_prefix("!! "))?;
        let names: Vec<_> = path.split('/').collect();
        let last = names.iter().position(|name| env(name))?;
        Some(names.get(..=last)?.join("/"))
    });
    Ok(found.collect())
}

/// The working tree at `dir` as a commit on `HEAD`, built through a copy of the index in
/// `corner/out/`, removed after; ignored files and the secret-looking names stay here. The user's
/// index, stash and `HEAD` are untouched. Not sendable as [`repo_id`] says, or when git fails.
pub fn snapshot(dir: &Path, corner: &Path) -> Result<Snapshot, NotSendable> {
    repo_id(dir)?;
    let failed = NotSendable("its snapshot could not be made");
    let end = Instant::now() + BUILD_DEADLINE;
    let real = git(dir, &["rev-parse", "--git-path", "index"], &[], end).ok_or(failed)?;
    let out = out_dir(corner).map_err(|_| failed)?;
    let index = out.join(format!("{}.index", std::process::id()));
    let real = dir.join(real.trim_end());
    // The copy keeps the index's mtime, which git's check for entries written in the same second
    // as their file compares against: a newer copy would ship a staged blob for a later edit.
    let copied = fs::metadata(&real)
        .and_then(|m| m.modified())
        .and_then(|mtime| {
            fs::copy(&real, &index)?;
            fs::File::options()
                .write(true)
                .open(&index)?
                .set_modified(mtime)
        });
    if let Err(e) = copied {
        // Without an index yet, `add` starts from none.
        (e.kind() == io::ErrorKind::NotFound)
            .then_some(())
            .ok_or(failed)?;
    }
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    // Secret-name filter: warns, never refuses; adversary, an honest unignored secret file;
    // anchor, this temporary index; a committed secret passes it.
    let others = |paths: &[&str]| {
        let list = "ls-files -z --others --exclude-standard --full-name --no-empty-directory";
        let list: Vec<_> = list.split(' ').collect();
        git(dir, &[&list, paths].concat(), &env, end)
    };
    let built = (|| {
        let names = SECRETS.map(|name| format!(":(top,glob,icase)**/{name}"));
        let not_within = ["--", ":(top,exclude,glob,icase)**/.env*/**"];
        let mut left_out = others(&[&not_within[..], &names.each_ref().map(|n| &**n)].concat())?;
        // A directory with nothing tracked once, not its files: `.env/` may be a virtualenv.
        left_out += &others(&["--directory", "--", ":(top,glob,icase)**/.env*/**"])?;
        // Tracked names as they are spelt, untracked ones as listed, on stdin: a wider pattern would
        // keep the edit of a tracked `ID_Table.java` here, and it would run stale there.
        let tracked = SECRETS.map(|name| format!(":(top,exclude,glob)**/{name}\0"));
        let untracked = left_out.split_terminator('\0');
        let untracked = untracked.map(|path| format!(":(top,exclude,literal){path}\0"));
        let paths = format!(":/\0{}{}", tracked.concat(), untracked.collect::<String>());
        let add = ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"];
        let io = (Input::Bytes(paths.as_bytes()), Output::Captured);
        let left = end.saturating_duration_since(Instant::now());
        git_in(dir, &add, &env, io, left).ok()?;
        Some((left_out, git(dir, &["write-tree"], &env, end)?))
    })();
    let _ = fs::remove_file(&index);
    let (left_out, tree) = built.ok_or(failed)?;
    let identity = IDENTITY.map(|(name, value)| (name, OsStr::new(value)));
    let args = format!(
        "commit-tree --no-gpg-sign {} -p HEAD -m robosled",
        tree.trim_end()
    );
    let args: Vec<_> = args.split(' ').collect();
    let commit = git(dir, &args, &identity, end).ok_or(failed)?;
    Ok(Snapshot {
        commit: commit.trim_end().to_owned(),
        left_out: left_out.split_terminator('\0').map(String::from).collect(),
    })
}

/// A thin pack of `commit` without what the `bases` this repository has hold, in an unlinked
/// file in `corner/out/`, at its start, and its length: 0 when `commit` is a base.
pub fn pack(dir: &Path, corner: &Path, commit: &str, bases: &[String]) -> io::Result<(File, u64)> {
    let mut file = unlinked(&out_dir(corner)?)?;
    if bases.iter().any(|b| b == commit) {
        return Ok((file, 0));
    }
    let end = Instant::now() + BUILD_DEADLINE;
    // Peer to home: a base that is no commit id never reaches git as an option.
    let known = bases.iter().filter(|b| valid_id(b));
    let known = known.filter(|b| {
        let commit = format!("{b}^{{commit}}");
        git(dir, &["cat-file", "-e", &commit], &[], end).is_some()
    });
    let revs: String = known.map(|b| format!("^{b}\n")).collect();
    let revs = format!("{commit}\n{revs}");
    let args = ["pack-objects", "--revs", "--thin", "--stdout", "-q"];
    let (input, output) = (Input::Bytes(revs.as_bytes()), Output::Fd(file.as_fd()));
    let left = end.saturating_duration_since(Instant::now());
    git_in(dir, &args, &[], (input, output), left)?;
    let n = file.stream_position()?;
    file.rewind()?;
    Ok((file, n))
}

/// The `prepare` key of the label of `class` in the work tree at `dir`: the `git hash-object` id
/// of the class and the blob ids `git hash-object` gives `files`, paths from the top, as the
/// working tree has them.
pub fn prepare_key(dir: &Path, class: &str, files: &[String]) -> io::Result<String> {
    let end = Instant::now() + GIT_DEADLINE;
    let failed = || io::Error::other("git hash-object failed");
    let up = git(dir, &["rev-parse", "--show-cdup"], &[], end).ok_or_else(failed)?;
    let args = [
        &["hash-object", "--"][..],
        &files.iter().map(String::as_str).collect::<Vec<_>>(),
    ];
    let ids = git(&dir.join(up.trim_end()), &args.concat(), &[], end).ok_or_else(failed)?;
    let text = format!("{class}\n{ids}");
    let io = (Input::Bytes(text.as_bytes()), Output::Captured);
    let key = git_in(dir, &["hash-object", "--stdin"], &[], io, GIT_DEADLINE)?;
    Ok(String::from_utf8_lossy(&key).trim_end().to_owned())
}

/// What a stage child reads on its stdin.
#[derive(Deserialize)]
struct Stage {
    host: String,
    request: OfferRequest,
    bases: Vec<String>,
}

/// `robosled pool-stage` (hidden): reads one line `{host, request, bases}`, takes a snapshot of
/// its working directory and ships the request, `pack <commit> <n>` and the thin pack from one
/// unlinked file in `pool/out/` as ssh's stdin, its stdout and stderr nowhere. Its status is
/// ssh's, and after ssh's 0 its stdout names the commit; one that cannot ship exits 70. It says
/// nothing on stderr: the home that starts it reads only its status and stdout.
pub fn stage_main(io: &mut Io) -> ExitStatus {
    match stage(io) {
        Some(Exit::Code(code)) => ExitStatus::Child(code),
        Some(Exit::Signal(sig)) => ExitStatus::ChildSignal(sig),
        None => ExitStatus::Internal,
    }
}

fn stage(io: &mut Io) -> Option<Exit> {
    let mut line = Vec::new();
    let mut stdin = io::stdin().lock().take(LINE_MAX as u64);
    stdin.read_until(b'\n', &mut line).ok()?;
    let Stage {
        host,
        mut request,
        bases,
    } = serde_json::from_slice(&line).ok()?;
    let host = PoolName::new(&host)?;
    let corner = config::paths().ok()?.state_dir.join("pool");
    let dir = std::env::current_dir().ok()?;
    let snap = snapshot(&dir, &corner).ok()?;
    let shipped = (|| {
        let (mut pack, n) = pack(&dir, &corner, &snap.commit, &bases)?;
        (request.nonce, request.stage) = (nonce(), true);
        let mut file = unlinked(&out_dir(&corner)?)?;
        serde_json::to_writer(&mut file, &request)?;
        write!(file, "\npack {} {n}\n", snap.commit)?;
        io::copy(&mut pack, &mut file)?;
        file.rewind()?;
        let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let (program, args, env) = ssh_command(host.as_str(), &env, "pool-serve");
        let null = File::options().write(true).open("/dev/null")?;
        let input = Input::Fd(file.as_fd());
        capture(
            &program,
            &args,
            &env,
            input,
            Output::Fd(null.as_fd()),
            Duration::MAX,
            0,
        )
    })();
    let exit = shipped.ok()?.exit;
    if exit == Exit::Code(0) {
        let _ = io.out(&snap.commit);
    }
    Some(exit)
}

/// How a run sent to a peer ended there.
pub enum Sent {
    Exit(ExitStatus),
    /// Lost before its command started there, refused, or its snapshot or pack failed here, as the
    /// text says: it waits again, at its first arrival.
    Requeue(String),
    /// A run that may be repeated, lost with its machine, as the text says: it waits again too, but
    /// not there, where its command may still be running.
    Lost(String),
}

/// Sends the run `t` took. Its snapshot and the thin pack against the peer's bases and the
/// staged commit are built while a thread beats the lease, stopped and joined before `go` is
/// written. Then `go` and the pack, and the command's output and verdict, relayed until both
/// marks are in. A failure before the pack's last byte, or `refused`, puts the run back in the
/// queue; after it a loss of the machine does so with `restart` and is 69 without, said in a line;
/// a signal that ends a wait closes the session. A command that ended there is reported last:
/// where it ran, what stayed here, what it changed there. From the pack's last byte until it
/// returns, an away file shows the run sent, of `label`.
pub fn go(
    mut t: Taken,
    (label, restart): (&Label, bool),
    corner: &Path,
    events: &mut EventLoop,
    io: &mut Io,
) -> Sent {
    let Some(stdin) = t.session.stdin.take() else {
        return requeue(&t.host, false);
    };
    let mut bases = std::mem::take(&mut t.session.bases);
    bases.extend(t.staged.take());
    let stop = AtomicBool::new(false);
    // The lease is never silent at `go`: the thread beats at once and every 5 s on a borrowed
    // descriptor, and the guard stops it when the build ends, however it ends.
    let built = std::thread::scope(|scope| {
        let beat = scope.spawn(|| beats(&stdin, &stop));
        let _stop = StopBeat(&stop, beat.thread());
        let dir = std::env::current_dir().ok()?;
        let snap = snapshot(&dir, corner).ok()?;
        let (pack, n) = pack(&dir, corner, &snap.commit, &bases).ok()?;
        Some((snap, pack, n))
    });
    let Some((snap, mut pack, n)) = built else {
        return requeue(&t.host, true);
    };
    let mut to = &stdin;
    let written = set_nonblocking(stdin.as_fd(), false)
        .and_then(|()| to.write_all(&go_line(&snap.commit, n)))
        .and_then(|()| io::copy(&mut pack, &mut to));
    if written.is_err() {
        return requeue(&t.host, false);
    }
    let now = RealClock.now().wall.0;
    let waited = now.saturating_sub(t.first_arrival.0);
    let waited = duration_text(Duration::from_nanos(u64::try_from(waited).unwrap_or(0)));
    let host = t.host.as_str();
    let _away = Away::publish(
        corner,
        &SentRun {
            label: String::from_utf8_lossy(label.as_bytes()).into_owned(),
            host: host.to_owned(),
            since_ns: now,
        },
    );
    let _ = io.err(&sent_line(host, (&waited, &t.session.env), n));
    let failed = |io: &mut Io, why: String| {
        let _ = io.err(&format!("robosled: {why}"));
        Sent::Exit(ExitStatus::Unavailable)
    };
    let lost = |io: &mut Io, why: String| match restart {
        true => Sent::Lost(why),
        false => failed(io, why),
    };
    match relay(&mut t.session, &stdin, events, io) {
        Err(sig) => Sent::Exit(ExitStatus::ChildSignal(sig)),
        Ok(Some(Verdict::Exit(n, changed))) => {
            let ran = (host, t.session.system.as_str());
            let _ = io.err(&escaped(report(ran, &snap.left_out, changed.as_ref())));
            Sent::Exit(ExitStatus::Child(n))
        }
        Ok(Some(Verdict::Refused)) => requeue(host, false),
        Ok(Some(Verdict::LostLease)) => lost(
            io,
            format!("{host} ended the run: no word from this machine for 30 s"),
        ),
        Ok(Some(Verdict::LostWorker)) => lost(
            io,
            format!("robosled on {host} died mid-run; the command's group was ended there"),
        ),
        Ok(Some(Verdict::LostPrepare(n))) => {
            failed(io, format!("prepare failed on {host} (exit {n})"))
        }
        Ok(None) => {
            let why = match t.session.child.try_reap() {
                Ok(Some((Exit::Code(n), _))) => format!("ssh exited {n}"),
                Ok(Some((Exit::Signal(n), _))) => format!("ssh ended by signal {n}"),
                _ => "its streams ended".into(),
            };
            lost(
                io,
                format!(
                    "{host} lost mid-run ({why}); it may still be running there: up to 35 s \
                     while that machine is awake, longer if it sleeps"
                ),
            )
        }
    }
}

/// The file `corner/away/<pid>-<seq>` of a run sent, locked while it lives, removed when it is
/// dropped. A file in `away/` whose lock is free, and that has a body, is a killed run's: the
/// next one made removes it. An empty one may be another run's, made and not yet locked.
struct Away(PathBuf, File);

impl Away {
    fn publish(corner: &Path, run: &SentRun) -> Option<Away> {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let away = corner.join("away");
        fs::create_dir_all(&away).ok()?;
        for entry in fs::read_dir(&away).ok()?.flatten() {
            let file = File::open(entry.path());
            let had = |f: &File| f.metadata().is_ok_and(|m| m.len() > 0);
            if file.is_ok_and(|f| had(&f) && f.try_lock().is_ok()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = away.join(format!("{}-{seq}", std::process::id()));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()?;
        let away = Away(path, file);
        away.1.lock().ok()?;
        serde_json::to_writer(&away.1, run).ok()?;
        Some(away)
    }
}

impl Drop for Away {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A run not sent after all: its snapshot or pack failed `here`, or `host` did not take it.
fn requeue(host: &str, here: bool) -> Sent {
    Sent::Requeue(match here {
        true => format!("the run's snapshot or pack for {host} failed here"),
        false => format!("{host} did not take the run"),
    })
}

/// Writes an empty line on `to` at once and then every 5 s until `stop`; a failed write ends it.
fn beats(mut to: &PipeWriter, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) && to.write(b"\n").is_ok() {
        let due = Instant::now() + BEAT_EVERY;
        while !stop.load(Ordering::Acquire)
            && let Some(left) = due.checked_duration_since(Instant::now())
        {
            std::thread::park_timeout(left);
        }
    }
}

/// Stops the beat thread when it is dropped: the flag set, the thread woken.
struct StopBeat<'a>(&'a AtomicBool, &'a Thread);

impl Drop for StopBeat<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        self.1.unpark();
    }
}

/// Passes the session's stdout and stderr on, each through its filter, beating the lease every
/// 5 s on a 1 s timer, until both marks are in or both streams have ended: the trailer's verdict,
/// `None` without both marks; a signal that ends a wait ends it with that signal.
fn relay(
    s: &mut Session,
    stdin: &PipeWriter,
    events: &mut EventLoop,
    io: &mut Io,
) -> Result<Option<Verdict>, i32> {
    let streams = [s.stdout.take(), s.stderr.take()];
    let mut streams = streams.map(|r| (r, StreamFilter::new(&s.nonce), None));
    for reader in streams.iter().filter_map(|s| s.0.as_ref()) {
        // Already watched for the wait on Linux, where a second watch fails and is not needed.
        let _ = events.watch_read(reader.as_fd(), 0);
    }
    let _ = events.arm_timer(Duration::from_secs(1));
    let mut next_beat = Instant::now() + BEAT_EVERY;
    let mut last = b'\n';
    let ended = loop {
        let mut over = true;
        for (i, (stream, filter, mark)) in streams.iter_mut().enumerate() {
            let gone = drain(stream, |bytes| {
                let (out, got) = filter.feed(bytes);
                let _ = io.raw(i == 1, &out);
                if let (1, Some(&byte)) = (i, out.last()) {
                    last = byte;
                }
                *mark = mark.take().or(got);
            });
            over &= gone || mark.is_some();
        }
        if over {
            break Ok(());
        }
        match events.wait(None) {
            Ok(Some(Event::Signal(sig))) if signals::between_steps(sig) => break Err(sig),
            Ok(Some(Event::Timer)) if Instant::now() >= next_beat => {
                let _ = (&*stdin).write(b"\n");
                next_beat = Instant::now() + BEAT_EVERY;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
            _ => {}
        }
    };
    let _ = events.disarm_timer();
    ended?;
    let [(_, out, end), (_, err, trailer)] = streams;
    for (i, filter, marked) in [(false, out, end.is_some()), (true, err, trailer.is_some())] {
        if !marked {
            // A stream that ended without its mark: what was held back for one.
            let _ = io.raw(i, &filter.finish());
        }
    }
    if last != b'\n' {
        // The line that follows is this process's, not the end of the command's last one.
        let _ = io.raw(true, b"\n");
    }
    let verdict = trailer.and_then(|t| Verdict::parse_trailer(&t, &s.nonce));
    Ok(verdict.filter(|_| end.is_some()))
}

/// `corner/out/`, made when absent, every file in it older than an hour removed first.
fn out_dir(corner: &Path) -> io::Result<std::path::PathBuf> {
    let out = corner.join("out");
    fs::create_dir_all(&out)?;
    let now = SystemTime::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    for entry in fs::read_dir(&out)?.flatten() {
        // By the inode's change time, not mtime: a snapshot's index copy keeps its source's mtime.
        let changed = entry.metadata().map(|m| m.ctime());
        let changed = changed.map_or(now, |t| u64::try_from(t).unwrap_or(now));
        if now.saturating_sub(changed) > STALE.as_secs() {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(out)
}

/// A new file in `out`, removed from it at once: a killed run or session leaves nothing.
pub(super) fn unlinked(out: &Path) -> io::Result<File> {
    let path = out.join(nonce());
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    fs::remove_file(&path)?;
    Ok(file)
}

/// [`support::git`] in the caller's `dir`. Adversary: a repository that carries a git directory
/// among its files, whose configuration names commands. Anchor: this option, which outranks every
/// configuration file; only `.git`, which no repository can carry, is then found by itself.
fn git_in(
    dir: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
    io: (Input<'_>, Output<'_>),
    left: Duration,
) -> io::Result<Vec<u8>> {
    let args = [&["-c", "safe.bareRepository=explicit"][..], args].concat();
    support::git(("-C", dir), &args, env, io, left)
}

/// What `git -C dir ARGS`, with `env` added, prints when it ends with 0 before `end`.
fn git(dir: &Path, args: &[&str], env: &[(&str, &OsStr)], end: Instant) -> Option<String> {
    let left = end.saturating_duration_since(Instant::now());
    let io = (Input::Null, Output::Captured);
    String::from_utf8(git_in(dir, args, env, io, left).ok()?).ok()
}

/// The line after a command that ended on another machine: what a caller may have relied on and
/// did not get.
fn report((host, system): (&str, &str), left: &[String], changed: Option<&Changed>) -> String {
    let mut line = format!("robosled: ran on {host} ({system})");
    if !left.is_empty() {
        line += &format!("; stayed here: {}", left.join(", "));
    }
    match changed {
        None => line += "; what it changed there is not known",
        Some(c) if c.total > 0 => {
            line += &format!("; changed there, not brought back: {}", c.names.join(", "));
            if let more @ 1.. = c.total.saturating_sub(c.names.len()) {
                line += &format!(" and {more} more");
            }
        }
        Some(_) => {}
    }
    line
}

/// The line that says the run left, with the names of the variables that went with it, and its
/// pack's size when that is over `BIG_PACK`.
fn sent_line(host: &str, (waited, env): (&str, &[String]), n: u64) -> String {
    let with = match env {
        [] => String::new(),
        names => format!("; with {}", names.join(", ")),
    };
    let big = if n > BIG_PACK {
        format!(
            "; {} MB sent: untracked files travel unless ignored",
            n / 1_000_000
        )
    } else {
        String::new()
    };
    format!("robosled: sent to {host} (waited {waited} here{with}{big})")
}

#[cfg(test)]
mod tests {
    use super::super::corner::fixture::Scratch;
    use super::*;

    /// A pack over 50 MB is named, one at 50 MB is not. Mutation: never name it.
    #[test]
    fn a_big_pack_is_named() {
        let line = |n| sent_line("alpha", ("2m00s", &[]), n);
        assert_eq!(
            line(50_000_000),
            "robosled: sent to alpha (waited 2m00s here)"
        );
        assert_eq!(
            line(124_000_000),
            "robosled: sent to alpha (waited 2m00s here; 124 MB sent: untracked files travel \
             unless ignored)"
        );
    }

    /// A file written now in `out/` stays even when its mtime is older than a killed run's, as a
    /// snapshot's index copy keeps its source's. Mutation: judge the sweep by mtime.
    #[test]
    fn the_sweep_leaves_a_new_file_with_an_old_mtime() {
        let s = Scratch::new("sweep");
        let copy = s.0.join("out/1.index");
        fs::create_dir_all(s.0.join("out")).unwrap();
        let file = File::create(&copy).unwrap();
        file.set_modified(SystemTime::now() - 2 * STALE).unwrap();
        out_dir(&s.0).unwrap();
        assert!(copy.exists(), "the sweep removed a file written just now");
    }
}
