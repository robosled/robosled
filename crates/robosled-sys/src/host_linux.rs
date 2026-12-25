//! The machine's memory readings and clocks on Linux, from `/proc` read as bytes.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};

use crate::host::{CpuTicks, HostCounters, LinuxParts, TelemetryReadings};
use crate::proc_linux::{fields, invalid, kib_field, lines, parse_num};

const MEMINFO: &str = "/proc/meminfo";
const PSI: &str = "/proc/pressure/memory";
const PSI_CPU: &str = "/proc/pressure/cpu";
/// Where the host of a virtual machine leaves its own memory figures (PROTOCOL.md section 5.1).
const HOST_MEMORY: &str = "/run/robosled/host-memory";
/// The age past which those figures are not used.
const HOST_FRESH: Duration = Duration::from_secs(180);

/// Reads `pswpin` of `/proc/vmstat`, the swap and `MemAvailable` of `/proc/meminfo` and, where the
/// kernel reports it, the stall of `/proc/pressure/memory`.
pub fn host_counters() -> io::Result<HostCounters> {
    let vmstat = fs::read("/proc/vmstat")?;
    let meminfo = fs::read(MEMINFO)?;
    // A kernel without pressure stall information has no such file; one booted with psi=0 fails
    // the read with EOPNOTSUPP.
    let psi = fs::read(PSI).ok();
    counters_from(&meminfo, &vmstat, psi.as_deref())
}

/// The counters from the text of `/proc/meminfo`, `/proc/vmstat` and `/proc/pressure/memory`.
/// Linux counts no decompressions and has no VM volume.
fn counters_from(meminfo: &[u8], vmstat: &[u8], psi: Option<&[u8]>) -> io::Result<HostCounters> {
    let swapins =
        vmstat_field(vmstat, b"pswpin").ok_or_else(|| invalid("/proc/vmstat: no pswpin"))?;
    let (Some(total), Some(free)) = (
        kib_field(meminfo, b"SwapTotal"),
        kib_field(meminfo, b"SwapFree"),
    ) else {
        return Err(invalid("/proc/meminfo: no SwapTotal or SwapFree in kB"));
    };
    Ok(HostCounters {
        decompressions: 0,
        swapins,
        swap_used_kib: total.saturating_sub(free),
        swap_free_kib: free,
        vm_volume_free_kib: None,
        mem_available_kib: kib_field(meminfo, b"MemAvailable"),
        psi_some_us: psi.and_then(|text| psi_total(text, b"some")),
    })
}

/// `MemAvailable` of `/proc/meminfo`, or less where the host's figures say so. The room under a
/// cgroup's limit is not read here.
pub fn headroom_kib() -> io::Result<u64> {
    let available = meminfo_field(b"MemAvailable")?;
    let Ok(total) = meminfo_field(b"MemTotal") else {
        return Ok(available);
    };
    let host = host_figures(Path::new(HOST_MEMORY), total);
    Ok(host.map_or(available, |h| h.headroom_kib(total, available)))
}

/// `MemTotal` of `/proc/meminfo`, or the host's memory where its figures are given: the machine's
/// memory, never a cgroup's limit.
pub fn mem_total_kib() -> io::Result<u64> {
    let total = meminfo_field(b"MemTotal")?;
    Ok(host_figures(Path::new(HOST_MEMORY), total).map_or(total, |h| h.total_kib))
}

/// The memory of this virtual machine's host, and what the host uses outside this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostFigures {
    total_kib: u64,
    used_kib: u64,
}

impl HostFigures {
    /// What the host can still give this machine of `total` with `available`: the host's memory
    /// less its own use and this machine's, and never more than `available`.
    fn headroom_kib(self, total: u64, available: u64) -> u64 {
        let guest = total.saturating_sub(available);
        let left = self.total_kib - self.used_kib;
        available.min(left.saturating_sub(guest))
    }
}

/// The host's figures in the file at `path`, for a machine of `total` KiB; `None` when they are
/// missing, malformed, impossible, more than `HOST_FRESH` old or from the future. It never waits
/// on a FIFO, and reads at most 4 KiB.
///
/// Another local user cannot hold back this user's queue with it; its anchor is `/run`, which that
/// user cannot write because only the superuser can. A wrong figure never raises the headroom.
fn host_figures(path: &Path, total: u64) -> Option<HostFigures> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let age = file.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    let mut text = Vec::new();
    file.take(4096).read_to_end(&mut text).ok()?;
    let host = HostFigures {
        total_kib: kib_field(&text, b"HostTotal")?,
        used_kib: kib_field(&text, b"HostUsed")?,
    };
    let possible = host.total_kib >= total && host.used_kib <= host.total_kib;
    (possible && age <= HOST_FRESH).then_some(host)
}

fn meminfo_field(key: &'static [u8]) -> io::Result<u64> {
    kib_field(&fs::read(MEMINFO)?, key)
        .ok_or_else(|| invalid("/proc/meminfo: a reading is missing or not in kB"))
}

/// A Linux kernel has no pressure level: 0.
pub fn pressure_level() -> io::Result<u32> {
    Ok(0)
}

/// The 1-minute load average of `/proc/loadavg`, in thousandths.
pub fn load1_milli() -> io::Result<u32> {
    load_milli_from(&fs::read("/proc/loadavg")?, 0)
        .ok_or_else(|| invalid("/proc/loadavg: no 1-minute load"))
}

/// The 5-minute load, the CPU ticks of `/proc/stat`, the stall of `/proc/pressure/cpu` and the
/// memory by part, each where it reads. The parts are a read of their own, after the counters'.
pub fn telemetry_readings() -> TelemetryReadings {
    let read = |path: &str| fs::read(path).ok();
    let (vmstat, psi) = (read("/proc/vmstat"), read(PSI));
    TelemetryReadings {
        linux_parts: read(MEMINFO)
            .and_then(|meminfo| linux_parts(&meminfo, vmstat.as_deref(), psi.as_deref())),
        load5_milli: read("/proc/loadavg").and_then(|text| load_milli_from(&text, 1)),
        cpu_ticks: read("/proc/stat").and_then(|text| cpu_ticks_from(&text)),
        psi_cpu_some_us: read(PSI_CPU).and_then(|text| psi_total(&text, b"some")),
        vm_parts: None,
    }
}

/// The CPUs this process may run on: the size of its affinity mask, at least 1.
pub fn ncpu() -> u32 {
    // SAFETY: cpu_set_t is a plain bit array, for which all zeroes is the empty set.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: the kernel writes at most the size passed, which is the size of `set`, a local that
    // outlives the call; pid 0 is the calling thread.
    if unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) } != 0 {
        return 1;
    }
    // SAFETY: CPU_COUNT only reads the set it is given, which the call above filled.
    u32::try_from(unsafe { libc::CPU_COUNT(&set) })
        .unwrap_or(1)
        .max(1)
}

pub fn wall_ns() -> i64 {
    clock_ns(ClockId::Realtime)
}

/// `CLOCK_MONOTONIC`, which stops while the machine sleeps.
pub fn mono_ns() -> u64 {
    u64::try_from(clock_ns(ClockId::Monotonic)).unwrap_or(0)
}

/// `CLOCK_BOOTTIME`, which counts the time the machine slept.
pub fn host_clock_ns() -> u64 {
    u64::try_from(clock_ns(ClockId::Boottime)).unwrap_or(0)
}

fn clock_ns(id: ClockId) -> i64 {
    let ts = clock_gettime(id);
    ts.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec)
}

/// The value of `key` in the text of `/proc/vmstat`, whose lines are a name and a number.
fn vmstat_field(text: &[u8], key: &[u8]) -> Option<u64> {
    lines(text)
        .find_map(|line| {
            let mut f = fields(line);
            match (f.next(), f.next(), f.next()) {
                (Some(k), Some(v), None) if k == key => Some(parse_num(v)),
                _ => None,
            }
        })
        .flatten()
}

/// The `total=` of the line of a `/proc/pressure/` file's text that starts with `kind` (`some` or
/// `full`), in µs.
fn psi_total(text: &[u8], kind: &[u8]) -> Option<u64> {
    lines(text)
        .find_map(|line| {
            let mut f = fields(line);
            if f.next() != Some(kind) {
                return None;
            }
            f.find_map(|kv| kv.strip_prefix(b"total="))
        })
        .and_then(parse_num)
}

/// Field `n` of `/proc/loadavg`'s text, a decimal such as `2.07`, in thousandths: 2070.
fn load_milli_from(text: &[u8], n: usize) -> Option<u32> {
    let mut parts = fields(text).nth(n)?.splitn(2, |&b| b == b'.');
    let mut milli = parse_num::<u32>(parts.next()?)?.checked_mul(1000)?;
    let frac = parts.next().unwrap_or_default();
    if !frac.iter().all(u8::is_ascii_digit) {
        return None;
    }
    for (&digit, scale) in frac.iter().zip([100, 10, 1]) {
        milli = milli.checked_add(u32::from(digit - b'0') * scale)?;
    }
    Some(milli)
}

/// The parts of `/proc/meminfo`'s text, with `oom_kill` of `/proc/vmstat`'s and the `full` stall of
/// `/proc/pressure/memory`'s; None when meminfo gives none of the parts.
fn linux_parts(meminfo: &[u8], vmstat: Option<&[u8]>, psi: Option<&[u8]>) -> Option<LinuxParts> {
    let keys: [&[u8]; 6] = [
        b"AnonPages",
        b"Shmem",
        b"Slab",
        b"SReclaimable",
        b"PageTables",
        b"Zswap",
    ];
    let kib = keys.map(|key| kib_field(meminfo, key));
    if kib.iter().all(Option::is_none) {
        return None;
    }
    let [
        anon_pages_kib,
        shmem_kib,
        slab_kib,
        sreclaimable_kib,
        page_tables_kib,
        zswap_kib,
    ] = kib;
    Some(LinuxParts {
        anon_pages_kib,
        shmem_kib,
        slab_kib,
        sreclaimable_kib,
        page_tables_kib,
        zswap_kib,
        oom_kill: vmstat.and_then(|text| vmstat_field(text, b"oom_kill")),
        psi_full_us: psi.and_then(|text| psi_total(text, b"full")),
    })
}

/// The CPU ticks since boot of `/proc/stat`'s aggregate `cpu` line: busy is user, nice and system;
/// the total adds idle, iowait, irq, softirq and steal (guest time is already in user). None
/// without those eight fields.
fn cpu_ticks_from(stat: &[u8]) -> Option<CpuTicks> {
    let line = lines(stat).find(|l| fields(l).next() == Some(b"cpu".as_slice()))?;
    let mut f = fields(line).skip(1);
    let mut ticks = [0u64; 8];
    for t in &mut ticks {
        *t = parse_num(f.next()?)?;
    }
    let [user, nice, system, ..] = ticks;
    Some(CpuTicks {
        busy: user.checked_add(nice)?.checked_add(system)?,
        total: ticks.iter().try_fold(0u64, |sum, &t| sum.checked_add(t))?,
    })
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    const MEMINFO_TEXT: &[u8] = b"MemTotal:       16303428 kB\nMemFree:         1032820 kB\n\
        MemAvailable:    9876544 kB\nSwapCached:            0 kB\nSwapTotal:       4194300 kB\n\
        SwapFree:        4000000 kB\nHugePages_Total:       0\n";
    const VMSTAT_TEXT: &[u8] = b"nr_free_pages 258205\npswpin 4242\npswpout 99\n";
    const PSI_TEXT: &[u8] = b"some avg10=0.00 avg60=0.12 avg300=0.05 total=123456\n\
        full avg10=0.00 avg60=0.10 avg300=0.04 total=98765\n";

    // Mutation: read the `full` line for psi_some_us → 98765, red.
    #[test]
    fn the_counters_parse_from_their_text() {
        let c =
            counters_from(MEMINFO_TEXT, VMSTAT_TEXT, Some(PSI_TEXT)).expect("the fixtures parse");
        assert_eq!(
            (
                c.decompressions,
                c.swapins,
                c.swap_used_kib,
                c.swap_free_kib
            ),
            (0, 4242, 194_300, 4_000_000)
        );
        assert_eq!(
            (c.vm_volume_free_kib, c.mem_available_kib, c.psi_some_us),
            (None, Some(9_876_544), Some(123_456))
        );
        let no_psi =
            counters_from(MEMINFO_TEXT, VMSTAT_TEXT, None).expect("parses without pressure");
        assert_eq!(no_psi.psi_some_us, None);
        let full_only = b"full avg10=0.00 avg60=0.00 avg300=0.00 total=1\n";
        assert_eq!(
            counters_from(MEMINFO_TEXT, VMSTAT_TEXT, Some(full_only))
                .expect("parses")
                .psi_some_us,
            None
        );
        assert!(counters_from(MEMINFO_TEXT, b"pswpout 1\n", None).is_err());
        assert!(counters_from(b"MemTotal: 1 kB\n", VMSTAT_TEXT, None).is_err());
        assert_eq!(kib_field(MEMINFO_TEXT, b"MemTotal"), Some(16_303_428));
        assert_eq!(kib_field(MEMINFO_TEXT, b"HugePages_Total"), None);
    }

    // Mutation: scale the fraction's first digit by 10 → 2007 for 2.07, red.
    #[test]
    fn the_load_reads_in_thousandths() {
        assert_eq!(
            load_milli_from(b"2.07 1.50 1.00 3/700 999\n", 0),
            Some(2070)
        );
        assert_eq!(
            load_milli_from(b"2.07 1.50 1.00 3/700 999\n", 1),
            Some(1500)
        );
        assert_eq!(load_milli_from(b"0.5 0.1 0.1 1/1 1\n", 0), Some(500));
        assert_eq!(load_milli_from(b"12 0 0 1/1 1\n", 0), Some(12_000));
        assert_eq!(load_milli_from(b"1.2x 0 0\n", 0), None);
        assert_eq!(load_milli_from(b"0.10\n", 1), None);
        assert_eq!(load_milli_from(b"", 0), None);
    }

    // Mutation: sum seven fields, leaving out steal → total 22820, red.
    #[test]
    fn the_cpu_ticks_run_through_steal() {
        let stat = b"cpu  4705 150 1120 16250 520 30 45 7 3 1\ncpu0 1 2 3 4 5 6 7 8 9 10\n";
        let want = CpuTicks {
            busy: 5975,
            total: 22_827,
        };
        assert_eq!(cpu_ticks_from(stat), Some(want));
        assert_eq!(
            cpu_ticks_from(b"cpu  4705 150 1120 16250 520 30 45\n"),
            None
        );
        assert_eq!(
            cpu_ticks_from(b"cpu0 4705 150 1120 16250 520 30 45 7\n"),
            None
        );
        assert_eq!(cpu_ticks_from(b"cpu  4705 150 x 16250 520 30 45 7\n"), None);
    }

    // Mutation: read the `some` line for psi_full_us → 123456, red.
    #[test]
    fn the_parts_parse_each_where_reported() {
        let meminfo = b"MemTotal: 16303428 kB\nAnonPages: 2048000 kB\nShmem: 10240 kB\n\
            Slab: 409600 kB\nSReclaimable: 204800 kB\nPageTables: 51200 kB\n";
        let p = linux_parts(meminfo, Some(b"oom_kill 3\n"), Some(PSI_TEXT)).expect("parts");
        assert_eq!(
            [
                p.anon_pages_kib,
                p.shmem_kib,
                p.slab_kib,
                p.sreclaimable_kib,
                p.page_tables_kib
            ],
            [
                Some(2_048_000),
                Some(10_240),
                Some(409_600),
                Some(204_800),
                Some(51_200)
            ]
        );
        assert_eq!(
            (p.zswap_kib, p.oom_kill, p.psi_full_us),
            (None, Some(3), Some(98_765))
        );
        let bare = linux_parts(b"Zswap: 1024 kB\n", None, None).expect("one part");
        assert_eq!(
            (bare.zswap_kib, bare.oom_kill, bare.psi_full_us),
            (Some(1024), None, None)
        );
        assert!(linux_parts(MEMINFO_TEXT, Some(VMSTAT_TEXT), Some(PSI_TEXT)).is_none());
    }

    #[test]
    fn the_cpu_stall_reads_with_and_without_full() {
        let some = b"some avg10=0.50 avg60=0.20 avg300=0.10 total=7654321\n";
        let both = b"some avg10=0.50 avg60=0.20 avg300=0.10 total=7654321\n\
            full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(psi_total(some, b"some"), Some(7_654_321));
        assert_eq!(psi_total(both, b"some"), Some(7_654_321));
    }

    const GIB: u64 = 1 << 20;

    // A host of 64 GiB that uses 18 itself, and a guest of 62 that uses 7, leave 39. Mutations:
    // leaving out the guest's use gives 46; dropping the bound by what the guest has reddens "an
    // idle host"; a plain subtraction panics on "a full host".
    #[test]
    fn the_hosts_own_use_is_not_free() {
        for (row, used, available, want) in [
            ("both in use", 18, 55, 39),
            ("an idle host", 0, 55, 55),
            ("a full host", 60, 55, 0),
        ] {
            let host = HostFigures {
                total_kib: 64 * GIB,
                used_kib: used * GIB,
            };
            let got = host.headroom_kib(62 * GIB, available * GIB);
            assert_eq!(got, want * GIB, "{row}");
        }
    }

    // Figures that cannot be trusted read as none, so the machine is the guest as `/proc` shows it.
    // Mutation: dropping a check reddens its row; so does taking the age of a file from the future
    // as 0, and reading without a limit ("too long"). Opening the FIFO without O_NONBLOCK hangs.
    #[test]
    fn host_figures_are_fresh_and_possible_or_none() {
        let path = std::env::temp_dir().join(format!("robosled-sys-host-{}", std::process::id()));
        assert_eq!(host_figures(&path, 1), None, "missing");
        let good = "HostTotal: 1000 kB\nHostUsed: 300 kB\n";
        let long = "\n".repeat(4096) + good;
        for (row, text, age_s, some) in [
            ("fresh", good, 170, true),
            ("old", good, 190, false),
            ("too long", &long, 0, false),
            ("from the future", good, -60, false),
            ("no use", "HostTotal: 1000 kB\n", 0, false),
            ("a unit", "HostTotal: 1000 MB\nHostUsed: 300 MB\n", 0, false),
            (
                "below the guest",
                "HostTotal: 899 kB\nHostUsed: 1 kB\n",
                0,
                false,
            ),
            (
                "over its total",
                "HostTotal: 1000 kB\nHostUsed: 1001 kB\n",
                0,
                false,
            ),
        ] {
            fs::write(&path, text).expect("write");
            let by = Duration::from_secs(i64::unsigned_abs(age_s));
            let now = SystemTime::now();
            let at = if age_s < 0 { now + by } else { now - by };
            let file = File::options().write(true).open(&path).expect("open");
            file.set_modified(at).expect("mtime");
            let want = some.then_some(HostFigures {
                total_kib: 1000,
                used_kib: 300,
            });
            assert_eq!(host_figures(&path, 900), want, "{row}");
        }
        fs::remove_file(&path).expect("remove");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.expect("mkfifo").success());
        assert_eq!(host_figures(&path, 900), None, "a FIFO");
        fs::remove_file(&path).expect("remove");
    }

    #[test]
    fn the_live_readings_are_plausible() {
        let total = mem_total_kib().expect("MemTotal");
        let room = headroom_kib().expect("MemAvailable");
        assert!(
            total >= 64 << 10 && room > 0 && room <= total,
            "total {total} KiB, room {room} KiB"
        );
        let c = host_counters().expect("the counters");
        assert!(c.mem_available_kib.is_some_and(|kib| kib <= total));
        let reported = fs::read(PSI).is_ok_and(|text| psi_total(&text, b"some").is_some());
        assert_eq!(c.psi_some_us.is_some(), reported);
        assert_eq!(pressure_level().expect("a level"), 0);
        assert!(load1_milli().is_ok());
        let r = telemetry_readings();
        assert!(r.load5_milli.is_some() && r.vm_parts.is_none());
        assert!(r.linux_parts.is_some_and(|p| p.anon_pages_kib.is_some()));
        assert!(r.cpu_ticks.is_some_and(|t| t.busy > 0 && t.total > t.busy));
        let cpu_stall = fs::read(PSI_CPU).is_ok_and(|text| psi_total(&text, b"some").is_some());
        assert_eq!(r.psi_cpu_some_us.is_some(), cpu_stall);
        assert!(ncpu() >= 1);
        assert!(wall_ns() > 1_700_000_000_000_000_000);
        let awake = mono_ns();
        assert!(host_clock_ns() >= awake && awake > 0);
    }

    #[test]
    fn the_host_clock_never_goes_back() {
        let mut last = host_clock_ns();
        for _ in 0..1000 {
            let now = host_clock_ns();
            assert!(now >= last, "{now} after {last}");
            last = now;
        }
    }
}
