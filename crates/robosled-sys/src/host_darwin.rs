//! The machine's readings and clocks on macOS: Mach host statistics, sysctl and clock_gettime.

use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::ptr;
use std::sync::OnceLock;

use crate::host::{CpuTicks, HostCounters, TelemetryReadings, VmParts};

/// Mach's `kern_return_t`: 32 bits on every macOS.
type KernReturn = i32;

/// `struct mach_timebase_info` (mach/mach_time.h): a Mach tick is `numer / denom` ns.
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}
const _: () = assert!(size_of::<Timebase>() == 8);

/// The first `HOST_VM_INFO64_REV1_COUNT` (38) 32-bit words of `struct vm_statistics64`
/// (mach/vm_statistics.h), which every macOS fills: the fields read, the rest padding.
#[repr(C)]
struct VmStatistics64Rev1 {
    free_count: u32,
    _active_inactive: [u32; 2],
    wire_count: u32,
    _zero_fill_to_pageouts: [u64; 4],
    faults: u64,
    _cow_faults_to_purges: [u64; 4],
    purgeable_count: u32,
    speculative_count: u32,
    decompressions: u64,
    _compressions: u64,
    swapins: u64,
    _swapouts: u64,
    compressor_page_count: u32,
    _throttled_count: u32,
    external_page_count: u32,
    internal_page_count: u32,
    _total_uncompressed_pages_in_compressor: u64,
}
const _: () = assert!(size_of::<VmStatistics64Rev1>() == 38 * 4);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, wire_count) == 3 * 4);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, faults) == 48);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, purgeable_count) == 22 * 4);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, swapins) == 112);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, compressor_page_count) == 32 * 4);
const _: () = assert!(std::mem::offset_of!(VmStatistics64Rev1, internal_page_count) == 35 * 4);

/// `struct xsw_usage` (sys/sysctl.h), the answer of `vm.swapusage`, in bytes.
#[repr(C)]
struct XswUsage {
    _xsu_total: u64,
    xsu_avail: u64,
    xsu_used: u64,
    _xsu_pagesize: u32,
    _xsu_encrypted: u32,
}
const _: () = assert!(size_of::<XswUsage>() == 32);

/// `struct loadavg` (sys/resource.h), the answer of `vm.loadavg`: fixed point over `fscale`.
#[repr(C)]
struct LoadAvg {
    ldavg: [u32; 3],
    fscale: i64,
}
const _: () = assert!(size_of::<LoadAvg>() == 24);

/// A type the kernel's bytes may be read into.
///
/// # Safety
///
/// Every bit pattern of its size is a valid value: integers, byte arrays and `#[repr(C)]` structs
/// of them.
pub(crate) unsafe trait Plain {}
// SAFETY: an array of bytes; every bit pattern is a valid value.
unsafe impl<const N: usize> Plain for [u8; N] {}
// SAFETY: an array of u32; every bit pattern is a valid value.
unsafe impl<const N: usize> Plain for [u32; N] {}
// SAFETY: #[repr(C)], fields u32, u64 and arrays of them only.
unsafe impl Plain for VmStatistics64Rev1 {}
// SAFETY: #[repr(C)], fields u64 and u32 only.
unsafe impl Plain for XswUsage {}
// SAFETY: #[repr(C)], fields [u32; 3] and i64 only.
unsafe impl Plain for LoadAvg {}

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> KernReturn;
    fn mach_timebase_info(info: *mut Timebase) -> KernReturn;
}

/// The volume that holds the swap files; swap grows into its free space.
const VM_VOLUME: &CStr = c"/System/Volumes/VM";

/// The host's Mach port, `mach_host_self()` taken once for the process's life: each call of it
/// adds a send right that nothing releases, so a port taken per reading would leak one per sample.
fn host_port() -> u32 {
    static PORT: OnceLock<u32> = OnceLock::new();
    // SAFETY: mach_host_self takes nothing and returns a port name; it has no preconditions.
    *PORT.get_or_init(|| unsafe { mach_host_self() })
}

/// `mach_timebase_info`, read once: the ticks of `proc_pid_rusage` are `numer / denom` ns.
pub(crate) fn timebase() -> io::Result<(u32, u32)> {
    static TIMEBASE: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    let tb = TIMEBASE.get_or_init(|| {
        let mut tb = Timebase { numer: 0, denom: 0 };
        // SAFETY: tb is a live, exclusively borrowed struct mach_timebase_info, which the call fills.
        let kr = unsafe { mach_timebase_info(&mut tb) };
        (kr == 0 && tb.denom != 0).then_some((tb.numer, tb.denom))
    });
    tb.ok_or_else(|| io::Error::other("mach_timebase_info failed"))
}

/// Reads sysctl `name` into `out` and returns the bytes the kernel wrote.
pub(crate) fn sysctl<T: Plain>(name: &CStr, out: &mut T) -> io::Result<usize> {
    let mut len = size_of::<T>();
    // SAFETY: name is NUL-terminated; out is live and exclusively borrowed for len bytes, which is
    // the most the kernel writes, and every bit pattern is a valid T (Plain).
    let r = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            ptr::from_mut(out).cast::<c_void>(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(len.min(size_of::<T>()))
}

/// A numeric sysctl of 4 or 8 bytes.
fn sysctl_num(name: &CStr) -> io::Result<u64> {
    let mut b = [0u8; 8];
    match sysctl(name, &mut b)? {
        4 => {
            let [b0, b1, b2, b3, ..] = b;
            Ok(u64::from(u32::from_ne_bytes([b0, b1, b2, b3])))
        }
        8 => Ok(u64::from_ne_bytes(b)),
        n => Err(invalid(&format!("sysctl {name:?}: {n} bytes"))),
    }
}

pub(crate) fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

/// Reads the paging counters of `host_statistics64`, `vm.swapusage` and the free space of the VM
/// volume.
pub fn host_counters() -> io::Result<HostCounters> {
    let v = vm_stats()?;
    let mut swap = XswUsage {
        _xsu_total: 0,
        xsu_avail: 0,
        xsu_used: 0,
        _xsu_pagesize: 0,
        _xsu_encrypted: 0,
    };
    if sysctl(c"vm.swapusage", &mut swap)? != size_of::<XswUsage>() {
        return Err(invalid("sysctl vm.swapusage: short answer"));
    }
    let fs = rustix::fs::statfs(VM_VOLUME)?;
    Ok(HostCounters {
        decompressions: v.decompressions,
        swapins: v.swapins,
        swap_used_kib: swap.xsu_used >> 10,
        swap_free_kib: swap.xsu_avail >> 10,
        vm_volume_free_kib: Some(fs.f_bavail.saturating_mul(u64::from(fs.f_bsize)) >> 10),
        mem_available_kib: None,
        psi_some_us: None,
    })
}

/// `host_statistics64` of `flavor` into `out`, a buffer of 32-bit words: the words written. The
/// kernel rate-limits each flavor across every process outside the platform: a read soon after a
/// burst of them gets a cached copy, about a second old.
fn host_stats<T: Plain>(flavor: i32, out: &mut T) -> io::Result<usize> {
    let mut count = (size_of::<T>() / 4) as u32;
    // SAFETY: out is live and exclusively borrowed for count 32-bit words; the kernel writes at most
    // count words and lowers count to what it wrote, and every bit pattern is a valid T (Plain).
    let kr =
        unsafe { host_statistics64(host_port(), flavor, ptr::from_mut(out).cast(), &mut count) };
    if kr != 0 {
        return Err(io::Error::other(format!(
            "host_statistics64 {flavor}: kern_return {kr}"
        )));
    }
    Ok(count as usize)
}

fn vm_stats() -> io::Result<VmStatistics64Rev1> {
    const HOST_VM_INFO64: i32 = 4;
    // SAFETY: a #[repr(C)] struct of integers, for which all zeroes is a valid value.
    let mut v: VmStatistics64Rev1 = unsafe { std::mem::zeroed() };
    if host_stats(HOST_VM_INFO64, &mut v)? != size_of::<VmStatistics64Rev1>() / 4 {
        return Err(invalid("HOST_VM_INFO64: short answer"));
    }
    Ok(v)
}

/// The load, CPU ticks and pages by kind that telemetry records, each where it reads.
pub fn telemetry_readings() -> TelemetryReadings {
    TelemetryReadings {
        load5_milli: loads_milli().ok().map(|(_, load5)| load5),
        cpu_ticks: cpu_ticks().ok(),
        psi_cpu_some_us: None,
        vm_parts: vm_parts().ok(),
        linux_parts: None,
    }
}

/// The CPU ticks since boot of `HOST_CPU_LOAD_INFO`: user, system, idle and nice, in that order.
fn cpu_ticks() -> io::Result<CpuTicks> {
    const HOST_CPU_LOAD_INFO: i32 = 3;
    let mut t = [0u32; 4];
    if host_stats(HOST_CPU_LOAD_INFO, &mut t)? != t.len() {
        return Err(invalid("HOST_CPU_LOAD_INFO: short answer"));
    }
    let [user, system, idle, nice] = t.map(u64::from);
    let busy = user + system + nice;
    Ok(CpuTicks {
        busy,
        total: busy + idle,
    })
}

/// The pages of `HOST_VM_INFO64` by kind, a read of their own, times the page size.
fn vm_parts() -> io::Result<VmParts> {
    let v = vm_stats()?;
    parts(&v)
}

fn parts(v: &VmStatistics64Rev1) -> io::Result<VmParts> {
    // SAFETY: _SC_PAGESIZE is a valid sysconf selector. libSystem knows the page size
    // even in a sandbox that denies access to vm.pagesize.
    let bytes = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if bytes < 1024 {
        return Err(invalid("sysconf _SC_PAGESIZE"));
    }
    let page_kib = (bytes as u64) >> 10;
    let kib = |pages: u32| u64::from(pages).saturating_mul(page_kib);
    Ok(VmParts {
        wired_kib: kib(v.wire_count),
        compressor_kib: kib(v.compressor_page_count),
        internal_kib: kib(v.internal_page_count),
        free_kib: kib(v.free_count),
        speculative_kib: kib(v.speculative_count),
        purgeable_kib: kib(v.purgeable_count),
        external_kib: kib(v.external_page_count),
    })
}

/// The memory the kernel can hand out without paging anything anonymous out: free, speculative,
/// purgeable and file-backed pageable pages, times the page size. A live reading needs no marker.
/// For a possibly cached Mach answer, include the cumulative fault count from the very same
/// snapshot so admission can detect reuse.
pub fn headroom_sample() -> io::Result<(u64, Option<u64>)> {
    match sysctl_headroom_kib() {
        Ok(kib) => Ok((kib, None)),
        Err(_) => {
            let v = vm_stats()?;
            Ok((mach_headroom(&parts(&v)?), Some(v.faults)))
        }
    }
}

fn mach_headroom(p: &VmParts) -> u64 {
    // HOST_VM_INFO64 already includes speculative pages in free_count.
    p.free_kib
        .saturating_add(p.purgeable_kib)
        .saturating_add(p.external_kib)
}

fn sysctl_headroom_kib() -> io::Result<u64> {
    let size = sysctl_num(c"vm.pagesize")?;
    let mut pages: u64 = 0;
    for name in [
        c"vm.page_free_count",
        c"vm.page_speculative_count",
        c"vm.page_purgeable_count",
        c"vm.page_pageable_external_count",
    ] {
        pages = pages.saturating_add(sysctl_num(name)?);
    }
    Ok(pages.saturating_mul(size) >> 10)
}

/// The machine's physical memory: `hw.memsize`.
pub fn mem_total_kib() -> io::Result<u64> {
    Ok(sysctl_num(c"hw.memsize")? >> 10)
}

/// The kernel's memory pressure level: 1 normal, 2 warning, 4 critical.
pub fn pressure_level() -> io::Result<u32> {
    u32::try_from(sysctl_num(c"kern.memorystatus_vm_pressure_level")?)
        .map_err(|_| invalid("pressure level"))
}

/// The 1-minute load average, in thousandths.
pub fn load1_milli() -> io::Result<u32> {
    loads_milli().map(|(load1, _)| load1)
}

/// The 1- and 5-minute load averages of `vm.loadavg`, in thousandths.
fn loads_milli() -> io::Result<(u32, u32)> {
    let mut l = LoadAvg {
        ldavg: [0; 3],
        fscale: 0,
    };
    let n = sysctl(c"vm.loadavg", &mut l)?;
    let scale = u64::try_from(l.fscale)
        .ok()
        .filter(|&s| s > 0 && n == size_of::<LoadAvg>());
    let milli = |load: u32| {
        scale
            .and_then(|s| u32::try_from(u64::from(load) * 1000 / s).ok())
            .ok_or_else(|| invalid("sysctl vm.loadavg"))
    };
    let [load1, load5, _] = l.ldavg;
    Ok((milli(load1)?, milli(load5)?))
}

/// The number of CPUs, `hw.ncpu`; 1 when it cannot be read.
pub fn ncpu() -> u32 {
    sysctl_num(c"hw.ncpu")
        .ok()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
        .unwrap_or(1)
}

/// `clock_gettime(id)` in ns; 0 for a clock the system does not have.
fn clock(id: libc::clockid_t) -> i64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: t is a live, exclusively borrowed timespec, which the call fills.
    if unsafe { libc::clock_gettime(id, &mut t) } != 0 {
        return 0;
    }
    t.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(t.tv_nsec)
}

fn clock_u64(id: libc::clockid_t) -> u64 {
    u64::try_from(clock(id)).unwrap_or(0)
}

/// The wall clock, in ns since the Unix epoch.
pub fn wall_ns() -> i64 {
    clock(libc::CLOCK_REALTIME)
}

/// The machine's awake time (`mach_absolute_time`), which does not count sleep.
pub fn mono_ns() -> u64 {
    clock_u64(libc::CLOCK_UPTIME_RAW)
}

/// The host clock, which counts the time the machine slept.
pub fn host_clock_ns() -> u64 {
    clock_u64(libc::CLOCK_MONOTONIC_RAW)
}

/// The LocalHostName of System Settings, `scutil --get LocalHostName`; `None` when it is not set or
/// cannot be read. The framework is loaded here and not linked, which would slow every start of the
/// program down.
pub(crate) fn local_host_name() -> Option<String> {
    type CopyName = unsafe extern "C" fn(*const c_void) -> *const c_void;
    type GetCString = unsafe extern "C" fn(*const c_void, *mut c_char, isize, u32) -> u8;
    type Release = unsafe extern "C" fn(*const c_void);
    const UTF8: u32 = 0x0800_0100;
    let path = c"/System/Library/Frameworks/SystemConfiguration.framework/SystemConfiguration";
    // SAFETY: the path is a C string; the handle is never closed, so its symbols stay valid.
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return None;
    }
    let symbol = |name: &CStr| {
        // SAFETY: `lib` is an open handle and `name` a C string.
        let at = unsafe { libc::dlsym(lib, name.as_ptr()) };
        (!at.is_null()).then_some(at)
    };
    let copy = symbol(c"SCDynamicStoreCopyLocalHostName")?;
    let get = symbol(c"CFStringGetCString")?;
    let release = symbol(c"CFRelease")?;
    // SAFETY: the types are those of SCDynamicStoreCopySpecific.h, CFString.h and CFBase.h.
    let (copy, get, release) = unsafe {
        (
            std::mem::transmute::<*mut c_void, CopyName>(copy),
            std::mem::transmute::<*mut c_void, GetCString>(get),
            std::mem::transmute::<*mut c_void, Release>(release),
        )
    };
    // SAFETY: a null store asks for a temporary one.
    let name = unsafe { copy(ptr::null()) };
    if name.is_null() {
        return None;
    }
    let mut buf = [0u8; 256];
    // SAFETY: `name` is a CFString this function owns, and `buf` is valid for the length passed.
    let got = unsafe { get(name, buf.as_mut_ptr().cast(), 256, UTF8) };
    // SAFETY: the copy above is released once and not used again.
    unsafe { release(name) };
    let text = CStr::from_bytes_until_nul(&buf).ok()?;
    (got != 0).then(|| text.to_str().ok().map(str::to_owned))?
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn mach_port_get_refs(task: u32, name: u32, right: u32, refs: *mut u32) -> i32;
    }

    /// The user references of this task's send right to the host port.
    fn host_port_refs() -> u32 {
        const MACH_PORT_RIGHT_SEND: u32 = 0;
        let mut refs = 0;
        // SAFETY: mach_task_self_ is set by libSystem before main; refs is a live u32 it writes.
        let kr = unsafe {
            mach_port_get_refs(
                mach_task_self_,
                host_port(),
                MACH_PORT_RIGHT_SEND,
                &mut refs,
            )
        };
        assert_eq!(kr, 0, "mach_port_get_refs");
        refs
    }

    // Mutation: add speculative_kib to free_kib a second time.
    #[test]
    fn mach_headroom_counts_speculative_pages_once() {
        let v = VmParts {
            wired_kib: 1024,
            compressor_kib: 512,
            internal_kib: 256,
            free_kib: 128,
            speculative_kib: 64,
            purgeable_kib: 32,
            external_kib: 16,
        };
        assert_eq!(mach_headroom(&v), 176);
    }

    #[test]
    fn each_reading_is_plausible_on_this_machine() {
        let total = mem_total_kib().expect("memory size");
        assert!(total >= 1 << 20, "total {total} KiB");
        let (headroom, _) = headroom_sample().expect("headroom");
        assert!(
            headroom > 0 && headroom < total,
            "headroom {headroom} KiB of {total}"
        );
        assert!([1, 2, 4].contains(&pressure_level().expect("pressure")));
        let ncpu = ncpu();
        assert!(ncpu >= 1);
        assert!(load1_milli().expect("load") < ncpu * 1000 * 100);
        let c = host_counters().expect("counters");
        assert_counters_hold(&c);
        assert!(c.swap_used_kib.saturating_add(c.swap_free_kib) < 1 << 40);
        assert!(c.vm_volume_free_kib.is_some_and(|f| f > 0));
        assert!(c.mem_available_kib.is_none() && c.psi_some_us.is_none());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970");
        let wall = wall_ns();
        assert!((wall - i64::try_from(now.as_nanos()).expect("fits")).abs() < 1_000_000_000);
        let (awake, host) = (mono_ns(), host_clock_ns());
        assert!(awake > 0 && host >= awake, "host {host} awake {awake}");
    }

    /// What holds on any machine, a fresh one that has compressed and swapped nothing included: a
    /// page is decompressed only after it was compressed and swapped in only after it was swapped
    /// out, the counters never go back, and the swap-ins are the swapper's own count where the
    /// system has that sysctl. A read later than `c` is never behind it.
    fn assert_counters_hold(c: &HostCounters) {
        let v = vm_stats().expect("HOST_VM_INFO64");
        assert!(
            c.decompressions <= v._compressions,
            "decompressions {} of {}",
            c.decompressions,
            v._compressions
        );
        assert!(
            c.swapins <= v._swapouts,
            "swap-ins {} of {}",
            c.swapins,
            v._swapouts
        );
        let later = host_counters().expect("counters");
        assert!(later.decompressions >= c.decompressions && later.swapins >= c.swapins);
        match sysctl_num(c"vm.compressor.swapper.swapins_total") {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
            // host_statistics64 may answer with a copy up to a second old: allow that second's growth.
            total => {
                let total = total.expect("sysctl");
                assert!(
                    c.swapins <= total && total - c.swapins <= total / 10 + (1 << 16),
                    "swap-ins {} of {total}",
                    c.swapins
                );
            }
        }
    }

    // Each count is read before and after the reading it is compared with, since the page cache of a
    // busy machine moves by more than the slack between two reads. Mutation: read inactive_count (the
    // word before wire_count) as wired: off by far more than a tenth, red.
    #[test]
    fn the_pages_by_kind_match_their_sysctls() {
        let kib = sysctl_num(c"vm.pagesize").expect("page size") >> 10;
        let names = [
            c"vm.page_wired_count",
            c"vm.page_pageable_internal_count",
            c"vm.page_pageable_external_count",
            c"vm.page_purgeable_count",
            c"vm.page_speculative_count",
        ];
        // A name this macOS does not have is skipped: macOS 15 has no vm.page_wired_count.
        let read = |name| match sysctl_num(name) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => None,
            pages => Some(pages.expect("sysctl") * kib),
        };
        let before = names.map(read);
        let r = telemetry_readings();
        let after = names.map(read);
        let p = r.vm_parts.expect("HOST_VM_INFO64");
        let got = [
            p.wired_kib,
            p.internal_kib,
            p.external_kib,
            p.purgeable_kib,
            p.speculative_kib,
        ];
        let mut compared = Vec::new();
        for (((name, got), a), b) in names.into_iter().zip(got).zip(before).zip(after) {
            let Some((a, b)) = a.zip(b) else { continue };
            let (low, high) = (a.min(b), a.max(b));
            let slack = high / 10 + (64 << 10);
            assert!(
                got + slack >= low && got <= high + slack,
                "{name:?}: {got} KiB, sysctl {a} KiB before and {b} KiB after"
            );
            compared.push(name);
        }
        // Every macOS this runs on has these two, so the test never passes with nothing compared.
        for name in [
            c"vm.page_pageable_internal_count",
            c"vm.page_pageable_external_count",
        ] {
            assert!(compared.contains(&name), "{name:?} not compared");
        }
        let total = mem_total_kib().expect("memory size");
        assert!(p.wired_kib > 0 && p.internal_kib > 0 && p.free_kib > 0);
        assert!(p.compressor_kib < total && p.free_kib < total);
        let load5 = r.load5_milli.expect("load5");
        assert!(load5 < ncpu() * 1000 * 100);
        assert!(r.psi_cpu_some_us.is_none() && r.linux_parts.is_none());
    }

    // The kernel rate-limits host_statistics64 across every process outside the platform: after a
    // burst of reads, by this test or any other process, it answers with a cached copy for about a
    // second, so two reads 200 ms apart can be equal. Read again every 250 ms of busy loop until the
    // copy moves, for at most 5 s.
    #[test]
    fn the_cpu_ticks_grow_over_a_busy_loop() {
        let before = telemetry_readings().cpu_ticks.expect("ticks");
        let start = std::time::Instant::now();
        let mut after = before;
        while after == before && start.elapsed() < std::time::Duration::from_secs(5) {
            let lap = std::time::Instant::now();
            while lap.elapsed() < std::time::Duration::from_millis(250) {
                std::hint::black_box(lap);
            }
            after = telemetry_readings().cpu_ticks.expect("ticks");
        }
        assert!(after.busy > before.busy, "{before:?} then {after:?}");
        assert!(after.total - before.total >= after.busy - before.busy);
        assert!(after.total > after.busy);
    }

    // Mutation: take the port per call (mach_host_self in host_counters): the count grows by 10,000.
    #[test]
    fn the_host_port_reference_count_is_flat_over_10000_reads() {
        host_counters().expect("counters");
        let before = host_port_refs();
        for _ in 0..10_000 {
            host_counters().expect("counters");
        }
        assert_eq!(host_port_refs(), before);
    }

    #[test]
    fn the_host_clock_never_goes_back() {
        let mut last = host_clock_ns();
        for _ in 0..1_000 {
            let now = host_clock_ns();
            assert!(now >= last, "{now} after {last}");
            last = now;
        }
    }
}
