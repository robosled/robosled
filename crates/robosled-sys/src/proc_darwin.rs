//! The macOS process table and per-process usage: `sysctl kern.proc.all` and libproc.

use std::ffi::c_int;
use std::io;
use std::mem::offset_of;
use std::ptr;
use std::sync::OnceLock;

use crate::host_darwin::{Plain, invalid, sysctl, timebase};
use crate::proc::{ProcEntry, ProcUsage};

/// The part of `struct kinfo_proc` (sys/sysctl.h) a listing reads: `kp_proc`'s start time, pid and
/// name, and `kp_eproc`'s effective uid and parent. The rest is padding.
#[repr(C)]
#[derive(Clone, Copy)]
struct KinfoProc {
    p_starttime: libc::timeval,
    _a: [u8; 24],
    p_pid: i32,
    _b: [u8; 199],
    p_comm: [u8; 17],
    _c: [u8; 160],
    cr_uid: u32,
    _d: [u8; 136],
    e_ppid: i32,
    _e: [u8; 84],
}
const _: () = assert!(size_of::<KinfoProc>() == 648);
const _: () = assert!(offset_of!(KinfoProc, p_pid) == 40 && offset_of!(KinfoProc, p_comm) == 243);
const _: () = assert!(offset_of!(KinfoProc, cr_uid) == 420 && offset_of!(KinfoProc, e_ppid) == 560);

const KINFO_ZERO: KinfoProc = KinfoProc {
    p_starttime: libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    },
    _a: [0; 24],
    p_pid: 0,
    _b: [0; 199],
    p_comm: [0; 17],
    _c: [0; 160],
    cr_uid: 0,
    _d: [0; 136],
    e_ppid: 0,
    _e: [0; 84],
};

/// The process table, read into a buffer it keeps.
#[derive(Default)]
pub struct ProcTable {
    raw: Vec<KinfoProc>,
    entries: Vec<ProcEntry>,
}

impl ProcTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lists every process with one `sysctl kern.proc.all` into the table's own buffer. The buffer
    /// grows when the kernel says it is too small and never shrinks, so a steady table allocates
    /// nothing.
    pub fn refresh(&mut self) -> io::Result<&[ProcEntry]> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
        if self.raw.is_empty() {
            self.grow(&mut mib)?;
        }
        let mut tries = 0;
        let n = loop {
            let mut len = size_of_val(self.raw.as_slice());
            // SAFETY: mib holds the 3 names passed; raw is live and exclusively borrowed for len
            // bytes, the most the kernel writes, and KinfoProc is integers and bytes only.
            let r = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    3,
                    self.raw.as_mut_ptr().cast(),
                    &mut len,
                    ptr::null_mut(),
                    0,
                )
            };
            if r == 0 {
                break len / size_of::<KinfoProc>();
            }
            let err = io::Error::last_os_error();
            tries += 1;
            if err.raw_os_error() != Some(libc::ENOMEM) || tries > 8 {
                return Err(err);
            }
            self.grow(&mut mib)?;
        };
        self.entries.clear();
        self.entries
            .extend(self.raw.get(..n).unwrap_or_default().iter().map(entry));
        Ok(&self.entries)
    }

    /// Grows the buffer past the kernel's estimate of the table, by an eighth and 16 more.
    fn grow(&mut self, mib: &mut [c_int; 3]) -> io::Result<()> {
        let mut len = 0;
        // SAFETY: mib holds the 3 names passed; a null buffer asks only for the size, written to len.
        let r = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                ptr::null_mut(),
                &mut len,
                ptr::null_mut(),
                0,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        let estimate = len / size_of::<KinfoProc>();
        let want = estimate
            .max(self.raw.len())
            .saturating_add(estimate / 8 + 16);
        self.raw.resize(want, KINFO_ZERO);
        Ok(())
    }
}

/// A sandbox may deny KERN_PROC_ALL but allow reads of a command and its children.
/// Walk parent links, not process groups: a worker can create a group of its own.
/// A denied read fails the listing, and so does a tree of more than `most` processes: each one
/// costs a pass of the kernel over its process list. Only a child that is gone or left this parent
/// is skipped; one that exited and is not reaped is listed, as the whole table lists it.
pub fn command_tree(root: i32, most: usize) -> io::Result<Vec<ProcEntry>> {
    let mut entries = Vec::from_iter(walked(root)?);
    let mut seen = std::collections::HashSet::from([root]);
    let mut children = vec![0; 32];
    let mut i = 0;
    while let Some(parent) = entries.get(i) {
        let pid = parent.pid;
        i += 1;
        for &child in child_pids(pid, &mut children)? {
            if seen.insert(child)
                && let Some(row) = walked(child)?
                && row.ppid == pid
            {
                if entries.len() >= most {
                    return Err(invalid("a larger tree"));
                }
                entries.push(row);
            }
        }
    }
    Ok(entries)
}

/// pid's entry from its BSD info; `None` when it is gone and reaped.
fn walked(pid: i32) -> io::Result<Option<ProcEntry>> {
    let raw = match bsdinfo(pid, OR_ZOMBIE) {
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return Ok(None),
        raw => raw?,
    };
    let at = |t: u64| i64::try_from(t).unwrap_or(i64::MAX);
    let start = (at(raw.pbi_start_tvsec), at(raw.pbi_start_tvusec));
    let ppid = raw.pbi_ppid.cast_signed();
    Ok(Some(proc_entry(
        pid,
        ppid,
        raw.pbi_uid,
        start,
        &raw.pbi_comm,
    )))
}

/// libproc takes a byte count and returns a pid count. A full buffer may be truncated.
fn child_pids(pid: i32, buf: &mut Vec<i32>) -> io::Result<&[i32]> {
    loop {
        let bytes =
            c_int::try_from(size_of_val(buf.as_slice())).map_err(|_| invalid("pid buffer"))?;
        // SAFETY: buf is exclusively borrowed, with capacity for the supplied byte count.
        let n =
            libproc(|| unsafe { libc::proc_listchildpids(pid, buf.as_mut_ptr().cast(), bytes) })?;
        if n < buf.len() {
            return Ok(&buf[..n]);
        }
        buf.resize(buf.len() * 2, 0);
    }
}

fn entry(p: &KinfoProc) -> ProcEntry {
    let start = (p.p_starttime.tv_sec, i64::from(p.p_starttime.tv_usec));
    proc_entry(p.p_pid, p.e_ppid, p.cr_uid, start, &p.p_comm)
}

/// An entry named by `comm` up to its first NUL, started at `(seconds, microseconds)`; a start
/// past `i64` nanoseconds saturates.
fn proc_entry(pid: i32, ppid: i32, uid: u32, (sec, usec): (i64, i64), comm: &[u8]) -> ProcEntry {
    let mut name = [0; 32];
    let mut name_len = 0;
    for (to, &b) in name.iter_mut().zip(cut(comm)) {
        *to = b;
        name_len += 1;
    }
    let start_ns = sec
        .saturating_mul(1_000_000_000)
        .saturating_add(usec.saturating_mul(1000));
    ProcEntry {
        pid,
        ppid,
        uid,
        start_ns,
        name,
        name_len,
    }
}

/// `struct rusage_info_v6` (sys/resource.h) as 64-bit words; the 16-byte `ri_uuid` is words 0
/// and 1. Flavor 4 is its first 37 words.
#[repr(C)]
struct RusageInfoV6([u64; 58]);
const _: () = assert!(size_of::<RusageInfoV6>() == 464);

/// What `proc_pid_rusage` writes into. libproc passes the kernel no length, so the kernel writes
/// its whole flavor whatever the buffer is: a flavor larger than the declared one lands in the
/// slack, not past the buffer.
#[repr(C)]
struct RusageBuf {
    info: RusageInfoV6,
    slack: [u64; 64],
}
const _: () = assert!(size_of::<RusageBuf>() == 464 + 512);

const RUSAGE_INFO_V4: c_int = 4;
const RUSAGE_INFO_V6: c_int = 6;
const USER_AT: usize = 2; // ri_user_time, in Mach ticks
const SYS_AT: usize = 3; // ri_system_time, in Mach ticks
const RESIDENT_AT: usize = 8; // ri_resident_size, in bytes
const FOOTPRINT_AT: usize = 9; // ri_phys_footprint, in bytes
const PAGE_WAIT_AT: usize = 50; // ri_page_wait_time_mach, flavor 6 from Darwin 27 on

/// Runs a libproc call. libproc answers 0 both for an empty answer and for a failure, and -1 for
/// some failures: errno, cleared before the call, tells them apart.
fn libproc(call: impl FnOnce() -> c_int) -> io::Result<usize> {
    // SAFETY: __error returns this thread's errno slot, valid for the thread's life.
    unsafe { *libc::__error() = 0 };
    let n = call();
    let err = io::Error::last_os_error();
    match usize::try_from(n) {
        Ok(n) if n > 0 || err.raw_os_error() == Some(0) => Ok(n),
        _ => Err(err),
    }
}

/// `proc_pidinfo` of `flavor` into `buf`; an empty `buf` is passed as a null pointer, which asks
/// for the size the answer needs.
fn pidinfo<T: Plain>(pid: i32, flavor: c_int, arg: u64, buf: &mut [T]) -> io::Result<usize> {
    let size = c_int::try_from(size_of_val(buf)).map_err(|_| invalid("proc_pidinfo buffer"))?;
    let p = if buf.is_empty() {
        ptr::null_mut()
    } else {
        buf.as_mut_ptr().cast()
    };
    // SAFETY: p is null (a size query) or buf's live, exclusively borrowed memory of size bytes,
    // the most the kernel writes, and every bit pattern is a valid T (Plain).
    libproc(|| unsafe { libc::proc_pidinfo(pid, flavor, arg, p, size) })
}

/// `proc_pid_rusage` of flavor 4 or 6 into `buf`.
fn rusage(pid: i32, flavor: c_int, buf: &mut RusageBuf) -> io::Result<()> {
    // SAFETY: buf is live and exclusively borrowed, 976 bytes of integers; flavor 6, the largest
    // asked for, writes 464 of them.
    libproc(|| unsafe { libc::proc_pid_rusage(pid, flavor, ptr::from_mut(buf).cast()) })?;
    Ok(())
}

/// Whether the running kernel's flavor 6 carries `ri_page_wait_time_mach`: Darwin 27 and later.
/// Earlier kernels that know flavor 6 leave that word reserved. Read once.
fn page_wait() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        let mut release = [0u8; 32];
        let n = sysctl(c"kern.osrelease", &mut release).unwrap_or(0);
        let major = release
            .get(..n)
            .unwrap_or_default()
            .split(|&b| b == b'.')
            .next()
            .unwrap_or_default();
        std::str::from_utf8(major)
            .ok()
            .and_then(|m| m.parse::<u32>().ok())
            .is_some_and(|m| m >= 27)
    })
}

/// Reads pid's footprint and CPU times with one libproc `proc_pid_rusage`: flavor 6 where the
/// running system's carries page wait, 4 elsewhere. A pid that is gone (ESRCH) or not this user's
/// (EPERM) is an error, never zeros. macOS's footprint has no shared part.
pub fn proc_usage(pid: i32) -> io::Result<ProcUsage> {
    proc_usage_and_resident(pid).map(|(usage, _)| usage)
}

/// `proc_usage` and pid's resident size in KiB (`ri_resident_size`), from the same one call.
pub fn proc_usage_and_resident(pid: i32) -> io::Result<(ProcUsage, u64)> {
    let (numer, denom) = timebase()?;
    let ns = |ticks: u64| {
        let ns = u128::from(ticks) * u128::from(numer) / u128::from(denom);
        u64::try_from(ns).unwrap_or(u64::MAX)
    };
    let has = page_wait();
    let mut buf = RusageBuf {
        info: RusageInfoV6([0; 58]),
        slack: [0; 64],
    };
    rusage(
        pid,
        if has { RUSAGE_INFO_V6 } else { RUSAGE_INFO_V4 },
        &mut buf,
    )?;
    let w = &buf.info.0;
    let usage = ProcUsage {
        footprint_kib: w[FOOTPRINT_AT] >> 10,
        shared_kib: 0,
        user_ns: ns(w[USER_AT]),
        sys_ns: ns(w[SYS_AT]),
        page_wait_ns: has.then(|| ns(w[PAGE_WAIT_AT])),
    };
    Ok((usage, w[RESIDENT_AT] >> 10))
}

/// `struct proc_bsdinfo` (sys/proc_info.h), the answer of `PROC_PIDTBSDINFO`, with MAXCOMLEN 16.
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(
    dead_code,
    reason = "the kernel's whole answer is declared; a reader reads its part"
)]
struct ProcBsdinfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; 16],
    /// Empty when the process registered no name.
    pbi_name: [u8; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}
const _: () = assert!(size_of::<ProcBsdinfo>() == 136);
const _: () =
    assert!(offset_of!(ProcBsdinfo, pbi_comm) == 48 && offset_of!(ProcBsdinfo, pbi_name) == 64);
// SAFETY: a #[repr(C)] struct of integers and byte arrays only.
unsafe impl Plain for ProcBsdinfo {}

/// `PROC_PIDTBSDINFO`'s argument: a live process alone, or also one that exited and is not reaped.
#[cfg(test)]
const LIVE: u64 = 0;
const OR_ZOMBIE: u64 = 1;

/// pid's `struct proc_bsdinfo`, read whole through `proc_pidinfo(PROC_PIDTBSDINFO)`; a shorter
/// answer is an error.
fn bsdinfo(pid: i32, which: u64) -> io::Result<ProcBsdinfo> {
    let mut info = [ProcBsdinfo::default()];
    if pidinfo(pid, libc::PROC_PIDTBSDINFO, which, &mut info)? != size_of::<ProcBsdinfo>() {
        return Err(invalid("short BSD info answer"));
    }
    let [info] = info;
    Ok(info)
}

/// `b` up to its first NUL.
fn cut(b: &[u8]) -> &[u8] {
    b.split(|&c| c == 0).next().unwrap_or_default()
}

/// Writes pid's executable path into `buf` with libproc's `proc_pidpath` and returns its length.
/// libproc refuses a buffer shorter than 1,024 bytes and uses no more than 4,096 of it; an empty
/// path is an error.
pub fn proc_path(pid: i32, buf: &mut [u8]) -> io::Result<Option<usize>> {
    let len = buf.len().min(4096);
    let buf = buf.get_mut(..len).unwrap_or_default();
    let size = u32::try_from(buf.len()).map_err(|_| invalid("path buffer"))?;
    // SAFETY: buf is live and exclusively borrowed for size bytes, the most libproc writes.
    let n = libproc(|| unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), size) })?;
    if n == 0 {
        return Err(invalid("no executable path"));
    }
    Ok(Some(n.min(buf.len())))
}

/// `PROC_PIDCOALITIONINFO`'s answer, absent from the public SDK headers: `uint64_t
/// coalition_id[2]` (resource, jetsam) and three reserved words.
#[repr(C)]
#[derive(Clone, Copy)]
struct CoalitionInfo {
    coalition_id: [u64; 2],
    _reserved: [u64; 3],
}
const _: () = assert!(size_of::<CoalitionInfo>() == 40);
// SAFETY: #[repr(C)], fields arrays of u64 only.
unsafe impl Plain for CoalitionInfo {}
// SAFETY: libc's #[repr(C)] struct of two fields, `proc_fd: i32` and `proc_fdtype: u32`.
unsafe impl Plain for libc::proc_fdinfo {}

/// pid's resource coalition. An answer shorter than the full 40 bytes is an error: it leaves the
/// ids 0, which would put every process in coalition 0.
pub fn proc_coalition(pid: i32) -> io::Result<Option<u64>> {
    const PROC_PIDCOALITIONINFO: c_int = 20;
    let mut info = [CoalitionInfo {
        coalition_id: [0; 2],
        _reserved: [0; 3],
    }];
    if pidinfo(pid, PROC_PIDCOALITIONINFO, 0, &mut info)? != size_of::<CoalitionInfo>() {
        return Err(invalid("short coalition answer"));
    }
    let [
        CoalitionInfo {
            coalition_id: [resource, _],
            ..
        },
    ] = info;
    Ok(Some(resource))
}

/// The part of `struct socket_fdinfo` (sys/proc_info.h) read: `psi.soi_kind` and
/// `psi.soi_proto.pri_un.unsi_caddr`, the `struct sockaddr_un` a unix socket is connected to.
#[repr(C)]
struct SocketFdInfo {
    _a: [u8; 256],
    soi_kind: i32,
    _b: [u8; 275],
    unsi_caddr: [u8; 106],
    _c: [u8; 151],
}
const _: () = assert!(size_of::<SocketFdInfo>() == 792);
const _: () = assert!(
    offset_of!(SocketFdInfo, soi_kind) == 256 && offset_of!(SocketFdInfo, unsi_caddr) == 535
);

/// The last element of the path in a `struct sockaddr_un`: `sun_len`, `sun_family`, then
/// `sun_path`, NUL-terminated.
fn peer_base(sun: &[u8; 106]) -> &[u8] {
    let path = sun
        .get(2..)
        .unwrap_or_default()
        .split(|&b| b == 0)
        .next()
        .unwrap_or_default();
    path.rsplit(|&b| b == b'/').next().unwrap_or_default()
}

/// Reports whether pid holds a unix socket connected to a path whose last element is `basename`.
/// A descriptor opened or closed between the listing and its read may be missed: the caller's
/// next scan sees it.
pub fn holds_unix_socket_to(pid: i32, basename: &[u8]) -> io::Result<bool> {
    const PROC_PIDLISTFDS: c_int = 1;
    const PROX_FDTYPE_SOCKET: u32 = 2;
    const PROC_PIDFDSOCKETINFO: c_int = 3;
    const SOCKINFO_UN: i32 = 3;
    const FDINFO_SIZE: usize = size_of::<libc::proc_fdinfo>();
    let need = pidinfo::<libc::proc_fdinfo>(pid, PROC_PIDLISTFDS, 0, &mut [])?;
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        need / FDINFO_SIZE
    ];
    let got = pidinfo(pid, PROC_PIDLISTFDS, 0, &mut fds)? / FDINFO_SIZE;
    let mut s = SocketFdInfo {
        _a: [0; 256],
        soi_kind: 0,
        _b: [0; 275],
        unsi_caddr: [0; 106],
        _c: [0; 151],
    };
    for fd in fds
        .iter()
        .take(got)
        .filter(|fd| fd.proc_fdtype == PROX_FDTYPE_SOCKET)
    {
        // SAFETY: s is live and exclusively borrowed, 792 bytes of integers, the size passed and
        // the most the kernel writes.
        let n = libproc(|| unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDSOCKETINFO,
                ptr::from_mut(&mut s).cast(),
                792,
            )
        });
        if n.is_ok_and(|n| n >= 792)
            && s.soi_kind == SOCKINFO_UN
            && peer_base(&s.unsi_caddr) == basename
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::{Command, Stdio};

    use super::*;
    use crate::host::wall_ns;

    fn pid(child: &std::process::Child) -> i32 {
        i32::try_from(child.id()).expect("a pid fits i32")
    }

    #[test]
    fn the_table_holds_this_process_and_a_child_started_now() {
        let me = i32::try_from(std::process::id()).expect("a pid fits i32");
        let before = wall_ns();
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let mut table = ProcTable::new();
        let entries = table.refresh().expect("listing");
        let this = entries
            .iter()
            .find(|e| e.pid == me)
            .expect("this process is listed");
        let parent = i32::try_from(std::os::unix::process::parent_id()).expect("a pid fits i32");
        assert_eq!(this.ppid, parent);
        assert_eq!(this.uid, rustix::process::getuid().as_raw());
        let kid = entries
            .iter()
            .find(|e| e.pid == pid(&child))
            .expect("the child is listed");
        assert_eq!(kid.ppid, me);
        assert!(
            (kid.start_ns - before).abs() < 1_000_000_000,
            "start {} vs {before}",
            kid.start_ns
        );
        assert_eq!(&kid.name[..usize::from(kid.name_len)], b"sleep");
        let cap = table.raw.capacity();
        table.refresh().expect("second listing");
        assert_eq!(table.raw.capacity(), cap, "a steady table reallocated");
        child.kill().expect("kill");
        child.wait().expect("wait");
    }

    // A worker can leave its parent's group without leaving the command's tree.
    // Mutation: stop after listing root's children and the grandchild disappears.
    #[test]
    fn scoped_listing_follows_a_worker_into_another_group() {
        use std::os::unix::process::CommandExt;

        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 30 & worker=$!; echo $worker; read done; kill $worker; wait",
            ])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn shell");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut line)
            .expect("worker pid");
        let worker: i32 = line.trim().parse().expect("worker pid");
        let me = std::process::id().cast_signed();
        let entries = command_tree(me, usize::MAX);
        drop(child.stdin.take());
        child.wait().expect("wait");
        let entries = entries.expect("listing");
        assert!(
            entries
                .iter()
                .any(|e| e.pid == worker && e.ppid == pid(&child))
        );
        assert!(entries.iter().any(|e| e.pid == pid(&child) && e.ppid == me));
    }

    /// A sleep that never reaps its exited child: the walk gives the rows the whole table gives,
    /// the exited child's among them, whose CPU time still counts; and a tree larger than asked for
    /// is an error. Mutations: read BSD info without zombies (argument 0), and the child is missing;
    /// drop the size check, and the walk of 2 under a limit of 1 succeeds.
    #[test]
    fn the_walk_gives_the_tables_rows_an_unreaped_child_included() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "/usr/bin/true & exec sleep 30"])
            .spawn()
            .expect("spawn shell");
        let root = pid(&child);
        let row = |e: &ProcEntry| (e.pid, e.ppid, e.uid, e.start_ns, e.name, e.name_len);
        let mut table = ProcTable::new();
        let mut got = (Vec::new(), Vec::new());
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let all = table.refresh().expect("listing");
            let of = all.iter().filter(|e| e.pid == root || e.ppid == root);
            let mut listed: Vec<_> = of.map(row).collect();
            let walk = command_tree(root, 2).expect("walk");
            let mut walked: Vec<_> = walk.iter().map(row).collect();
            listed.sort_unstable();
            walked.sort_unstable();
            got = (walked, listed);
            // The child has exited once it has no BSD info but its zombie's.
            let gone = |e: &ProcEntry| e.ppid == root && bsdinfo(e.pid, LIVE).is_err();
            if all.iter().any(gone) {
                break;
            }
        }
        let over = command_tree(root, 1);
        child.kill().expect("kill");
        child.wait().expect("wait");
        assert_eq!(got.1.len(), 2, "sleep and its exited child: {:?}", got.1);
        assert_eq!(got.0, got.1);
        assert!(
            over.is_err(),
            "a limit of 1 gave {} rows",
            over.unwrap().len()
        );
    }

    const CHILD_ENV: &str = "ROBOSLED_SYS_TEST_TOUCH_64_MIB";
    const TOUCHED: &str = "robosled-sys-touched-64-mib";

    /// The child of `a_child_that_touches_64_mib_has_that_footprint_and_resident_size`; a no-op in
    /// the suite.
    #[test]
    fn touch_64_mib_child() {
        if std::env::var_os(CHILD_ENV).is_none() {
            return;
        }
        let held = vec![1u8; 64 << 20];
        println!("{TOUCHED}");
        let _ = std::io::stdin().read(&mut [0u8; 1]);
        std::hint::black_box(&held);
    }

    /// Runs this test binary as `touch_64_mib_child`, and returns what `read` reads of its pid
    /// once it has touched its memory. The child ends when its stdin closes.
    fn with_touching_child<T>(read: impl FnOnce(i32) -> T) -> T {
        let exe = std::env::current_exe().expect("test binary");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "proc_darwin::tests::touch_64_mib_child",
                "--nocapture",
            ])
            .args(["--test-threads=1"])
            .env(CHILD_ENV, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn the child");
        let mut out = BufReader::new(child.stdout.take().expect("stdout"));
        let touched = out
            .by_ref()
            .lines()
            .map_while(Result::ok)
            .any(|l| l.contains(TOUCHED));
        let got = read(pid(&child));
        drop(child.stdin.take());
        let _ = out.read_to_end(&mut Vec::new());
        child.wait().expect("wait");
        assert!(touched, "the child did not touch its memory");
        got
    }

    // Mutations: read the footprint from the next word (ri_proc_start_abstime): far above 1 GiB.
    // Read the resident size from the word before (ri_wired_size): it reads far below the 64 MiB
    // the child touched.
    #[test]
    fn a_child_that_touches_64_mib_has_that_footprint_and_resident_size() {
        let usage = with_touching_child(proc_usage_and_resident);
        let (usage, resident_kib) = usage.expect("usage of a live child");
        assert!(resident_kib >= 64 << 10, "resident {resident_kib} KiB");
        assert!(resident_kib < 1 << 20, "resident {resident_kib} KiB");
        assert!(
            usage.footprint_kib >= 64 << 10,
            "footprint {} KiB",
            usage.footprint_kib
        );
        assert!(
            usage.footprint_kib < 1 << 20,
            "footprint {} KiB",
            usage.footprint_kib
        );
        assert!(usage.user_ns > 0);
        eprintln!(
            "64 MiB child: page wait {:?} ns, sys {} ns",
            usage.page_wait_ns, usage.sys_ns
        );
    }

    // Mutation: answer zeros for a pid that is gone.
    #[test]
    fn the_usage_of_a_reaped_pid_or_another_users_is_an_error() {
        let mut child = Command::new("/usr/bin/true").spawn().expect("spawn true");
        let gone = pid(&child);
        child.wait().expect("wait");
        let err = proc_usage(gone).err().expect("a reaped pid is an error");
        assert_eq!(err.raw_os_error(), Some(libc::ESRCH));
        // Root may read launchd's.
        if !rustix::process::geteuid().is_root() {
            let err = proc_usage(1).err().expect("launchd's usage is an error");
            assert_eq!(err.raw_os_error(), Some(libc::EPERM));
        }
    }

    // Mutation: declare flavor 6 one word shorter (57 words, 456 bytes): its last word lands in the
    // slack.
    #[test]
    fn the_kernel_writes_flavor_6_to_its_declared_end_and_no_further() {
        const SENTINEL: u64 = 0xa5a5_a5a5_a5a5_a5a5;
        let mut buf = RusageBuf {
            info: RusageInfoV6([SENTINEL; 58]),
            slack: [SENTINEL; 64],
        };
        let me = i32::try_from(std::process::id()).expect("a pid fits i32");
        rusage(me, 6, &mut buf).expect("rusage of this process");
        assert!(
            buf.info.0.iter().all(|&w| w != SENTINEL),
            "the kernel wrote less than flavor 6"
        );
        assert!(
            buf.slack.iter().all(|&w| w == SENTINEL),
            "the kernel wrote past flavor 6"
        );
    }

    #[test]
    fn this_process_has_a_path_and_a_coalition() {
        let me = i32::try_from(std::process::id()).expect("a pid fits i32");
        let mut buf = [0u8; 4096];
        let n = proc_path(me, &mut buf)
            .expect("path")
            .expect("macOS has the call");
        let exe = std::env::current_exe().expect("test binary");
        assert_eq!(&buf[..n], exe.as_os_str().as_encoded_bytes());
        assert!(
            proc_coalition(me)
                .expect("coalition")
                .is_some_and(|id| id > 0)
        );
        assert!(
            proc_path(me, &mut [0u8; 64]).is_err(),
            "libproc refuses a short buffer"
        );
    }

    // Mutation: read the socket's own address (unsi_addr) instead of its peer's: the listener alone
    // then counts.
    #[test]
    fn a_socket_connected_to_the_path_is_found_and_a_listener_is_not() {
        let me = i32::try_from(std::process::id()).expect("a pid fits i32");
        let dir = std::env::temp_dir().join(format!("robosled-sys-sock-{me}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).expect("temp dir");
        let path = dir.join("peer-test.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let alone = holds_unix_socket_to(me, b"peer-test.sock").expect("scan");
        let stream = UnixStream::connect(&path).expect("connect");
        let connected = holds_unix_socket_to(me, b"peer-test.sock").expect("scan");
        let other = holds_unix_socket_to(me, b"docker.sock").expect("scan");
        drop((stream, listener));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!alone, "a listener is no connection");
        assert!(connected, "the connected socket is not found");
        assert!(!other);
    }
}
