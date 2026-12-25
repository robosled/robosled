//! A peer's corner of the state directory: the repositories sent to it, their workspaces, and the
//! run directories of its sessions, all under `<state>/pool/`.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use robosled_sys::fs::{Dir, Kind, OpenHow, try_lock_exclusive};
use robosled_sys::spawn::{Input, Output};

use super::send::unlinked;
use super::wire::{Changed, nonce, valid_id};
use crate::support;

/// The most changed files a run names.
pub const NAMED: usize = 20;
const DAY: u64 = 86_400;
/// The lock in a run directory.
const LOCK: &str = ".lock";
/// A run directory without a lock is left alone this long: its session may be making it.
const REMADE: Duration = Duration::from_secs(60);
/// Unused this long, a workspace is removed; a repository, with its workspaces, after `REPO_AGE`.
const WORKSPACE_AGE: Duration = Duration::from_secs(7 * DAY);
const REPO_AGE: Duration = Duration::from_secs(30 * DAY);
/// A temporary pack this old is an `index-pack` a lost session killed.
const STALE_PACK: Duration = Duration::from_secs(3600);
const MAX_PACKS: usize = 50;
/// What is said of a [`foreign`] part.
pub const FOREIGN: &str = "is not a directory of its own";
/// The parts of the corner, directories of its own each: the repositories and the workspaces sent
/// to it, its sessions, and on the machine that sends, what it packs and what is away.
const PARTS: [&str; 6] = ["", "/repos", "/ws", "/run", "/out", "/away"];
/// Before each `git` step in a workspace: nothing of a hook or a monitor, which can come from the
/// tree, and an index in one file, which is copied. All else is the user's own configuration.
const PLAIN: [&str; 6] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.splitIndex=false",
];
/// How long one git step may take.
const GIT_DEADLINE: Duration = Duration::from_secs(600);

pub struct Corner {
    dir: PathBuf,
}

/// What a session would like its workspace to have already: the `prepare` stamp's key and the
/// tree of the snapshot it runs.
#[derive(Default)]
pub struct Want<'a> {
    pub key: Option<&'a str>,
    pub tree: Option<&'a str>,
}

/// A repository's bare store, its lock held shared while it is used.
pub struct Store {
    pub git_dir: PathBuf,
    lock: File,
}

/// A workspace of a class, its lock held: the work tree, the run's `TMPDIR` beside it (so that
/// a check listing the tree's untracked files sees the tree the home had), and the stamp. The tree is
/// the command's, its `.git` included, which may lead anywhere after a run: `git` is Robosled's own
/// directory for it, beside it, and no step of Robosled's reads the other.
pub struct Workspace {
    pub tree: PathBuf,
    git: PathBuf,
    pub tmp: PathBuf,
    pub stamp: PathBuf,
    lock: File,
}

/// A session's own directory, its lock held for its life; dropping it removes the directory. It is
/// read and removed through `own`, opened before any command could put something else at `path`.
pub struct RunDir {
    pub path: PathBuf,
    own: Dir,
    runs: Dir,
    _lock: File,
}

/// The part of `corner`, the state directory's `pool/`, that is there and is no directory of its own,
/// as `pool/ws`: a link in the place of one, which a command may have left, leads elsewhere. Then no
/// run is taken or sent, and nothing is removed. What a command puts there while this looks, or
/// after, it could as well do to that place itself.
pub fn foreign(corner: &Path) -> Option<String> {
    let state = corner.parent()?;
    let kind = |part: &String| fs::symlink_metadata(state.join(part)).ok();
    let mut parts = PARTS.iter().map(|part| format!("pool{part}"));
    let other = parts.find(|part| kind(part).is_some_and(|m| !m.is_dir()));
    other.or_else(|| {
        let under = |part: &str| names(&state.join(part)).unwrap_or_default().into_iter();
        let ws = under("pool/ws").map(|n| format!("pool/ws/{n}"));
        let mut all = ws.chain(under("pool/repos").map(|n| format!("pool/repos/{n}")));
        all.find(|part| kind(part).is_some_and(|m| m.is_symlink()))
    })
}

impl Corner {
    pub fn new(state_dir: &Path) -> Corner {
        Corner {
            dir: state_dir.join("pool"),
        }
    }

    /// [`foreign`], of this corner.
    pub fn foreign(&self) -> Option<String> {
        foreign(&self.dir)
    }

    fn repos(&self) -> PathBuf {
        self.dir.join("repos")
    }

    /// The bare store of `repo`, made on first use, its lock held shared and its mtime touched;
    /// a temporary pack older than an hour is removed.
    pub fn store(&self, repo: &str) -> io::Result<Store> {
        fs::create_dir_all(self.repos())?;
        let lock = open_lock(&self.repos().join(format!("{repo}.lock")))?;
        lock.lock_shared()?;
        lock.set_modified(SystemTime::now())?;
        let git_dir = self.repos().join(format!("{repo}.git"));
        if !git_dir.join("HEAD").exists() {
            // Nothing may prune a snapshot that a workspace still has checked out.
            git(("--git-dir", &git_dir), &["init", "-q", "--bare"])?;
            git(("--git-dir", &git_dir), &["config", "gc.auto", "0"])?;
        }
        let packs = git_dir.join("objects/pack");
        for name in names(&packs)? {
            let tmp = name.starts_with("tmp_pack_") || name.starts_with("tmp_idx_");
            if tmp && older(&packs.join(&name), SystemTime::now(), STALE_PACK) {
                gone(fs::remove_file(packs.join(&name)))?;
            }
        }
        Ok(Store { git_dir, lock })
    }

    /// The lowest free workspace of `class` preferring, in order: one stamped with `want.key` at
    /// the tree `want.tree`; one stamped with the key; any; else a new one. It touches the
    /// mtimes of its lock and of the store's, and empties `.tmp/`, where the last run's files are.
    pub fn take(&self, repo: &str, class: &str, want: Want<'_>) -> io::Result<Workspace> {
        let dir = self.dir.join("ws").join(repo);
        fs::create_dir_all(&dir)?;
        let numbers = numbers(&dir, class)?;
        let free = numbers.iter().map(|&n| Workspace::lock(&dir, class, n));
        let free: Vec<Workspace> = free
            .filter_map(Result::transpose)
            .collect::<io::Result<_>>()?;
        let ws = match free.into_iter().min_by_key(|ws| ws.rank(&want)) {
            Some(ws) => ws,
            None => (1..)
                .filter(|n| !numbers.contains(n))
                .find_map(|n| Workspace::lock(&dir, class, n).transpose())
                .unwrap_or_else(|| Err(io::ErrorKind::StorageFull.into()))?,
        };
        let now = SystemTime::now();
        ws.lock.set_modified(now)?;
        let store = self.repos().join(format!("{repo}.lock"));
        if let Ok(store) = File::options().append(true).open(store) {
            store.set_modified(now)?;
        }
        away(&ws.tmp)?;
        fs::create_dir(&ws.tmp)?;
        Ok(ws)
    }

    /// Whether a free workspace of `class` is stamped with `key`. It makes nothing, and lets go
    /// of each lock it tries at once.
    pub fn prepared(&self, repo: &str, class: &str, key: &str) -> bool {
        let dir = self.dir.join("ws").join(repo);
        let numbers = numbers(&dir, class).unwrap_or_default();
        numbers.into_iter().any(|n| {
            let ws = Workspace::lock(&dir, class, n);
            matches!(ws, Ok(Some(ws)) if ws.stamp_key().as_deref() == Some(key))
        })
    }

    /// The longest that `prepare` took of those that stamped the workspaces of `class`, in seconds;
    /// `None` when none says.
    pub fn prepare_s(&self, repo: &str, class: &str) -> Option<u64> {
        let dir = self.dir.join("ws").join(repo);
        let numbers = numbers(&dir, class).unwrap_or_default().into_iter();
        let took = |n| {
            let stamp = fs::read_to_string(dir.join(format!("{class}-{n}.stamp"))).ok()?;
            stamp.split_whitespace().nth(1)?.parse().ok()
        };
        numbers.filter_map(took).max()
    }

    /// The tips of `refs/robosled/last/*` in the store of `repo`, none when there is no store;
    /// it makes nothing.
    pub fn bases(&self, repo: &str) -> io::Result<Vec<String>> {
        let git_dir = self.repos().join(format!("{repo}.git"));
        if !git_dir.join("HEAD").exists() {
            return Ok(Vec::new());
        }
        let each = [
            "for-each-ref",
            "--format=%(objectname)",
            "refs/robosled/last/",
        ];
        let out = git(("--git-dir", &git_dir), &each)?;
        let mut tips: Vec<String> = String::from_utf8_lossy(&out)
            .lines()
            .map(String::from)
            .collect();
        tips.sort_unstable();
        tips.dedup();
        Ok(tips)
    }

    /// Removes, each lock taken without waiting and each age read under it: a repository (store
    /// and workspaces) whose store lock is older than 30 days, a workspace whose lock is older
    /// than 7, and every run directory whose lock is free. Run at each session start. An entry
    /// that cannot be removed is named on stderr, and the rest are still evicted. With a [`foreign`]
    /// part nothing is.
    pub fn evict(&self, now: SystemTime) -> io::Result<()> {
        if let Some(part) = self.foreign() {
            return Err(io::Error::other(format!("{part} {FOREIGN}")));
        }
        // Adversary: disk growth. Anchor: the peer's own lock files and clock.
        let (ws, runs) = (self.dir.join("ws"), self.dir.join("run"));
        let (repos, dirs) = (names(&self.repos())?, names(&ws)?);
        for repo in repos.iter().filter_map(|n| n.strip_suffix(".lock")) {
            let lock = self.repos().join(format!("{repo}.lock"));
            each(&lock, || {
                let Some(_store) = try_lock(&lock)? else {
                    return Ok(());
                };
                let locks = names(&ws.join(repo))?
                    .into_iter()
                    .filter(|n| n.ends_with(".lock"));
                let locks = locks.map(|n| try_lock(&ws.join(repo).join(n)));
                let Some(_workspaces) = locks.collect::<io::Result<Option<Vec<File>>>>()? else {
                    return Ok(());
                };
                if older(&lock, now, REPO_AGE) {
                    gone(fs::remove_dir_all(ws.join(repo)))?;
                    gone(fs::remove_dir_all(self.repos().join(format!("{repo}.git"))))?;
                    fs::remove_file(&lock)?;
                }
                Ok(())
            });
        }
        for dir in dirs.iter().map(|repo| ws.join(repo)) {
            let bases = names(&dir)
                .inspect_err(|e| said(&dir, e))
                .unwrap_or_default();
            for base in bases.iter().filter_map(|n| n.strip_suffix(".lock")) {
                let at = |ext: &str| dir.join(format!("{base}{ext}"));
                each(&at(""), || {
                    let Some(_ws) = try_lock(&at(".lock"))? else {
                        return Ok(());
                    };
                    if older(&at(".lock"), now, WORKSPACE_AGE) {
                        gone(fs::remove_dir_all(at("")))?;
                        gone(fs::remove_dir_all(at(".git")))?;
                        gone(fs::remove_dir_all(at(".tmp")))?;
                        gone(fs::remove_file(at(".stamp")))?;
                        fs::remove_file(at(".lock"))?;
                    }
                    Ok(())
                });
            }
        }
        let at = match self.runs() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            at => at?,
        };
        for id in at.names(usize::MAX)? {
            each(&runs.join(&id), || gone(sweep(&at, &id, now)));
        }
        Ok(())
    }

    /// `run/`; a link in its place, or in that of `pool/`, is an error.
    fn runs(&self) -> io::Result<Dir> {
        Dir::open(&self.dir)?.subdir(OsStr::new("run"))
    }

    /// A run directory of its own, `run/<id>/` under a fresh random id, made exclusively (one
    /// that exists is an error), its `.lock` held until it is dropped.
    pub fn run_dir(&self) -> io::Result<RunDir> {
        // Made empty under a fresh id, so that no session can read another's `verdict`.
        fs::create_dir_all(self.dir.join("run"))?;
        let runs = self.runs()?;
        loop {
            let id = nonce();
            runs.mkdir(OsStr::new(&id), 0o777)?;
            let own = runs.subdir(OsStr::new(&id))?;
            let new = OpenHow {
                write: true,
                create_excl: true,
                append: false,
                mode: 0o666,
            };
            let lock = own.open_at(OsStr::new(LOCK), new)?;
            // An eviction that locked it first removes the directory, or has: another is made.
            if try_lock_exclusive(lock.as_fd())? && own.stat_at(OsStr::new(LOCK)).is_ok() {
                return Ok(RunDir {
                    path: self.dir.join("run").join(id),
                    own,
                    runs,
                    _lock: lock,
                });
            }
        }
    }
}

/// [`clear`]s the run directory `id` in `runs` when no session holds it; a link in its place goes itself.
fn sweep(runs: &Dir, id: &OsStr, now: SystemTime) -> io::Result<()> {
    if matches!(runs.stat_at(id)?.kind, Kind::Symlink) {
        return runs.remove(id);
    }
    let own = runs.enter(id)?;
    // Held until the directory is gone, or a session that is making it loses it.
    let lock = match own.open_at(OsStr::new(LOCK), OpenHow::READ) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        lock => Some(lock?),
    };
    let free = match &lock {
        Some(lock) => try_lock_exclusive(lock.as_fd())?,
        // A command that outlived its session made its folder again.
        None => {
            let made = u64::try_from(own.stat()?.mtime_ns).unwrap_or(0);
            let made = SystemTime::UNIX_EPOCH + Duration::from_nanos(made);
            now.duration_since(made).is_ok_and(|age| age > REMADE)
        }
    };
    match free {
        true => clear(runs, id, &own),
        false => Ok(()),
    }
}

/// Empties the run directory `own`, wherever its command moved it, the lock last: the next session
/// finds what is left, and tries again. Then it removes what is at its place `id` in `runs`.
fn clear(runs: &Dir, id: &OsStr, own: &Dir) -> io::Result<()> {
    own.empty(Some(OsStr::new(LOCK)))?;
    own.empty(None)?;
    runs.remove(id)
}

impl RunDir {
    /// Removes the directory with all that is in it.
    pub fn clear(&self) -> io::Result<()> {
        let id = self.path.file_name().unwrap_or_default();
        clear(&self.runs, id, &self.own)
    }

    /// The text of the file `name` in it, when there is one and it is not empty, also after the command
    /// closed it.
    pub fn read(&self, name: &str) -> Option<String> {
        let _ = self.own.reopen();
        let mut text = String::new();
        let file = self.own.open_at(OsStr::new(name), OpenHow::READ);
        file.ok()?.read_to_string(&mut text).ok()?;
        Some(text).filter(|t| !t.is_empty())
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

impl Store {
    /// Indexes a thin pack of exactly `n` bytes read from `input`, then points
    /// `refs/robosled/last/<caller>` at `commit`; above 50 packs, repacks. With `n` 0 there is no
    /// pack: `commit` is one the store has, and `update-ref` refuses one it lacks.
    pub fn add_pack(&self, input: impl Read, n: u64, caller: &str, commit: &str) -> io::Result<()> {
        let at = ("--git-dir", self.git_dir.as_path());
        if n > 0 {
            // What follows the pack on a session's stdin is not the pack's, so git reads a copy.
            let mut pack = unlinked(&self.git_dir)?;
            if io::copy(&mut input.take(n), &mut pack)? != n {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            pack.rewind()?;
            let index = ["index-pack", "--stdin", "--fix-thin"];
            let input = (Input::Fd(pack.as_fd()), Output::Captured);
            support::git(at, &index, &[], input, GIT_DEADLINE)?;
        }
        let name = format!("refs/robosled/last/{caller}");
        git(at, &["update-ref", &name, commit])?;
        self.repack()
    }

    /// The tree of `commit`, which the store has.
    pub fn tree(&self, commit: &str) -> io::Result<String> {
        let at = ("--git-dir", self.git_dir.as_path());
        let tree = git(
            at,
            &["rev-parse", "-q", "--verify", &format!("{commit}^{{tree}}")],
        )?;
        Ok(String::from_utf8_lossy(tree.trim_ascii()).into_owned())
    }

    /// One pack, nothing dropped: `-k` keeps what a workspace may still have checked out. Only
    /// a session that gets the lock alone repacks; another finds the packs later.
    fn repack(&self) -> io::Result<()> {
        let names = names(&self.git_dir.join("objects/pack"))?;
        if names.iter().filter(|n| n.ends_with(".pack")).count() <= MAX_PACKS {
            return Ok(());
        }
        self.lock.unlock()?;
        let at = ("--git-dir", self.git_dir.as_path());
        let done = match try_lock_exclusive(self.lock.as_fd()) {
            Ok(true) => git(at, &["repack", "-a", "-d", "-k", "-q"]),
            got => got.map(|_| Vec::new()),
        };
        self.lock.lock_shared()?;
        done.map(drop)
    }
}

impl Workspace {
    /// Workspace `n` of `class` in `dir`, or `None` when another holds its lock.
    fn lock(dir: &Path, class: &str, n: u64) -> io::Result<Option<Workspace>> {
        let at = |ext: &str| dir.join(format!("{class}-{n}{ext}"));
        let lock = open_lock(&at(".lock"))?;
        if !try_lock_exclusive(lock.as_fd())? {
            return Ok(None);
        }
        let (tree, tmp, stamp) = (at(""), at(".tmp"), at(".stamp"));
        Ok(Some(Workspace {
            tree,
            git: at(".git"),
            tmp,
            stamp,
            lock,
        }))
    }

    /// 0 when the stamp has the key and the tree is the one wanted, 1 for the key alone, else 2.
    fn rank(&self, want: &Want<'_>) -> u8 {
        if want.key.is_none() || self.stamp_key().as_deref() != want.key {
            return 2;
        }
        let head = ["rev-parse", "-q", "--verify", "HEAD^{tree}"];
        let tree = self.git(&head);
        let tree = tree.is_ok_and(|t| Some(t.trim_ascii()) == want.tree.map(str::as_bytes));
        if tree { 0 } else { 1 }
    }

    /// The workspace of a run that is given `.env` files, in its session's directory `run`: no other run
    /// ever gets it, and it goes with that directory.
    pub fn own(run: &Path) -> io::Result<Workspace> {
        let ws = Workspace::lock(run, "ws", 1)?.ok_or(io::ErrorKind::WouldBlock)?;
        fs::create_dir(&ws.tmp)?;
        Ok(ws)
    }

    /// A `git` step of Robosled's on the tree, with its own git directory.
    fn git(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let (at, args) = (("--git-dir", &*self.git), [&PLAIN[..], args].concat());
        let env = [("GIT_WORK_TREE", self.tree.as_os_str())];
        let io = (Input::Null, Output::Captured);
        support::git(at, &args, &env, io, GIT_DEADLINE)
    }

    /// Whether a checkout here ended once, and the tree and its git directory are directories still, not
    /// links that a command left. The index is what a first checkout writes last.
    fn is_made(&self) -> bool {
        let real = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        real(&self.tree) && real(&self.git) && self.git.join("index").is_file()
    }

    /// Checks the tree out at `commit`. It is made on first use, and made anew, once, when it is
    /// half-made or cannot be checked out: a damaged part would refuse every later run too.
    pub fn checkout(&self, store: &Store, commit: &str) -> io::Result<()> {
        if self.is_made() && self.update(store, commit).is_ok() {
            return Ok(());
        }
        // A link goes itself: what it leads to is somebody's. What `prepare` made goes too.
        for part in [&self.stamp, &self.git, &self.tree] {
            away(part)?;
        }
        fs::create_dir(&self.tree)?;
        git(("--git-dir", &self.git), &["init", "-q", "--bare"])?;
        self.update(store, commit)
    }

    /// Brings a made workspace to `commit`, the store's objects as its alternates: no worktree
    /// registration can go stale. The tree's `.git`, for the command, is made anew each time.
    fn update(&self, store: &Store, commit: &str) -> io::Result<()> {
        let objects = store.git_dir.join("objects");
        let alternates = [objects.as_os_str().as_bytes(), b"\n"].concat();
        fs::write(self.git.join("objects/info/alternates"), &alternates)?;
        // No other git runs here while the lock is held.
        for lock in ["index.lock", "HEAD.lock"] {
            gone(fs::remove_file(self.git.join(lock)))?;
        }
        self.git(&["checkout", "-q", "-f", "--detach", commit])?;
        // Without `-x`: ignored files, a `node_modules`, survive between runs.
        self.git(&["clean", "-ffdq"])?;
        let (at, dot_git) = (("-C", &*self.tree), self.tree.join(".git"));
        away(&dot_git)?;
        git(at, &["init", "-q"])?;
        fs::write(dot_git.join("objects/info/alternates"), alternates)?;
        fs::copy(self.git.join("index"), dot_git.join("index"))?;
        git(at, &["update-ref", "--no-deref", "HEAD", commit]).map(drop)
    }

    /// Leaves the files that `patterns` names out of what git says of the tree, here and to the command.
    pub fn exclude(&self, patterns: &str) -> io::Result<()> {
        // git's own templates make `info/`, and a machine may have none.
        for info in [self.git.join("info"), self.tree.join(".git/info")] {
            fs::create_dir_all(&info)?;
            fs::write(info.join("exclude"), patterns)?;
        }
        Ok(())
    }

    /// What changed in the tree since it was checked out, what the command committed there too, ignored
    /// files aside; `None` when git cannot say.
    pub fn changed(&self) -> Option<Changed> {
        if !self.is_made() {
            return None;
        }
        let status = ["status", "--porcelain", "-z", "--no-renames", "-unormal"];
        let out = String::from_utf8_lossy(&self.git(&status).ok()?).into_owned();
        let names: Vec<_> = (out.split_terminator('\0'))
            .filter_map(|e| e.get(3..))
            .collect();
        Some(Changed {
            total: names.len(),
            names: names.into_iter().take(NAMED).map(String::from).collect(),
        })
    }

    /// The key the `prepare` stamp starts with, when it is one and the workspace is still there.
    pub fn stamp_key(&self) -> Option<String> {
        if !self.is_made() {
            return None;
        }
        let stamp = fs::read_to_string(&self.stamp).ok()?;
        let key = stamp.split_whitespace().next().filter(|k| valid_id(k));
        key.map(String::from)
    }
}

/// A workspace's class: `plain` without `prepare`, else 16 hex of a 64-bit FNV-1a of it.
pub fn class(prepare: Option<&str>) -> String {
    let fnv = |h: u64, b: u8| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    let hash = |p: &str| format!("{:016x}", p.bytes().fold(0xcbf2_9ce4_8422_2325, fnv));
    prepare.map_or_else(|| "plain".into(), hash)
}

/// [`support::git`] within `GIT_DEADLINE`, with this process's environment (in `pool-serve`, the
/// login shell's).
fn git(at: (&str, &Path), args: &[&str]) -> io::Result<Vec<u8>> {
    support::git(at, args, &[], (Input::Null, Output::Captured), GIT_DEADLINE)
}

/// The lock at `path`, made when absent; a link there goes, or what it leads to would be made or
/// touched.
fn open_lock(path: &Path) -> io::Result<File> {
    if path.is_symlink() {
        gone(fs::remove_file(path))?;
    }
    File::options().create(true).append(true).open(path)
}

/// The lock at `path` taken without waiting; `None` when another holds it or it is gone.
fn try_lock(path: &Path) -> io::Result<Option<File>> {
    let file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    Ok(try_lock_exclusive(file.as_fd())?.then_some(file))
}

/// The UTF-8 names in `dir`, none when it does not exist.
fn names(dir: &Path) -> io::Result<Vec<String>> {
    match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => Ok((entries?.filter_map(|e| e.ok()?.file_name().into_string().ok())).collect()),
    }
}

/// The numbers of the workspaces of `class` in `dir`, in order.
fn numbers(dir: &Path, class: &str) -> io::Result<Vec<u64>> {
    let number = |n: &String| {
        let n = n
            .strip_prefix(class)?
            .strip_prefix('-')?
            .strip_suffix(".lock")?;
        n.parse().ok()
    };
    let mut numbers: Vec<u64> = names(dir)?.iter().filter_map(number).collect();
    numbers.sort_unstable();
    Ok(numbers)
}

/// Whether `path` was last modified more than `age` before `now`.
fn older(path: &Path, now: SystemTime, age: Duration) -> bool {
    let modified = fs::metadata(path).and_then(|m| m.modified());
    modified.is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d > age))
}

/// One entry's eviction; its error is named on stderr with `path`, and eviction goes on.
fn each(path: &Path, evict: impl FnOnce() -> io::Result<()>) {
    if let Err(e) = evict() {
        said(path, &e);
    }
}

fn said(path: &Path, e: &io::Error) {
    eprintln!("robosled: pool: cannot evict {}: {e}", path.display());
}

/// Removes what is at `path`, whatever it is; of a link, the link.
fn away(path: &Path) -> io::Result<()> {
    let up = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    Dir::open(up)?.remove(path.file_name().unwrap_or_default())
}

/// A removal of what is already gone succeeds.
fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

#[cfg(test)]
#[path = "../../../tests/support/pool.rs"]
pub mod fixture;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::fixture::{Scratch, git, until};
    use super::*;

    const DAY: Duration = Duration::from_secs(86_400);
    const REPO: &str = "examplemac";

    fn name(ws: &Workspace) -> String {
        ws.tree.file_name().unwrap().to_string_lossy().into_owned()
    }

    /// Sets the mtime of `path` to `ago` before `now`.
    fn aged(path: &Path, now: SystemTime, ago: Duration) {
        let f = File::options().append(true).open(path).unwrap();
        f.set_modified(now - ago).unwrap();
    }

    /// Adds a pack of each snapshot, the one before it its base.
    fn send(store: &Store, repo: &super::fixture::Repo, snaps: &[&str]) {
        for (i, snap) in snaps.iter().enumerate() {
            let (pack, n) = repo.pack(snap, &snaps[..i]);
            store.add_pack(&pack, n, "alpha", snap).unwrap();
        }
    }

    /// Two takes of one class get workspaces 1 and 2, and one let go is taken again; a killed
    /// run's `.tmp/` is emptied by the next take. Mutation: empty `.tmp/` at release only.
    #[test]
    fn takes_lowest_free_and_empties_tmp() {
        let s = Scratch::new("take");
        let corner = Corner::new(&s.state());
        let a = corner.take(REPO, "plain", Want::default()).unwrap();
        let b = corner.take(REPO, "plain", Want::default()).unwrap();
        assert_eq!([name(&a), name(&b)], ["plain-1", "plain-2"]);
        std::fs::write(a.tmp.join("left"), "x").unwrap();
        let tmp = a.tmp.clone();
        drop(a);
        until(|| name(&corner.take(REPO, "plain", Want::default()).unwrap()) == "plain-1");
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
    }

    /// A checkout keeps an ignored `node_modules`, drops an untracked file, removes a stale
    /// `index.lock` and makes a half-made workspace again; what a run writes into its `TMPDIR` is
    /// no untracked file of the tree. Mutation: put `.tmp/` inside the tree.
    #[test]
    fn checkout_keeps_ignored_and_tmp_outside() {
        let s = Scratch::new("checkout");
        let repo = s.repo();
        let snap = repo.snapshot(&[(".gitignore", "node_modules/\n"), ("a", "1")]);
        let corner = Corner::new(&s.state());
        let store = corner.store(REPO).unwrap();
        send(&store, &repo, &[&snap]);
        let ws = corner.take(REPO, "plain", Want::default()).unwrap();
        ws.checkout(&store, &snap).unwrap();
        std::fs::write(ws.tmp.join("out"), "x").unwrap();
        let others = ["ls-files", "--others", "--exclude-standard"];
        assert_eq!(git(&ws.tree, &others), "");
        std::fs::create_dir(ws.tree.join("node_modules")).unwrap();
        for p in ["node_modules/m", "untracked", ".git/index.lock"] {
            std::fs::write(ws.tree.join(p), "x").unwrap();
        }
        ws.checkout(&store, &snap).unwrap();
        assert!(ws.tree.join("node_modules/m").exists());
        assert!(!ws.tree.join("untracked").exists());
        std::fs::remove_file(ws.tree.join(".git/HEAD")).unwrap();
        ws.checkout(&store, &snap).unwrap();
        assert_eq!(git(&ws.tree, &["rev-parse", "HEAD"]), snap);
    }

    /// What a killed session leaves at each step of a checkout: the next one ends with the snapshot's
    /// tree and a `.git` of it for the command. Where Robosled's own part is not whole, all is made anew
    /// and `prepare` runs again; else its stamp stays. Mutations: refuse what cannot be checked out, without
    /// a second try; take a git directory without an index
    /// for whole; keep the command's `.git`; keep a lock of `git`'s.
    #[test]
    fn a_half_made_workspace_is_made_whole() {
        let s = Scratch::new("half-made");
        let repo = s.repo();
        let old = repo.snapshot(&[(".gitignore", "made\n"), ("a", "1"), ("sub/b", "1")]);
        let new = repo.snapshot(&[("a", "2"), ("sub/b", "2")]);
        let corner = Corner::new(&s.state());
        let store = corner.store(REPO).unwrap();
        send(&store, &repo, &[&old, &new]);
        let ws = corner.take(REPO, "c", Want::default()).unwrap();
        let (tree, own) = (ws.tree.clone(), ws.git.clone());
        let write = |p: PathBuf| fs::write(p, "x").unwrap();
        let steps: [(&str, bool, &dyn Fn()); 12] = [
            ("no index yet", false, &|| {
                fs::remove_file(own.join("index")).unwrap();
            }),
            ("an empty git directory", false, &|| {
                fs::remove_dir_all(&own).unwrap();
                fs::create_dir(&own).unwrap();
            }),
            ("no tree", false, &|| fs::remove_dir_all(&tree).unwrap()),
            ("a damaged index", false, &|| write(own.join("index"))),
            ("no HEAD", false, &|| {
                fs::remove_file(own.join("HEAD")).unwrap()
            }),
            ("a damaged config", false, &|| {
                fs::write(own.join("config"), "[core").unwrap();
            }),
            ("no objects", false, &|| {
                fs::remove_dir_all(own.join("objects")).unwrap();
            }),
            ("a closed tree", false, &|| {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&tree, fs::Permissions::from_mode(0o000)).unwrap();
            }),
            ("git's locks", true, &|| {
                write(own.join("index.lock"));
                write(own.join("HEAD.lock"));
            }),
            ("half the files", true, &|| {
                write(tree.join("a"));
                fs::remove_dir_all(tree.join("sub")).unwrap();
            }),
            ("no .git", true, &|| {
                fs::remove_dir_all(tree.join(".git")).unwrap();
            }),
            ("half a .git", true, &|| {
                fs::remove_dir_all(tree.join(".git/objects")).unwrap();
                fs::remove_file(tree.join(".git/index")).unwrap();
            }),
        ];
        for (left, whole, leave) in steps {
            ws.checkout(&store, &old).unwrap();
            fs::write(&ws.stamp, format!("{} 1\n", "ab".repeat(32))).unwrap();
            write(tree.join("made"));
            leave();
            ws.checkout(&store, &new).unwrap();
            let is = |p: &str| fs::read_to_string(tree.join(p)).unwrap();
            assert_eq!([is("a"), is("sub/b")], ["2", "2"], "{left}");
            assert_eq!(git(&tree, &["rev-parse", "HEAD"]), new, "{left}");
            assert_eq!(git(&tree, &["status", "--porcelain"]), "", "{left}");
            assert_eq!(ws.changed().unwrap().total, 0, "{left}");
            let kept = (ws.stamp_key().is_some(), tree.join("made").exists());
            assert_eq!(kept, (whole, whole), "{left}");
        }
    }

    /// Above 50 packs the store is repacked into one, and a workspace checked out at an early
    /// snapshot that no ref reaches any more still reads every object; opening the store removes
    /// a temporary pack older than an hour and keeps a newer one. Mutation: repack without `-k`.
    #[test]
    fn repack_keeps_checked_out() {
        let s = Scratch::new("repack");
        let repo = s.repo();
        let corner = Corner::new(&s.state());
        let store = corner.store(REPO).unwrap();
        let first = repo.snapshot(&[("a", "0"), ("only-first", "x")]);
        send(&store, &repo, &[&first]);
        let ws = corner.take(REPO, "plain", Want::default()).unwrap();
        ws.checkout(&store, &first).unwrap();
        std::fs::remove_file(repo.0.join("only-first")).unwrap();
        let mut last = first;
        for i in 1..=50 {
            let snap = repo.snapshot(&[("a", &i.to_string())]);
            let (pack, n) = repo.pack(&snap, &[&last]);
            store.add_pack(&pack, n, "alpha", &snap).unwrap();
            last = snap;
        }
        let dir = store.git_dir.join("objects/pack");
        let names = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
        };
        let packs = names().filter(|n| n.to_string_lossy().ends_with(".pack"));
        assert_eq!(packs.count(), 1);
        assert_eq!(git(&ws.tree, &["status", "--porcelain"]), "");
        drop(store);
        for name in ["tmp_pack_old", "tmp_idx_new"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        aged(&dir.join("tmp_pack_old"), SystemTime::now(), DAY / 12);
        drop(corner.store(REPO).unwrap());
        assert!(!dir.join("tmp_pack_old").exists() && dir.join("tmp_idx_new").exists());
    }

    /// Of three free workspaces, one with nothing, one stamped with the key and one stamped with
    /// it at the snapshot's tree, `take` picks the last; without a tree, the stamped one first.
    /// Mutation: take the lowest-numbered free workspace only.
    #[test]
    fn take_prefers_key_and_tree() {
        let s = Scratch::new("prefer");
        let repo = s.repo();
        let (old, new) = (repo.snapshot(&[("a", "1")]), repo.snapshot(&[("a", "2")]));
        let corner = Corner::new(&s.state());
        let store = corner.store(REPO).unwrap();
        send(&store, &repo, &[&old, &new]);
        let key = "ab".repeat(32);
        let taken = [(); 3].map(|()| corner.take(REPO, "c", Want::default()).unwrap());
        for (ws, snap) in taken.iter().zip([&old, &old, &new]) {
            ws.checkout(&store, snap).unwrap();
        }
        for ws in &taken[1..] {
            std::fs::write(&ws.stamp, format!("{key} 12\n")).unwrap();
        }
        drop(taken);
        let tree = git(&repo.0, &["rev-parse", &format!("{new}^{{tree}}")]);
        let want = |tree| Want {
            key: Some(&key),
            tree,
        };
        until(|| name(&corner.take(REPO, "c", want(Some(&tree))).unwrap()) == "c-3");
        until(|| name(&corner.take(REPO, "c", want(None)).unwrap()) == "c-2");
    }

    /// At a session start a workspace unused for 8 days goes and one of 6 stays; a repository
    /// unused for 31 days goes with its workspaces and one of 29 stays. Mutation: compare
    /// workspaces against 30 days.
    #[test]
    fn eviction_ages() {
        let s = Scratch::new("ages");
        let corner = Corner::new(&s.state());
        let (pool, now) = (s.state().join("pool"), SystemTime::now());
        for repo in [REPO, "old", "young"] {
            drop(corner.store(repo).unwrap());
            drop([(); 2].map(|()| corner.take(repo, "plain", Want::default()).unwrap()));
        }
        let ages = [
            ("ws/examplemac/plain-1.lock", 8),
            ("ws/examplemac/plain-2.lock", 6),
            ("repos/old.lock", 31),
            ("repos/young.lock", 29),
        ];
        for (rel, days) in ages {
            aged(&pool.join(rel), now, DAY * days);
        }
        until(|| {
            corner.evict(now).unwrap();
            !pool.join("ws/examplemac/plain-1.lock").exists()
        });
        let gone = ["ws/examplemac/plain-1.lock", "ws/examplemac/plain-1.tmp"];
        let gone = gone
            .into_iter()
            .chain(["repos/old.git", "repos/old.lock", "ws/old"]);
        for rel in gone {
            assert!(!pool.join(rel).exists(), "{rel}");
        }
        for rel in [
            "ws/examplemac/plain-2.tmp",
            "repos/young.git",
            "ws/young/plain-1.tmp",
        ] {
            assert!(pool.join(rel).exists(), "{rel}");
        }
    }

    /// A workspace whose lock is held survives eviction at 8 days, and a store in use at 31.
    /// Mutation: remove without taking the lock.
    #[test]
    fn eviction_skips_locked() {
        let s = Scratch::new("locked");
        let corner = Corner::new(&s.state());
        let now = SystemTime::now();
        let store = corner.store(REPO).unwrap();
        let ws = corner.take(REPO, "plain", Want::default()).unwrap();
        aged(&ws.tmp.with_extension("lock"), now, DAY * 8);
        aged(&s.state().join("pool/repos/examplemac.lock"), now, DAY * 31);
        corner.evict(now).unwrap();
        assert!(ws.tmp.exists() && store.git_dir.exists());
    }

    /// A new run directory is its session's while others evict. Mutation: take the lock's result as
    /// given, and an eviction between its making and its locking leaves a session without one.
    #[test]
    fn eviction_spares_a_new_run_dir() {
        let s = Scratch::new("new-run");
        let (dir, over) = (s.state(), std::sync::atomic::AtomicBool::new(false));
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !over.load(relaxed) {
                        let _ = Corner::new(&dir).evict(SystemTime::now());
                    }
                });
            }
            let made = (0..2000).map(|_| Corner::new(&dir).run_dir());
            let lost = made.filter(|run| !run.as_ref().is_ok_and(|r| r.path.exists()));
            let lost = lost.count();
            over.store(true, relaxed);
            assert_eq!(lost, 0);
        });
    }

    /// A workspace that cannot be removed, its directory read-only, does not stop the sweep of a
    /// run directory after it.
    // Mutation: return at the first error → the second entry survives.
    #[test]
    fn eviction_goes_past_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let s = Scratch::new("stuck");
        let corner = Corner::new(&s.state());
        let now = SystemTime::now();
        let tmp = corner.take(REPO, "plain", Want::default()).unwrap().tmp;
        aged(&tmp.with_extension("lock"), now, DAY * 8);
        let left = s.state().join("pool/run/x");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join(".lock"), "").unwrap();
        let mode = |m| fs::set_permissions(tmp.parent().unwrap(), fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        until(|| {
            let _ = corner.evict(now);
            !left.exists()
        });
        mode(0o755).unwrap();
        assert!(tmp.exists());
    }

    /// Links put in the place of a session's directory, of a folder in it and, the session still there,
    /// of `run/` above it: what they lead to stays, and the session's own files go, also where the
    /// directory was moved. A next session's sweep takes no link in the place of `run/`. Mutations:
    /// remove by path; follow a link when a folder is opened.
    #[test]
    fn a_link_leads_no_removal_out() {
        use std::os::unix::fs::symlink;
        let s = Scratch::new("links");
        let corner = Corner::new(&s.state());
        let (runs, out) = (s.state().join("pool/run"), s.state().join("out"));
        for swapped in ["id", "run", "sweep"] {
            let run = corner.run_dir().unwrap();
            let id = run.path.file_name().unwrap().to_owned();
            let kept = [out.join("kept"), out.join(&id).join("kept")];
            fs::create_dir_all(out.join(&id)).unwrap();
            kept.iter().for_each(|f| fs::write(f, "").unwrap());
            fs::create_dir(run.path.join("sub")).unwrap();
            fs::write(run.path.join("sub/secret"), "").unwrap();
            symlink(&out, run.path.join("link")).unwrap();
            let (at, aside) = match swapped {
                "id" => (run.path.clone(), s.state().join("aside")),
                _ => (runs.clone(), s.state().join("runs-aside")),
            };
            fs::rename(&at, &aside).unwrap();
            symlink(&out, &at).unwrap();
            if swapped == "sweep" {
                let later = SystemTime::now() + DAY;
                assert!(corner.evict(later).is_err() && corner.run_dir().is_err());
            }
            let _ = run.clear();
            assert!(kept.iter().all(|f| f.exists()), "{swapped}");
            let mine = match swapped {
                "id" => aside.clone(),
                _ => aside.join(&id),
            };
            assert!(!mine.join("sub").exists(), "{swapped}");
            drop(run);
            if swapped == "id" {
                assert!(fs::symlink_metadata(&at).is_err());
            } else {
                fs::remove_file(&at).unwrap();
            }
            let _ = fs::remove_dir_all(&aside);
        }
    }

    /// A run directory a killed session left, its lock free, is removed at the next session
    /// start; a held one survives it and goes when dropped; two are never one. Mutation: skip
    /// the sweep of `run/`.
    #[test]
    fn run_dir_is_exclusive_and_swept() {
        let s = Scratch::new("rundir");
        let corner = Corner::new(&s.state());
        let left = s.state().join("pool/run/x");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("verdict"), "refused 75\n").unwrap();
        std::fs::write(left.join(".lock"), "").unwrap();
        let (a, b) = (corner.run_dir().unwrap(), corner.run_dir().unwrap());
        assert_ne!(a.path, b.path);
        corner.evict(SystemTime::now()).unwrap();
        assert!(!left.exists() && a.path.exists() && b.path.exists());
        let path = a.path.clone();
        drop(a);
        assert!(!path.exists());
    }
}
