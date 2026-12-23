#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

pub mod degraded;
pub mod format;
pub mod r#gen;
pub mod holds;
pub mod layout;
pub mod marks;
pub mod policy;
pub mod publish;
pub mod reconcile;
pub mod reset;
pub mod runlog;
pub mod section;
pub mod settings;
pub mod side;
pub mod trim;
pub mod watch;

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind::{AlreadyExists, NotFound};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use robosled_sys::fs::{self as sysfs, Dir, FsKind, OpenHow};

use crate::errors::{Op, StateError};
use crate::store::layout::{Entry, LAYOUT, read_names};
use crate::store::policy::{
    DIR_MODE, ENTRY_CLOSED, FILE_MODE, Opened, STATE_DIR_CLOSED, Stray, bytes_of, check, fault,
    is_entry_name, is_ignored,
};

/// [`sysfs::try_lock_exclusive`]. A process being spawned has a copy of every open descriptor
/// until it execs, so a lock just closed can look held meanwhile: a unit test, beside others that
/// spawn, first waits for the spawns under way.
pub(crate) fn try_lock(fd: BorrowedFd<'_>) -> std::io::Result<bool> {
    #[cfg(test)]
    drop(SPAWNING.read());
    sysfs::try_lock_exclusive(fd)
}

#[cfg(test)]
static SPAWNING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// What [`spawning`] returns: a locked file of its own, open while the process is spawned.
#[cfg(test)]
struct Spawning(Option<std::fs::File>, PathBuf, #[allow(dead_code)] Held);
#[cfg(test)]
type Held = std::sync::RwLockWriteGuard<'static, ()>;

/// Held around every spawn of a unit test of this crate, until the process has let go of its
/// copies: see [`try_lock`].
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn spawning() -> impl Drop {
    let held = SPAWNING.write();
    let held = held.unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = std::env::temp_dir().join(format!("robosled-spawning-{}", std::process::id()));
    let file = std::fs::File::create(&path).unwrap();
    file.lock().unwrap();
    Spawning(Some(file), path, held)
}

/// A spawn that has returned is no sign that the child has let go of its copies; that this file can
/// be locked again is. Linux lets go of the others right after it, measured within 0.2 ms.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
impl Drop for Spawning {
    fn drop(&mut self) {
        use std::time::{Duration, Instant};
        self.0 = None;
        let again = std::fs::File::open(&self.1).unwrap();
        // Gone at once: the next spawn makes a file of its own, whatever comes of this one.
        let _ = std::fs::remove_file(&self.1);
        let deadline = Instant::now() + Duration::from_secs(10);
        while again.try_lock().is_err() {
            let late = Instant::now() > deadline;
            assert!(!late, "a spawned process keeps its copies after 10 s");
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// `cmd` spawned as a unit test of this crate spawns: see [`spawning`].
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn spawn(cmd: &mut std::process::Command) -> std::process::Child {
    let _spawning = spawning();
    cmd.spawn().unwrap()
}

/// An opened state directory: the descriptor it was checked on, which every entry below is
/// reached through.
pub struct Store {
    root: Dir,
    path: PathBuf,
}

/// The entries ignored in each directory `status` reports: names outside the directory's
/// grammar and strays. A stray mark is not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ignored {
    pub queue: usize,
    pub holds: usize,
    pub cancel: usize,
    pub start: usize,
    pub order: usize,
}

impl Store {
    /// The state directory must be the user's own with no permission bit for group or others.
    /// It stops another local user from reading the run log and telemetry and from holding the
    /// admission lock or a hold through a read-only descriptor; its anchor is the directory's
    /// owner and mode on the descriptor held open here, which that user cannot move because only
    /// the owner or the superuser can change them.
    ///
    /// The path must be absolute. Before anything is created, the nearest existing ancestor must
    /// be on a host-local filesystem; missing directories are created with mode 0700, and
    /// `admit.lock`, the same in every format, with mode 0600. Every existing entry of the
    /// layout is checked but `telemetry/`, which a recorder checks, and `needs.toml`, never
    /// checked. Nothing else is created before `FORMAT` has been read.
    pub fn open(state_dir: &Path) -> Result<Store, StateError> {
        let opened = open_with(state_dir, true, &mut local_filesystem)?;
        opened.ok_or_else(|| Op::Open.at(state_dir, "removed as it was created"))
    }

    /// `open` for a reader that must leave the machine as it found it (`status`, `doctor`, the
    /// verbs that only read, the nested-run check): the same checks on whatever exists, and
    /// nothing created, not even the state directory or `admit.lock`. `None` is a machine where
    /// nothing has run: no state directory, which is no error.
    pub fn open_read_only(state_dir: &Path) -> Result<Option<Store>, StateError> {
        open_with(state_dir, false, &mut local_filesystem)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The directory `e`, created with mode 0700 when absent: only by a client that has read a
    /// `FORMAT` it understands.
    pub fn dir(&self, e: Entry) -> Result<Dir, StateError> {
        if let Some(d) = self.existing_dir(e)? {
            return Ok(d);
        }
        let name = e.row().name;
        match self.root.mkdir(OsStr::new(name), DIR_MODE) {
            Err(err) if err.kind() != AlreadyExists => {
                Err(Op::Mkdir.at(&self.path.join(name), err))
            }
            _ => {
                (self.existing_dir(e)?).ok_or_else(|| Op::Open.at(&self.path.join(name), "removed"))
            }
        }
    }

    /// The directory `e`, checked on the descriptor opened; `None` when it does not exist.
    pub(crate) fn existing_dir(&self, e: Entry) -> Result<Option<Dir>, StateError> {
        let (name, path) = (OsStr::new(e.row().name), self.path.join(e.row().name));
        if !e.row().dir {
            return Err(Op::Open.at(&path, "not a directory of the layout"));
        }
        let d = match self.root.subdir(name) {
            Err(err) if err.kind() == NotFound => return Ok(None),
            Err(err) => {
                let fault = fault(&path, self.root.stat_at(name), true, ENTRY_CLOSED);
                return Err(fault.unwrap_or_else(|| Op::Open.at(&path, &err)));
            }
            Ok(d) => d,
        };
        let st = d.stat().map_err(|err| Op::Fstat.at(&path, err))?;
        check(&path, &st, true, ENTRY_CLOSED)?;
        #[cfg(test)]
        DIRS.with(|n| n.set(n.get() + 1));
        Ok(Some(d))
    }

    /// The names in the directory `e`, none when it is absent; more than `MAX_ENTRIES` is a
    /// state error.
    pub fn names(&self, e: Entry) -> Result<Vec<OsString>, StateError> {
        match self.existing_dir(e)? {
            Some(d) => read_names(&d, &self.path.join(e.row().name)),
            None => Ok(Vec::new()),
        }
    }

    /// Opens the entry `name` of the directory `e`, or with an empty `name` the file `e`,
    /// checked before it is opened and again on what was opened. A file is created with mode
    /// 0600 whatever `how` says. In a directory named for jobs an entry that fails the checks
    /// is a stray, never opened; anywhere else it is a state error.
    /// A descriptor opened to write is blocking, as the section keeps its lock; one opened only
    /// to read is used once and closed, and stays non-blocking.
    pub fn open_entry(&self, e: Entry, name: &OsStr, how: OpenHow) -> Result<Opened, Stray> {
        let found = match (e.row().dir && is_entry_name(name), how.create_excl) {
            (false, _) => return self.open_in(&self.root, e, name, how),
            (true, true) => self.dir(e).map(Some),
            (true, false) => self.existing_dir(e),
        };
        let d = found.map_err(Stray::State)?.ok_or(Stray::Absent)?;
        self.open_in(&d, e, name, how)
    }

    /// The entry `name` of the directory `e`, opened read-only as `open_entry` opens it and read
    /// whole up to `limit` bytes.
    pub(crate) fn read_entry(
        &self,
        e: Entry,
        name: &OsStr,
        limit: usize,
    ) -> Result<(Opened, Vec<u8>), Stray> {
        let d = self.existing_dir(e).map_err(Stray::State)?;
        self.read_in(&d.ok_or(Stray::Absent)?, e, name, limit)
    }

    /// `read_entry` through `d`, as `open_in` opens it; a read that fails is a state error.
    pub(crate) fn read_in(
        &self,
        d: &Dir,
        e: Entry,
        name: &OsStr,
        limit: usize,
    ) -> Result<(Opened, Vec<u8>), Stray> {
        let mut o = self.open_in(d, e, name, OpenHow::READ)?;
        let path = || match name.is_empty() {
            true => self.path.join(e.row().name),
            false => self.path.join(e.row().name).join(name),
        };
        let body = o.read_body(limit);
        let body = body.map_err(|err| Stray::State(Op::Read.at(&path(), err)))?;
        Ok((o, body))
    }

    /// `open_entry` through `d`, the directory `e` as `existing_dir` or `dir` checked it (the
    /// state directory for a file), so that a loop over a directory's entries opens it once.
    pub(crate) fn open_in(
        &self,
        d: &Dir,
        e: Entry,
        name: &OsStr,
        mut how: OpenHow,
    ) -> Result<Opened, Stray> {
        let row = e.row();
        let (name, path) = match (row.dir && is_entry_name(name), name.is_empty()) {
            (true, _) => (name, self.path.join(row.name).join(name)),
            (false, true) if !row.dir => (OsStr::new(row.name), self.path.join(row.name)),
            _ => {
                let path = self.path.join(row.name).join(name);
                return Err(Stray::State(Op::Open.at(&path, "not an entry name")));
            }
        };
        how.mode = FILE_MODE;
        let failed = |err| match e.holds_strays() {
            true => Stray::Stray,
            false => Stray::State(err),
        };
        match d.stat_at(name) {
            Ok(st) => {
                check(&path, &st, false, ENTRY_CLOSED).map_err(failed)?;
                if how.create_excl {
                    return Err(Stray::Exists);
                }
            }
            Err(e) if e.kind() != NotFound => return Err(Stray::State(Op::Lstat.at(&path, e))),
            Err(_) if !how.create_excl => return Err(Stray::Absent),
            Err(_) => {}
        }
        let blocking = how.write;
        let opened = d.open_stat_at(name, how, blocking);
        let (file, stat) = opened.map_err(|err| match err.kind() {
            NotFound => Stray::Absent,
            AlreadyExists => Stray::Exists,
            _ => match fault(&path, d.stat_at(name), false, ENTRY_CLOSED) {
                Some(f) => failed(f),
                None => Stray::State(Op::Open.at(&path, &err)),
            },
        })?;
        let stat = stat.map_err(|err| Stray::State(Op::Fstat.at(&path, err)))?;
        check(&path, &stat, false, ENTRY_CLOSED).map_err(failed)?;
        count(Count::Open);
        Ok(Opened { file, stat })
    }

    /// The entries ignored per directory. One that cannot be listed counts none: the listing
    /// that reads it reports the state error.
    pub fn count_ignored(&self) -> Ignored {
        let mut ignored = Ignored::default();
        for (e, n) in [
            (Entry::Queue, &mut ignored.queue),
            (Entry::Holds, &mut ignored.holds),
            (Entry::Cancel, &mut ignored.cancel),
            (Entry::Start, &mut ignored.start),
            (Entry::Order, &mut ignored.order),
        ] {
            let Ok(Some(d)) = self.existing_dir(e) else {
                continue;
            };
            let names = read_names(&d, &self.path.join(e.row().name)).unwrap_or_default();
            *n = names.iter().filter(|n| is_ignored(&d, e, n)).count();
        }
        ignored
    }
}

/// What a test counts of a client's reads: entries opened, ticket bodies decoded, listings of
/// the queue, reads of the configuration, and listings of the process table.
#[derive(Clone, Copy)]
pub(crate) enum Count {
    Open,
    Decode,
    Listing,
    Config,
    ProcTable,
}

#[cfg(test)]
thread_local! {
    static COUNTS: std::cell::Cell<[u32; 5]> = const { std::cell::Cell::new([0; 5]) };
    pub(crate) static DIRS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Counts `c` for this thread in a test build; elsewhere it does nothing.
pub(crate) fn count(c: Count) {
    #[cfg(test)]
    COUNTS.with(|n| {
        let mut v = n.get();
        if let Some(x) = v.get_mut(c as usize) {
            *x += 1;
        }
        n.set(v);
    });
    let _ = c;
}

/// This thread's counts since the last call, in `Count`'s order.
#[cfg(test)]
pub(crate) fn counted() -> [u32; 5] {
    COUNTS.with(|n| n.replace([0; 5]))
}

fn local_filesystem(d: &Dir, path: &Path) -> Result<(), StateError> {
    match d.fs_kind() {
        Ok(FsKind::Local) => Ok(()),
        Ok(FsKind::Refused(kind)) => {
            let path = bytes_of(path);
            Err(StateError::RefusedFilesystem { path, kind })
        }
        Err(e) => Err(Op::Statfs.at(path, e)),
    }
}

/// `Store::open` when `create`, else `Store::open_read_only`, with the filesystem check passed
/// in so that a test can see what it is asked.
pub(crate) fn open_with(
    state_dir: &Path,
    create: bool,
    filesystem: &mut dyn FnMut(&Dir, &Path) -> Result<(), StateError>,
) -> Result<Option<Store>, StateError> {
    if !state_dir.is_absolute() {
        let (what, path) = ("state directory ", bytes_of(state_dir));
        return Err(StateError::NotAbsolute { what, path });
    }
    let refused = |err| {
        let st = sysfs::lstat(state_dir);
        fault(state_dir, st, true, STATE_DIR_CLOSED).unwrap_or_else(|| Op::Open.at(state_dir, err))
    };
    let root = match Dir::open(state_dir) {
        Err(err) if err.kind() == NotFound => {
            // The ancestors are not checked: the policy starts at the state directory. `.`
            // resolves one that is a symlink, as macOS's /tmp is.
            let base = state_dir.ancestors().find(|a| a.exists());
            let base = base.unwrap_or(Path::new("/"));
            filesystem(
                &Dir::open(&base.join(".")).map_err(|e| Op::Open.at(base, e))?,
                base,
            )?;
            if !create {
                return Ok(None);
            }
            let mut mkdir = std::fs::DirBuilder::new();
            let made = mkdir.recursive(true).mode(DIR_MODE).create(state_dir);
            made.map_err(|e| Op::Mkdir.at(state_dir, e))?;
            Dir::open(state_dir).map_err(refused)?
        }
        opened => opened.map_err(refused)?,
    };
    let st = root.stat().map_err(|e| Op::Fstat.at(state_dir, e))?;
    check(state_dir, &st, true, STATE_DIR_CLOSED)?;
    filesystem(&root, state_dir)?;
    for row in LAYOUT {
        let (name, path) = (OsStr::new(row.name), state_dir.join(row.name));
        match root.stat_at(name) {
            _ if matches!(row.entry, Entry::Telemetry | Entry::Needs) => {}
            Ok(st) => check(&path, &st, row.dir, ENTRY_CLOSED)?,
            Err(err) if err.kind() != NotFound => return Err(Op::Lstat.at(&path, err)),
            Err(_) if create && row.entry == Entry::AdmitLock => {
                let how = OpenHow {
                    write: false,
                    create_excl: true,
                    append: false,
                    mode: FILE_MODE,
                };
                match root.open_at(name, how) {
                    Err(err) if err.kind() != AlreadyExists => {
                        return Err(Op::Open.at(&path, err));
                    }
                    _ => {}
                }
            }
            Err(_) => {}
        }
    }
    let path = state_dir.to_path_buf();
    Ok(Some(Store { root, path }))
}
