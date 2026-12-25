//! The waiting run's side of the pool on its home: one offer session per eligible peer, opened
//! from the run's waiting lines, with its beats, deadline and backoff; the confirm test that
//! grants a peer's `ready`, and the prediction of the likely taker.

pub mod away;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use robosled_core::config::{Paths, file};
use robosled_core::engine::report::Snapshot;
use robosled_core::engine::ticket::Waiting;
use robosled_core::engine::tunables::backoff_s;
use robosled_core::needs::Where;
use robosled_core::spec::{PoolName, TicketId, WallNs};
use robosled_core::wire::names::TicketName;
use robosled_sys::event::EventLoop;
use robosled_sys::signal::SIGKILL;
use robosled_sys::spawn::{Child, Exit, Group, Search, SpawnSpec, set_nonblocking};
use serde_json::json;

use super::corner::class;
use super::offer::NO_ANSWER;
use super::order;
use super::send::{UNMADE, prepare_key, repo_id, snapshot};
use super::wire::{MarkReader, OfferRequest, POOL, PeerEvent, nonce};
use crate::cli::{RunOpts, Where as Place};
use crate::cmd::run::request::{Asked, container_program};
use crate::cmd::run::wait::{Around, Taken};
use crate::support::RealClock;
use crate::text::escaped;

/// Offers open only while the run is this far up its home's queue.
pub const OFFER_DEPTH: u32 = 8;
/// A peer that has not answered the offer by then is killed and backed off from.
pub const OFFER_DEADLINE: Duration = Duration::from_secs(15);
/// The lease beat, an empty line, once the request is out.
pub(super) const BEAT_EVERY: Duration = Duration::from_secs(5);
/// The most reads of one stream in a turn, 1 MiB in all: a peer that writes without end holds up
/// neither the run's steps, beats and signals nor its memory.
const TURN_READS: usize = 64;
/// The longest the run skips a failed peer, after doubling from `backoff_s`.
const BACKOFF_MAX: Duration = Duration::from_secs(600);
/// Why a peer did not take a run whose `--timeout` ended.
const NO_ROOM: &str = "no room within the --timeout";
/// What a line about `[pool]` starts with.
const IN_CONFIG: &str = "robosled: [pool] in config.toml";
/// What a `prepare` that has never run on the peer is taken to last there.
const PREPARE_UNKNOWN: Duration = Duration::from_secs(120);
/// Why a peer that shuntman says takes no jobs is not asked.
const SLEEPS: &str = "asleep or its pool is off, says shuntman";
/// How old what shuntman said may be when a peer is offered a run.
const ORDER_AGE: Duration = Duration::from_secs(30);
/// How long a peer that comes first in the machine order has to answer, `ConnectTimeout`, before
/// a later one that would take the run gets it.
const FIRST_ANSWER: Duration = Duration::from_secs(3);

/// Options that keep a user's `~/.ssh/config` multiplexing and forwarding out of a session.
const SSH_OPTIONS: [&str; 17] = [
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=3",
    "-o",
    "ServerAliveInterval=10",
    "-o",
    "ServerAliveCountMax=3",
    "-o",
    "ForwardAgent=no",
    "-o",
    "ClearAllForwardings=yes",
    "-o",
    "ControlMaster=no",
    "-o",
    "ControlPath=none",
];
/// The ssh that runs `robosled <sub>` on `host` (`pool-serve` for a session): the program, its
/// arguments, and an environment of exactly `HOME`, `USER`, `PATH` and `SSH_AUTH_SOCK` from
/// `remote_env`, absent ones omitted. The login shell gives the owner's `PATH`; the README's
/// install places follow as fallbacks.
pub fn ssh_command(
    host: &str,
    remote_env: &[(OsString, OsString)],
    sub: &str,
) -> (OsString, Vec<OsString>, Vec<(OsString, OsString)>) {
    let mut args: Vec<OsString> = SSH_OPTIONS.iter().map(OsString::from).collect();
    let remote = format!(
        r#"exec $SHELL -lc 'PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$HOME/.local/bin" exec robosled {sub}'"#
    );
    args.extend([host.into(), remote.into()]);
    // Adversary: an honest variable carried by ssh's `SendEnv`. Anchor: this vector, which
    // nothing a command or repository writes can reach.
    let kept = ["HOME", "USER", "PATH", "SSH_AUTH_SOCK"];
    let env = remote_env
        .iter()
        .filter(|(n, _)| kept.iter().any(|k| n == k));
    ("ssh".into(), args, env.cloned().collect())
}

/// What the confirm test weighs for one `ready`.
#[derive(Clone, Copy, Debug)]
pub struct Ask {
    /// The run's expected wait here, when known.
    pub w_here: Option<Duration>,
    /// Since the run's first arrival.
    pub waited: Duration,
    /// The label's typical run time here and on the peer, in seconds.
    pub d_here: Option<u64>,
    pub d_there: Option<u64>,
    /// What sending costs: a question and its answer once more, and a `prepare` still to run there.
    pub ship: Duration,
    /// Started by hand there.
    pub forced: bool,
}

/// The wait, in nanoseconds, past which sending is quicker: the shipping and the difference of the
/// run times, 0 when either is unknown.
fn bar(a: &Ask) -> i128 {
    let d = match (a.d_there, a.d_here) {
        (Some(there), Some(here)) => i128::from(there) - i128::from(here),
        _ => 0,
    };
    ns(a.ship) + d * 1_000_000_000
}

fn ns(d: Duration) -> i128 {
    i128::try_from(d.as_nanos()).unwrap_or(i128::MAX)
}

/// Whether a peer's `ready` takes the run: the wait here is longer than the [`bar`], the expected
/// one or, unknown or too short a forecast, what the run has waited already. A forced one always
/// does.
pub fn confirm(a: &Ask) -> bool {
    a.forced || ns(a.w_here.unwrap_or_default().max(a.waited)) > bar(a)
}

/// How much longer the run must wait for [`confirm`] to take a `ready` it declines now.
pub fn due_in(a: &Ask) -> Duration {
    let left = u64::try_from(bar(a) + 1 - ns(a.waited)).unwrap_or(u64::MAX);
    Duration::from_nanos(left)
}

/// Where the run is likely to start: the peer with the smallest expected wait (unknown ones last,
/// ties by name), or the home, `None`, when its own wait is known and smaller, or when there is
/// no peer.
pub fn predict(w_here: Option<Duration>, peers: &[(String, Option<u64>)]) -> Option<&str> {
    let best = peers.iter().min_by_key(|(n, exp)| (exp.is_none(), *exp, n));
    let (name, exp) = best?;
    let here = |w: Duration| exp.is_some_and(|e| w >= Duration::from_secs(e));
    w_here.is_none_or(here).then_some(name.as_str())
}

/// What a run's offers keep when its pool is rebuilt after a requeue.
#[derive(Default)]
pub struct Kept {
    /// Per host: skipped until, and the next skip.
    backoff: BTreeMap<String, (Instant, Duration)>,
    /// Each peer that will not take this run, and why.
    declined: BTreeMap<String, String>,
    /// Each peer staged once by this run, with the stage's commit once its child ended with 0.
    staged: BTreeMap<String, Option<String>>,
    /// How long the run was with machines it was lost with.
    away: Duration,
    /// The run's `--timeout` end, from its first pool: a requeue does not extend it.
    end: Option<Instant>,
}

impl Kept {
    /// Skips the host `name` for 60 s, doubled after each further failure up to 10 min.
    pub fn back_off(&mut self, name: &str, now: Instant) {
        let first = || Duration::from_secs(backoff_s());
        let next = self.backoff.get(name).map_or_else(first, |b| b.1);
        let skip = (now + next, (next * 2).min(BACKOFF_MAX));
        self.backoff.insert(name.to_owned(), skip);
    }

    /// Never offers this run to the host `name` again, which it was lost with after `away`: time
    /// the run did not wait, for `--timeout` and for the comparison.
    pub fn lost(&mut self, name: &str, away: Duration) {
        self.decline(name, "lost mid-run".into());
        self.away += away;
        self.end = self.end.and_then(|end| end.checked_add(away));
    }

    /// Never offers this run to the host `name` again, for the reason `why`.
    pub fn decline(&mut self, name: &str, why: String) {
        self.declined.insert(name.to_owned(), why);
    }

    /// Forgets the commit staged on the host `name`, which did not take the run: its later
    /// offers name what it has, and it is not staged again.
    pub fn unstage(&mut self, name: &str) {
        self.staged.insert(name.to_owned(), None);
    }
}

/// One offer session to a peer, from its waiting line to the end of the run's wait.
pub struct Session {
    pub(super) child: Child,
    pub(super) stdin: Option<PipeWriter>,
    out_buf: Vec<u8>,
    pub(super) stdout: Option<PipeReader>,
    pub(super) stderr: Option<PipeReader>,
    /// The request's, which marks what the peer says.
    pub(super) nonce: String,
    out: MarkReader,
    opened: Instant,
    /// Once the request is out, when the next beat is due.
    next_beat: Option<Instant>,
    answered: bool,
    pub bases: Vec<String>,
    pub prepared: bool,
    /// How long the peer took to answer the offer, ssh's login included.
    asked: Duration,
    prepare_s: Option<u64>,
    /// The peer's short name, by which the machine order knows it.
    machine: Option<String>,
    /// The peer's, once it answered.
    pub system: String,
    /// The names of the variables the request carried.
    pub env: Vec<String>,
    /// The proxy waits there: it said `queued`, with `exp_s` and its arrival there.
    queued: bool,
    pub exp_s: Option<u64>,
    arrival: Option<u64>,
    pub ready: Option<PeerEvent>,
}

/// What a session's turn ended with.
enum Turn {
    Open,
    /// It ended, or could not be written: back off.
    Failed,
    /// It is up, but has not answered the offer in time, or a check there gave no answer: back off.
    Slow(String),
    /// The peer will not take this run, for the reason given.
    Declined(String),
    /// It, or shuntman, says that it sleeps, as the text says: back off, however it answered.
    Asleep(&'static str),
}

impl Session {
    /// Writes what the pipe takes, queues a beat when one is due, reads stdout and stderr until
    /// they would wait, and applies what the peer said.
    fn turn(&mut self, now: Instant) -> Turn {
        self.flush();
        if self.out_buf.is_empty() && self.stdin.is_some() {
            let due = *self.next_beat.get_or_insert(now + BEAT_EVERY);
            if now >= due {
                self.out_buf.push(b'\n');
                self.next_beat = Some(now + BEAT_EVERY);
                self.flush();
            }
        }
        let mut said = Vec::new();
        let ended = drain(&mut self.stdout, |bytes| said.extend(self.out.feed(bytes)));
        drain(&mut self.stderr, |_| {});
        for event in said {
            match event {
                PeerEvent::Offer { missing, .. } if !missing.is_empty() => {
                    let silent = |m: &String| m.ends_with(NO_ANSWER);
                    let (silent, missing): (Vec<_>, Vec<_>) = missing.into_iter().partition(silent);
                    return match missing.is_empty() {
                        true => Turn::Slow(silent.join(", ")),
                        false => Turn::Declined(format!("missing {}", missing.join(", "))),
                    };
                }
                PeerEvent::Offer {
                    bases,
                    prepared,
                    prepare_s,
                    machine,
                    system,
                    ..
                } => {
                    (self.answered, self.bases, self.prepared) = (true, bases, prepared);
                    (self.prepare_s, self.machine) = (prepare_s, machine);
                    self.asked = now.duration_since(self.opened);
                    self.system = system;
                }
                PeerEvent::Queued { exp_s, arrival } => {
                    (self.exp_s, self.arrival, self.queued) = (exp_s, arrival, true);
                }
                ready @ PeerEvent::Ready { .. } => self.ready = Some(ready),
                PeerEvent::Withdrawn { why } if why == "asleep" => return Turn::Asleep("asleep"),
                PeerEvent::Withdrawn { why } => {
                    return Turn::Declined(match why.as_str() {
                        "timeout" => NO_ROOM.into(),
                        "system" => "another system".into(),
                        "protocol" => "another version of Robosled there".into(),
                        _ => format!("withdrawn: {why}"),
                    });
                }
            }
        }
        let late = !self.answered && now.duration_since(self.opened) >= OFFER_DEADLINE;
        match (ended, late) {
            (true, _) => Turn::Failed,
            (_, true) => Turn::Slow("no answer to the offer".into()),
            _ => Turn::Open,
        }
    }

    /// Writes the pending bytes until the pipe would wait; a pipe that fails is closed.
    fn flush(&mut self) {
        while let Some(stdin) = self.stdin.as_mut().filter(|_| !self.out_buf.is_empty()) {
            match stdin.write(&self.out_buf) {
                Ok(n) => _ = self.out_buf.drain(..n),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => (self.stdin, self.out_buf) = (None, Vec::new()),
            }
        }
    }
}

/// Reads `stream` until a read would wait, or `TURN_READS` times, handing each chunk to `each`:
/// true once it has ended, when it is closed. The loop reports what is left as readable again.
pub(super) fn drain(stream: &mut Option<PipeReader>, mut each: impl FnMut(&[u8])) -> bool {
    let mut buf = [0u8; 16 << 10];
    for _ in 0..TURN_READS {
        let Some(reader) = stream.as_mut() else {
            break;
        };
        match reader.read(&mut buf) {
            Ok(n @ 1..) => each(buf.get(..n).unwrap_or_default()),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => return false,
            Ok(_) | Err(_) => *stream = None,
        }
    }
    stream.is_none()
}

impl Drop for Session {
    /// Closes stdin, kills ssh's group and reaps it, which takes a moment at most.
    fn drop(&mut self) {
        self.stdin = None;
        end(&self.child);
    }
}

/// Kills the group of `child` and reaps it, which takes a moment at most.
pub(super) fn end(child: &Child) {
    let _ = child.signal_group(SIGKILL);
    for _ in 0..1000 {
        if !matches!(child.try_reap(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A waiting run's offers: around the run's own hooks, it opens a session to each eligible peer
/// at a waiting line within the offer depth, and serves them before each step.
pub struct Pool<'a> {
    inner: &'a mut dyn Around,
    /// Each eligible host's name and what ssh is given.
    hosts: Vec<(PoolName, PoolName)>,
    /// The request, but for its nonce, age and time left.
    offer: OfferRequest,
    end: Option<Instant>,
    env: Vec<(OsString, OsString)>,
    sessions: BTreeMap<String, Session>,
    /// Sessions opened since the loop last registered them.
    fresh: Vec<String>,
    kept: &'a mut Kept,
    /// Each running stage child: its host, and its stdout, where it names the commit it shipped.
    staging: Vec<(String, Child, PipeReader)>,
    /// Stage children started since the loop last watched them.
    fresh_stages: Vec<i32>,
    first_arrival: Option<WallNs>,
    /// The run's ticket's, or its own while it asks without one.
    id: Option<TicketId>,
    /// The run's expected wait here, from its last step.
    w_here: Option<Duration>,
    /// The label's typical run time here.
    d_here: Option<u64>,
    /// The first snapshot, made in the background once the run waits, and whether the run may leave
    /// by it: until that is known nobody is asked.
    look: Option<JoinHandle<Result<(), String>>>,
    leaves: Option<Result<(), String>>,
    /// A variable the command needs that does not travel, as the reason says.
    bound: Option<String>,
    corner: PathBuf,
    /// Each host whose `ready` came too early, and when the run is offered to it again.
    again: BTreeMap<String, Instant>,
    /// What shuntman said, and when.
    order: Option<(Instant, order::Said)>,
    /// The short name each host's address last answered with, kept in `pool/machines`: a machine that
    /// sleeps must not be woken to ask for it.
    names: BTreeMap<String, String>,
    /// The label's.
    env_files: Option<Vec<String>>,
}

impl<'a> Pool<'a> {
    /// `None` when the run may not offer: no `[pool]` or an invalid one, not opted in (`where`
    /// or `--where auto`), `--where local`, `--no-wait`, `--from`, a container program, less
    /// than 1 s of `--timeout`, not sendable. The caller does not build one for a restart.
    pub fn new(
        inner: &'a mut dyn Around,
        opts: &RunOpts,
        asked: &Asked,
        (paths, kept): (&Paths, &'a mut Kept),
    ) -> Option<Pool<'a>> {
        let program = opts.argv.first()?.as_encoded_bytes();
        let short = opts.timeout.is_some_and(|t| t < Duration::from_secs(1));
        let here = opts.no_wait || opts.from.is_some() || short || container_program(program);
        // Opt-in is a default, not a control: its anchor is the user's configuration directory,
        // which a clone cannot write; an agent with a shell can ssh by itself.
        let where_ = match opts.place {
            Place::Auto => &Where::Anywhere,
            Place::Local => &Where::Never,
            Place::Default => &asked.entry.where_,
        };
        if here || *where_ == Where::Never {
            return None;
        }
        let pool = match file::pool(paths) {
            Ok(pool) => pool?,
            Err(e) => return say(&format!("{IN_CONFIG}: {e}; this run stays here")),
        };
        let mut hosts = pool.hosts;
        if let Where::Hosts(named) = where_ {
            hosts.retain(|(n, _)| named.contains(n));
            for n in named.iter().filter(|n| !hosts.iter().any(|(k, _)| k == *n)) {
                let n = n.as_str();
                say::<()>(&format!("{IN_CONFIG}: no host {n}; ignoring it"));
            }
        }
        let env_files = asked.entry.env_files.clone();
        let sends = env_files.as_ref().is_some_and(|files| !files.is_empty());
        if hosts.is_empty() {
            return None;
        }
        // Adversary: a label that may go anywhere, its secret readable by whoever else works on that
        // machine. Anchor: the configuration directory, which no repository writes.
        let gets = |n: &PoolName| !sends || pool.env_files_to.contains(n);
        let nobody = !hosts.iter().any(|(n, _)| gets(n));
        if !nobody {
            for (n, _) in hosts.iter().filter(|(n, _)| !gets(n)) {
                kept.decline(n.as_str(), "may not get .env files (env_files_to)".into());
            }
            hosts.retain(|(n, _)| gets(n));
        }
        let dir = std::env::current_dir().ok()?;
        let (repo, subdir) = match repo_id(&dir) {
            Ok(id) => id,
            Err(e) => return say(&format!("robosled: this run stays here: {}", e.0)),
        };
        let entry = &asked.entry;
        let bound = opts.needs_env.iter().find(|n| !entry.env.contains(n));
        let bound = bound.map(|n| format!("{n} does not travel (env in needs.toml)"));
        // With this, or the above, nobody is asked.
        let nobody = nobody.then(|| "no machine may get its .env files (env_files_to)".into());
        let bound = bound.or(nobody);
        // One that is not UTF-8 cannot travel, as an argv that is not.
        let env = entry.env.iter().map(|n| match std::env::var_os(n) {
            Some(value) => Some((n.clone(), Some(value.into_string().ok()?))),
            None => Some((n.clone(), None)),
        });
        let env: BTreeMap<_, _> = env.collect::<Option<_>>()?;
        let argv = opts.argv.iter().map(|a| a.to_str().map(str::to_owned));
        let restart = opts.restart == Some(true);
        let offer = OfferRequest {
            pool: POOL,
            nonce: String::new(),
            caller: pool.name.as_str().to_owned(),
            repo,
            label: String::from_utf8(asked.request.label.as_bytes().to_vec()).ok()?,
            argv: argv.collect::<Option<_>>()?,
            subdir,
            restart: String::from(if restart { "yes" } else { "no" }),
            mem_mib: opts.mem.map(|m| m.0),
            timeout_s: None,
            age_ms: 0,
            needs: entry.needs.clone(),
            env_files: sends,
            system: (!entry.any_system).then(|| std::env::consts::OS.to_owned()),
            prepare: asked.entry.prepare.clone(),
            key: (asked.entry.prepare.as_deref().map(|p| class(Some(p))))
                .and_then(|class| prepare_key(&dir, &class, (&entry.prepare_key, &env)).ok()),
            env,
            stage: false,
            ahead_of: None,
        };
        let end = || opts.timeout.and_then(|t| Instant::now().checked_add(t));
        kept.end = kept.end.or_else(end);
        Some(Pool {
            inner,
            hosts,
            offer,
            end: kept.end,
            env: std::env::vars_os().collect(),
            sessions: BTreeMap::new(),
            fresh: Vec::new(),
            kept,
            staging: Vec::new(),
            fresh_stages: Vec::new(),
            first_arrival: None,
            id: None,
            w_here: None,
            d_here: Some(asked.request.typical_s).filter(|&s| s > 0),
            again: BTreeMap::new(),
            look: None,
            leaves: None,
            bound,
            corner: paths.state_dir.join("pool"),
            order: None,
            names: (std::fs::read(paths.state_dir.join("pool/machines")).ok())
                .and_then(|names| serde_json::from_slice(&names).ok())
                .unwrap_or_default(),
            env_files,
        })
    }

    /// Whether the run may leave, and why not: a variable that does not travel, or what a look at
    /// the tree finds. It begins with the first call and is `None` until it has ended: the caller
    /// goes on meanwhile, so `--timeout` and signals end the run as ever.
    fn may_leave(&mut self) -> Option<&Result<(), String>> {
        if self.leaves.is_none() {
            let (corner, bound, files) = (&self.corner, &self.bound, &self.env_files);
            let look = self.look.get_or_insert_with(|| {
                let (corner, bound, files) = (corner.clone(), bound.clone(), files.clone());
                std::thread::spawn(move || {
                    bound.map_or(Ok(()), Err)?;
                    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
                    snapshot(&dir, &corner, files.as_deref()).map(drop)
                })
            });
            if !look.is_finished() {
                return None;
            }
            let ended = self.look.take().map(JoinHandle::join);
            let ended = ended.and_then(Result::ok);
            self.leaves = Some(ended.unwrap_or_else(|| Err(UNMADE.into())));
        }
        self.leaves.as_ref()
    }

    /// [`Pool::may_leave`] for a run that waits here too, asked first at a waiting line and not
    /// `again`, between two; why not is said once.
    fn goes(&mut self, again: bool) -> bool {
        let known = self.leaves.is_some();
        if again && !known {
            return false;
        }
        match self.may_leave() {
            Some(Err(why)) if !known => {
                say::<()>(&format!("robosled: this run stays here: {why}"));
                false
            }
            leaves => matches!(leaves, Some(Ok(()))),
        }
    }

    /// Opens a session to each host without one that has not declined and is not backed off;
    /// with `again`, only to a host whose early `ready` the confirm test would now pass. Returns those
    /// whose ssh did not start, backed off from, and those that sleep.
    fn offer(&mut self, now: Instant, again: bool) -> Vec<(String, Turn)> {
        if !self.goes(again) {
            return Vec::new();
        }
        let mut unstarted = Vec::new();
        self.ask_order(now);
        for (name, host) in self.hosts.clone() {
            let name = name.as_str().to_owned();
            let backed_off = self.kept.backoff.get(&name).is_some_and(|b| now < b.0);
            let declined = self.kept.declined.contains_key(&name);
            let due = self.again.get(&name).is_some_and(|&at| now >= at);
            if self.sessions.contains_key(&name) || declined || backed_off || (again && !due) {
                continue;
            }
            if self.sleeps(host.as_str()) {
                unstarted.push((name, Turn::Asleep(SLEEPS)));
                continue;
            }
            self.again.remove(&name);
            match self.open(host.as_str(), now) {
                Ok(s) => {
                    self.sessions.insert(name.clone(), s);
                    self.fresh.push(name);
                }
                Err(_) => {
                    self.kept.back_off(&name, now);
                    unstarted.push((name, Turn::Slow("ssh did not start here".into())));
                }
            }
        }
        unstarted
    }

    /// Starts ssh to `host` with the request queued, its age counted from the first arrival.
    fn open(&self, host: &str, now: Instant) -> io::Result<Session> {
        let (program, args, env) = ssh_command(host, &self.env, "pool-serve");
        let ((in_r, in_w), (out_r, out_w), (err_r, err_w)) =
            (io::pipe()?, io::pipe()?, io::pipe()?);
        // One thread serves every session between the wait's steps: no session may block it.
        for end in [in_w.as_fd(), out_r.as_fd(), err_r.as_fd()] {
            set_nonblocking(end, true)?;
        }
        let child = Child::spawn(&SpawnSpec {
            program: &program,
            args: &args,
            env: &env,
            pass: &[(0, in_r.as_fd()), (1, out_w.as_fd()), (2, err_w.as_fd())],
            group: Group::Own,
            close_others: true,
            search: Search::NoRelativeEntries,
        });
        let child = child.map_err(|_| io::Error::from(ErrorKind::NotFound))?;
        let request = self.request(now);
        let mut out_buf = serde_json::to_vec(&request).map_err(io::Error::other)?;
        out_buf.push(b'\n');
        Ok(Session {
            child,
            stdin: Some(in_w),
            out_buf,
            stdout: Some(out_r),
            stderr: Some(err_r),
            out: MarkReader::new(&request.nonce),
            nonce: request.nonce,
            opened: now,
            next_beat: None,
            answered: false,
            bases: Vec::new(),
            prepared: false,
            asked: Duration::ZERO,
            prepare_s: None,
            machine: None,
            system: String::new(),
            env: request.env.into_keys().collect(),
            queued: false,
            exp_s: None,
            arrival: None,
            ready: None,
        })
    }

    /// The request with a new nonce, its age counted from the first arrival and the time left.
    fn request(&self, now: Instant) -> OfferRequest {
        let wall = RealClock.now().wall.0;
        let age = wall.saturating_sub(self.first_arrival.map_or(wall, |a| a.0));
        OfferRequest {
            nonce: nonce(),
            age_ms: u64::try_from(age / 1_000_000).unwrap_or(0),
            timeout_s: self
                .end
                .map(|end| end.saturating_duration_since(now).as_secs().max(1)),
            ..self.offer.clone()
        }
    }

    /// Each session's turn: those that failed, were declined or fell asleep are taken out and returned.
    fn turns(&mut self, now: Instant) -> Vec<(String, Session, Turn)> {
        let mut done = Vec::new();
        let known = self.names.clone();
        for (name, s) in &mut self.sessions {
            match s.turn(now) {
                Turn::Open if s.answered => _ = self.kept.backoff.remove(name),
                Turn::Open => {}
                turn => done.push((name.clone(), turn)),
            }
        }
        for (name, host) in &self.hosts {
            let s = self.sessions.get(name.as_str());
            if let Some(machine) = s.and_then(|s| s.machine.clone()) {
                self.names.insert(host.as_str().to_owned(), machine);
                if self.sleeps(host.as_str()) {
                    done.push((name.as_str().to_owned(), Turn::Asleep(SLEEPS)));
                }
            }
        }
        if self.names != known {
            // Cut short, or lost to another run's, it is learned again.
            let _ = std::fs::create_dir_all(&self.corner);
            let names = serde_json::to_vec(&self.names).unwrap_or_default();
            let _ = std::fs::write(self.corner.join("machines"), names);
        }
        let done = done.into_iter();
        done.filter_map(|(name, turn)| self.sessions.remove(&name).map(|s| (name, s, turn)))
            .collect()
    }

    /// Each session's turn: one that failed is backed off from; one declined is never offered again
    /// by this run, its reason said once.
    fn serve(&mut self, now: Instant) {
        for (name, _, turn) in self.turns(now) {
            if let Turn::Declined(why) = turn {
                // Peer to home, a caller bug there and no adversary: its text is escaped.
                say::<()>(&format!("robosled: waiting here; {name}: {why}"));
                self.kept.decline(&name, why);
            } else {
                self.kept.back_off(&name, now);
            }
        }
    }

    /// The predicted taker, when its offer said the run is not `prepared` there and this run has not
    /// staged it: once per peer per run. The peers it is chosen from said `queued`, or a `ready` that
    /// [`confirm`] declines for now, a wait of 0 there. The latter only while the wait here is
    /// unknown: a known one that is too short to send ends before a `prepare` there would. A `ready`
    /// that passes is not staged: the run goes there and `go` prepares.
    pub fn stage_due(&mut self) -> Option<&str> {
        let peers: Vec<_> = (self.sessions.iter())
            .filter_map(|(n, s)| match &s.ready {
                Some(_) => self
                    .ask(s)
                    .filter(|a| a.w_here.is_none() && !confirm(a))
                    .map(|_| (n.clone(), Some(0))),
                None => s.queued.then(|| (n.clone(), s.exp_s)),
            })
            .collect();
        let (host, s) = self.sessions.get_key_value(predict(self.w_here, &peers)?)?;
        // One that is given `.env` files prepares in a workspace of its own.
        if s.prepared || self.offer.env_files || self.kept.staged.contains_key(host) {
            return None;
        }
        self.kept.staged.insert(host.clone(), None);
        Some(host)
    }

    /// Asks shuntman for the machine order and who sleeps, at most every `ORDER_AGE`.
    fn ask_order(&mut self, now: Instant) {
        let old = |(at, _): &(Instant, _)| now.duration_since(*at) >= ORDER_AGE;
        if self.order.as_ref().is_none_or(old) {
            self.order = Some((now, order::ask(&self.env)));
        }
    }

    /// Whether shuntman says that the machine behind the address `host` takes no jobs; not when it
    /// does not name it, or the machine has never said its name.
    fn sleeps(&self, host: &str) -> bool {
        let said = self.order.as_ref().zip(self.names.get(host));
        said.is_some_and(|((_, said), name)| said.away.contains(name))
    }

    /// The place of `s` in the machine order; one not listed, or not known yet, comes last.
    fn place(&self, s: &Session) -> usize {
        let order = self.order.as_ref().map_or(&[][..], |(_, said)| &said.order);
        let at = order.iter().position(|m| Some(m) == s.machine.as_ref());
        at.unwrap_or(order.len())
    }

    /// What the confirm test weighs for the `ready` of `s`, once the run has an arrival here.
    fn ask(&self, s: &Session) -> Option<Ask> {
        let Some(PeerEvent::Ready {
            d_s,
            prepared,
            forced,
        }) = s.ready
        else {
            return None;
        };
        let waited = RealClock.now().wall.0.saturating_sub(self.first_arrival?.0);
        let prepare = match self.offer.prepare.is_some() && !prepared {
            true => s.prepare_s.map_or(PREPARE_UNKNOWN, Duration::from_secs),
            false => Duration::ZERO,
        };
        Some(Ask {
            w_here: self.w_here,
            waited: Duration::from_nanos(u64::try_from(waited).unwrap_or(0))
                .saturating_sub(self.kept.away),
            d_here: self.d_here,
            d_there: d_s,
            ship: s.asked.saturating_add(prepare),
            forced,
        })
    }

    /// Starts `robosled pool-stage` for the peer `name` in the run's directory: on its stdin the
    /// line `{host, request, bases}`, on its stdout the commit it shipped; its stderr goes nowhere,
    /// since `go` names the files a snapshot leaves here.
    fn stage(&mut self, name: &str, now: Instant) -> io::Result<()> {
        let host = self.hosts.iter().find(|(n, _)| n.as_str() == name);
        let host = host.ok_or(ErrorKind::NotFound)?.1.as_str();
        let session = self.sessions.get(name);
        let bases = session.map(|s| s.bases.clone()).unwrap_or_default();
        let ahead_of = session.and_then(|s| s.arrival);
        let request = OfferRequest {
            ahead_of,
            ..self.request(now)
        };
        let line =
            json!({"host": host, "request": request, "bases": bases, "env_files": self.env_files});
        let mut line = serde_json::to_vec(&line)?;
        line.push(b'\n');
        let ((in_r, in_w), (out_r, out_w)) = (io::pipe()?, io::pipe()?);
        set_nonblocking(out_r.as_fd(), true)?;
        let (null, exe) = (File::create("/dev/null")?, std::env::current_exe()?);
        let child = Child::spawn(&SpawnSpec {
            program: exe.as_os_str(),
            args: &["pool-stage".into()],
            env: &self.env,
            pass: &[(0, in_r.as_fd()), (1, out_w.as_fd()), (2, null.as_fd())],
            group: Group::Own,
            close_others: true,
            search: Search::NoRelativeEntries,
        });
        let child = child.map_err(|_| io::Error::from(ErrorKind::NotFound))?;
        // Written whole once the child runs, which reads this line first: a long `prepare` makes it
        // more than a pipe holds. Without the read end here, a child gone gives EPIPE, not a wait.
        drop(in_r);
        let _ = (&in_w).write_all(&line);
        self.fresh_stages.push(child.pid());
        self.staging.push((name.to_owned(), child, out_r));
        Ok(())
    }

    /// Records the commit of each stage child that ended with 0; one that failed adds nothing.
    fn reap_stages(&mut self) {
        let staged = &mut self.kept.staged;
        self.staging.retain_mut(|(name, child, out)| {
            let done = child.try_reap();
            if let Ok(Some((Exit::Code(0), _))) = done {
                let mut commit = [0u8; 65];
                let n = out.read(&mut commit).unwrap_or(0);
                let commit = String::from_utf8_lossy(&commit[..n]);
                staged.insert(name.clone(), Some(commit.trim_end().to_owned()));
            }
            matches!(done, Ok(None))
        });
    }
}

impl Around for Pool<'_> {
    fn enqueued(&mut self, name: &TicketName) {
        self.inner.enqueued(name);
        // A ticket's order key is its arrival.
        let arrival = i64::try_from(name.id.order_key).unwrap_or(i64::MAX);
        self.first_arrival.get_or_insert(WallNs(arrival));
        self.id = Some(name.id);
    }

    /// `wait` drops `Readable` events, which only wake it, so every session is served here.
    fn before_step(&mut self) {
        self.inner.before_step();
        self.serve(Instant::now());
    }

    /// After a step that left the run waiting, a peer whose early `ready` is now due is offered the
    /// run again, a stage child that ended is recorded, and the predicted peer is staged when it is
    /// due.
    fn stepped(&mut self, w: Option<&Waiting>) {
        self.inner.stepped(w);
        if let Some(w) = w {
            self.w_here = w.expected;
            if w.position <= OFFER_DEPTH {
                // The first offers wait for the look at the tree, not for the next line.
                let again = self.look.is_none();
                self.offer(Instant::now(), again);
            }
            self.reap_stages();
            if let Some(name) = self.stage_due().map(str::to_owned) {
                let _ = self.stage(&name, Instant::now());
            }
        }
    }

    /// Each `ready` that fails the confirm test closes its session (the peer releases), and the peer
    /// is offered the run again once the test would pass, or at a later line. Those that pass it are
    /// equally good, and the first in the machine order takes the run, once those before it have
    /// answered or had `FIRST_ANSWER`; its session leaves the pool with the run. Exactly one taker:
    /// adversary, races; anchor, this single-threaded wait, which returns the one taken run, withdraws
    /// its ticket before `go` is written, and drops every other session with the pool.
    fn taken(&mut self) -> Option<Taken> {
        let (first_arrival, id) = (self.first_arrival?, self.id?);
        let now = Instant::now();
        let asks = self.sessions.iter().map(|(n, s)| (n.clone(), self.ask(s)));
        let asks: Vec<_> = asks.filter_map(|(n, a)| Some((n, a?))).collect();
        let mut best: Option<((bool, usize), String, Ask)> = None;
        for (host, ask) in asks {
            if confirm(&ask) {
                // Started by hand there, it goes there.
                let place = (!ask.forced, self.place(self.sessions.get(&host)?));
                // Hosts come by name, so an equal place keeps the first by name.
                if best.as_ref().is_none_or(|(p, ..)| place < *p) {
                    best = Some((place, host, ask));
                }
                continue;
            }
            self.sessions.remove(&host);
            self.inner.declined(&host, &ask);
            // A peer may name a run time past what the clock holds: the next line offers again.
            if let Some(at) = now.checked_add(due_in(&ask)) {
                self.again.insert(host, at);
            }
        }
        let ((_, place), host, ask) = best?;
        let first = |s: &Session| match s.answered {
            true => s.ready.is_none() && !s.queued && self.place(s) < place,
            false => place > 0,
        };
        let early = |s: &Session| now.duration_since(s.opened) < FIRST_ANSWER;
        if !ask.forced && self.sessions.values().any(|s| early(s) && first(s)) {
            return None;
        }
        let session = self.sessions.remove(&host)?;
        // The commit a stage shipped there, once its child ended with 0.
        let staged = self.kept.staged.get(&host).cloned().flatten();
        Some(Taken {
            id,
            host,
            session,
            first_arrival,
            staged,
            env_files: self.env_files.clone(),
            ask,
        })
    }

    fn line(&mut self, w: &Waiting, snap: Option<&Snapshot>) {
        self.inner.line(w, snap);
        if w.position <= OFFER_DEPTH {
            self.offer(Instant::now(), false);
        }
    }

    fn register(&mut self, events: &mut EventLoop) {
        self.inner.register(events);
        for pid in self.fresh_stages.drain(..) {
            // Its end wakes the wait, which records it.
            let _ = events.watch_child(pid);
        }
        for name in self.fresh.drain(..) {
            let Some(s) = self.sessions.get(&name) else {
                continue;
            };
            for reader in [&s.stdout, &s.stderr].into_iter().flatten() {
                // Its events only wake the wait, whatever their token.
                let _ = events.watch_read(reader.as_fd(), 0);
            }
        }
    }
}

/// Says `line` on stderr, escaped, for a run that has no other way to say it; nothing to return.
fn say<T>(line: &str) -> Option<T> {
    let line = escaped(line.as_bytes());
    let _ = writeln!(io::stderr(), "{line}");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream that always has more is left after `TURN_READS` reads, still open, so the wait steps
    /// on. Mutations: read until a read would wait; say at the bound that the stream has ended.
    #[test]
    fn endless_stream_is_left_open() {
        let zero = std::fs::File::open("/dev/zero").unwrap();
        let mut stream = Some(PipeReader::from(std::os::fd::OwnedFd::from(zero)));
        let mut reads = 0;
        let ended = drain(&mut stream, |_| {
            reads += 1;
            assert!(reads <= TURN_READS);
        });
        assert_eq!((ended, reads, stream.is_some()), (false, TURN_READS, true));
    }

    /// The confirm test's rows, `d` = `d_there − d_here`, unknown on either side 0: the expected wait
    /// or the time waited, whichever is longer, against the shipping and `d`; and `due_in` says when
    /// a declined one passes, and not 1 ns before. Mutations: a floor under the wait (the 3 s row
    /// declines); the forecast alone (the row waited past a short one declines); the time waited
    /// alone (the long forecast declines); `d` left out (the slower peer is granted); a bar clamped
    /// at 0 (a peer 100 s faster declines).
    #[test]
    fn confirm_table() {
        // W_here, waited, d_here, d_there, ship: whether it grants.
        let rows = [
            ((None, 3, None, None, 2), true),
            ((None, 2, None, None, 2), false),
            ((Some(300), 0, None, None, 2), true),
            ((Some(2), 0, None, None, 2), false),
            ((Some(1), 3, None, None, 2), true),
            ((Some(100), 0, Some(10), Some(120), 2), false),
            ((Some(113), 0, Some(10), Some(120), 2), true),
            ((Some(100), 0, None, Some(500), 2), true),
            ((Some(100), 0, Some(10), Some(10), 120), false),
            ((Some(0), 0, Some(300), Some(200), 2), true),
        ];
        for (i, ((w, waited, d_here, d_there, ship), want)) in rows.into_iter().enumerate() {
            let a = Ask {
                w_here: w.map(Duration::from_secs),
                waited: Duration::from_secs(waited),
                d_here,
                d_there,
                ship: Duration::from_secs(ship),
                forced: false,
            };
            assert_eq!(confirm(&a), want, "row {i}");
            assert!(confirm(&Ask { forced: true, ..a }), "row {i} forced");
            if !want {
                let at = a.waited + due_in(&a);
                let before = at - Duration::from_nanos(1);
                assert!(confirm(&Ask { waited: at, ..a }), "row {i} when due");
                assert!(
                    !confirm(&Ask {
                        waited: before,
                        ..a
                    }),
                    "row {i} before"
                );
            }
        }
    }

    /// The likely taker: the peer with the smallest expected wait, unknown ones last, ties by
    /// name; the home when its own wait is known and smaller.
    #[test]
    fn predict_table() {
        let peers =
            |p: &[(&str, Option<u64>)]| p.iter().map(|(n, e)| (n.to_string(), *e)).collect();
        let three: Vec<_> = peers(&[("down", Some(40)), ("alpha", None), ("beta", Some(40))]);
        let unknown: Vec<_> = peers(&[("beta", None), ("alpha", None)]);
        let s = |n| Some(Duration::from_secs(n));
        assert_eq!(predict(None, &three), Some("beta"));
        assert_eq!(predict(s(40), &three), Some("beta"));
        assert_eq!(predict(s(39), &three), None);
        assert_eq!(predict(None, &unknown), Some("alpha"));
        assert_eq!(predict(s(9999), &unknown), None);
        assert_eq!(predict(None, &[]), None);
    }
}
