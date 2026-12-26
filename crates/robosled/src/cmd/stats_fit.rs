//! `robosled stats --fit`: how many runs of each well-known command have room to start at once, as
//! a block made to be pasted. It never prints a label, which may name a private repository: a
//! command's name is this file's own text, and only numbers come from the run log.

use std::collections::BTreeMap;

use robosled_core::config;
use robosled_core::engine::Engine;
use robosled_core::engine::report::{MemView, mem_view};
use robosled_core::errors::StateError;
use robosled_core::needs::Needs;
use robosled_core::runstats::{self, LabelStats};
use robosled_core::spec::{Label, Mib, WallNs, format_mib};

use crate::cmd::run::request;
use crate::exit::{ExitStatus, Io};
use crate::support::{RealClock, problem, said};
use crate::text::count;

/// The commands it names. None begins with the words of another.
#[rustfmt::skip]
const NAMES: [&str; 28] = [
    "bazel build", "bazel test", "bun test", "cargo build", "cargo check", "cargo clippy", "cargo nextest",
    "cargo test", "go build", "go test", "go vet", "make test", "mypy", "npm run build", "npm run test",
    "npm test", "npx jest", "npx playwright test", "npx tsc", "npx vitest", "pnpm test", "pytest",
    "swift build", "swift test", "tsc", "uv run pytest", "xcodebuild", "yarn test",
];
/// A command counts from this many runs in this many days, and this many are shown.
const MIN_RUNS: usize = 3;
const DAYS: i64 = 14;
const SHOWN: usize = 5;

/// Prints the block. Exits 1 when the state directory, the configuration or the machine's free
/// memory cannot be read.
pub fn run(stats: &[LabelStats], needs: &Needs, io: &mut Io) -> ExitStatus {
    let now = RealClock.now().wall;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    match view(now).map(|mem| text(stats, needs, mem.as_ref(), cores, now)) {
        Ok(Some(text)) => said(io, &text),
        Ok(None) => problem(io, "stats", "the machine's free memory cannot be read"),
        Err(e) => problem(io, "stats", &e.text()),
    }
}

/// The memory budget, as `status` and admission have it; `None` where nothing has run.
fn view(now: WallNs) -> Result<Option<MemView>, StateError> {
    let Some(engine) = Engine::open_read_only()? else {
        return Ok(None);
    };
    let live = engine.store().live_holds_unlocked()?;
    let (c, m) = (engine.config()?, config::machine()?);
    Ok(Some(mem_view(&c, &m, &live, now)))
}

/// The block on a machine of `cores`; `None` when its free memory is not known.
fn text(
    stats: &[LabelStats],
    needs: &Needs,
    mem: Option<&MemView>,
    cores: usize,
    now: WallNs,
) -> Option<String> {
    let mut fits: Vec<_> = known(stats, needs, now).into_iter().collect();
    if fits.is_empty() {
        return Some(format!(
            "No count yet: it needs {MIN_RUNS} measured runs, without containers, of a command such \
             as npm test or cargo test in the last {DAYS} days."
        ));
    }
    let mem = mem?;
    let (outside, room) = (mem.outside?, mem.idle_room()?);
    // A cgroup's limit, or a virtual machine's under its host, keeps memory back too.
    let limit = if cfg!(target_os = "linux") {
        " or beyond its limit"
    } else {
        ""
    };
    let (total, outside) = (format_mib(mem.total), format_mib(outside));
    let mut out = format!("{total} of memory, {outside} of it in use outside Robosled{limit}");
    if mem.reserve > Mib(0) {
        out += &format!(", {} kept free", format_mib(mem.reserve));
    }
    let Ok(room) = u64::try_from(room) else {
        return Some(out + ".\nLess is free than is to be kept free, so nothing starts now.");
    };
    fits.sort_by_key(|&(name, need)| (std::cmp::Reverse(need), name));
    fits.truncate(SHOWN);
    out += ". With Robosled idle, room to start at once:\n";
    let width = fits.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, need) in fits {
        let (n, size) = (room / need.0, format_mib(need));
        let (n, each) = match n {
            0 => ("1".into(), ", more than the room: starts only alone"),
            n if n > cores as u64 => (format!("{cores}+"), " each"),
            n => (n.to_string(), " each"),
        };
        out += &format!("{n:>5}  {name:<width$}  {size}{each}\n");
    }
    let cores = count(cores, "CPU core");
    Some(format!(
        "{out}Each line is for that command alone, not all of them together. This counts memory only:\n\
         the {cores} may be busy sooner, and runs that all peak at once may want more.\n\
         Counted by Robosled. Each size is learned from this machine's own runs or set by hand."
    ))
}

/// Each known command with enough recent runs, and the largest need its labels' next runs would ask
/// for. A label with container work is left out: that memory is not measured.
fn known(stats: &[LabelStats], needs: &Needs, now: WallNs) -> BTreeMap<&'static str, Mib> {
    let since = now.0 - DAYS * 86_400_000_000_000;
    let mut known = BTreeMap::new();
    for s in stats.iter().filter(|s| runstats::follows_use(s)) {
        let recent = s.window.iter().filter(|r| r.time_ns.0 >= since).count();
        let (Some(name), Some(learned)) = (name_of(&s.label), runstats::need_of(s)) else {
            continue;
        };
        if recent >= MIN_RUNS {
            let pin = needs.lookup(&s.label).ok().flatten().and_then(|e| e.mem);
            let (need, _) = request::need(None, pin, Some(learned), false, Mib(0));
            let most = known.entry(name).or_insert(need);
            *most = need.max(*most);
        }
    }
    known
}

/// The known command `label` begins with, whole words only.
fn name_of(label: &Label) -> Option<&'static str> {
    NAMES.into_iter().find(|name| {
        let rest = label.as_bytes().strip_prefix(name.as_bytes());
        rest.is_some_and(|r| matches!(r.first(), None | Some(b'@' | b' ')))
    })
}

#[cfg(test)]
mod tests {
    use robosled_core::needs;
    use robosled_core::spec::Kib;
    use robosled_core::store::runlog::RunRecord;

    use super::*;
    use crate::cmd::report::tests::rec;

    const NOW: i64 = 1_798_000_000_000_000_000;
    const DAY: i64 = 86_400_000_000_000;

    /// `n` runs of `label` that ended `days` ago and peaked at `mib`.
    fn runs(label: &str, n: usize, days: i64, mib: u64) -> Vec<RunRecord> {
        let run = RunRecord {
            mem_peak_kib: Some(Kib(mib * 1024)),
            ..rec(NOW - days * DAY, label)
        };
        vec![run; n]
    }

    /// The block for `log` on 48 GiB and 14 cores, `outside` GiB in use and `kept` kept free.
    fn block(log: &[Vec<RunRecord>], pins: &str, outside: u64, kept: u64) -> String {
        let mem = MemView {
            reserved: Mib(9000),
            reserve: Mib(kept << 10),
            reserve_pct: 0,
            total: Mib(48 << 10),
            headroom: Some(Mib(500)),
            room: Some(-8500),
            real_room: Some(500),
            outside: Some(Mib(outside << 10)),
        };
        let (stats, needs) = (runstats::summarize(&log.concat()), needs::parse(pins));
        text(&stats, &needs.unwrap(), Some(&mem), 14, WallNs(NOW)).unwrap()
    }

    /// The counts of the block's lines, by command.
    fn counts(block: &str) -> Vec<(&str, &str)> {
        let lines = block.lines().filter(|l| l.starts_with("  "));
        lines.map(|l| l.trim().split_once("  ").unwrap()).collect()
    }

    /// The whole block, heaviest first: the room is what no running job counts in, a need over it
    /// starts alone, and a count over the cores stops at them. Mutations: count in the room of
    /// this moment (below 0); print 0 for `tsc`; print `14+` for `go test`, or 15 for `go vet`.
    #[test]
    fn the_block() {
        let log = [
            runs("npx jest@a", 3, 1, 2048),
            runs("tsc", 3, 1, 14 << 10),
            runs("go test@a", 3, 1, 870),
            runs("go vet@a", 3, 1, 819),
        ];
        let limit = if cfg!(target_os = "linux") {
            " or beyond its limit"
        } else {
            ""
        };
        let want = format!(
            "48 GiB of memory, 36 GiB of it in use outside Robosled{limit}. With Robosled idle, room to start at once:
    1  tsc       14 GiB, more than the room: starts only alone
    6  npx jest  2 GiB each
   14  go test   870 MiB each
  14+  go vet    819 MiB each
Each line is for that command alone, not all of them together. This counts memory only:
the 14 CPU cores may be busy sooner, and runs that all peak at once may want more.
Counted by Robosled. Each size is learned from this machine's own runs or set by hand."
        );
        assert_eq!(block(&log, "", 36, 0), want);
    }

    /// The need is admission's: a pin before what was learned; and what is kept free is no room.
    /// Mutations: ignore the pin → 6; leave the reserve in → 4.
    #[test]
    fn a_pin_and_the_reserve() {
        let log = [runs("npx jest@a", 3, 1, 2048)];
        let pin = "[needs.\"npx jest@a\"]\nmem = \"3G\"\n";
        let out = block(&log, pin, 36, 3);
        assert_eq!(counts(&out), [("3", "npx jest  3 GiB each")]);
        assert!(out.contains(", 3 GiB kept free. With"), "{out}");
        let out = block(&log, pin, 46, 3);
        assert!(out.ends_with(", so nothing starts now."), "{out}");
    }

    /// Nothing of a label is printed but a known command's name, and a label of the user's own has
    /// no line. Mutations: print the label; match a name that ends inside a word → `pytest-acme`
    /// has a line.
    #[test]
    fn no_label_is_printed() {
        let labels = [
            "cargo test acme@acme",
            "npm test@acme",
            "acme:e2e",
            "pytest-acme",
        ];
        let out = block(&labels.map(|l| runs(l, 3, 1, 1024)), "", 36, 0);
        let want = [
            ("12", "cargo test  1 GiB each"),
            ("12", "npm test    1 GiB each"),
        ];
        assert_eq!(counts(&out), want);
        assert!(!out.contains("acme"), "{out}");
    }

    /// Repositories with one command share a line, at the largest need; two runs, old runs and
    /// container work give none; five lines at most. Mutations: keep the last need → 12; drop any
    /// of the three filters, or the limit.
    #[test]
    fn which_commands_count() {
        let mut boxed = runs("mypy@a", 3, 1, 1024);
        boxed[0].container = true;
        let mut log = vec![
            runs("npm test@a", 3, 1, 4096),
            runs("npm test@b", 3, 1, 1024),
        ];
        log.extend([runs("tsc", 2, 1, 1024), runs("pytest", 3, 15, 1024), boxed]);
        assert_eq!(
            counts(&block(&log, "", 36, 0)),
            [("3", "npm test  4 GiB each")]
        );
        let none = block(&log[2..], "", 36, 0);
        assert!(
            none.starts_with("No count yet: it needs 3 measured runs, "),
            "{none}"
        );
        log.extend(NAMES[..5].iter().map(|n| runs(n, 3, 1, 512)));
        assert_eq!(counts(&block(&log, "", 36, 0)).len(), 5);
    }
}
