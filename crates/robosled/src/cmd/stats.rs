//! `robosled stats [--label L] [--json]`: per label, what its last runs used and the need learned
//! from them. The run log's reading and the JSON writer are shared with `report`.

use std::io::{self, Write};

use robosled_core::config::{self, Paths};
use robosled_core::errors::StateError;
use robosled_core::needs::{self, Needs};
use robosled_core::runstats::{self, LabelStats};
use robosled_core::spec::{Label, Untrusted, format_mib, need_text};
use robosled_core::state::tail::{TAIL_DEFAULT_S, TAIL_FLOOR_S};
use robosled_core::store::Store;
use robosled_core::store::runlog::RunRecord;
use robosled_core::wire::escape::{escape_human, escape_json_line};
use serde::{Serialize, Serializer};
use serde_json::ser::{CharEscape, Formatter, PrettyFormatter};

use crate::cli::StatsOpts;
use crate::cmd::stats_fit;
use crate::exit::{ExitStatus, Io};
use crate::support::{problem, said};
use crate::text::{count, escaped, label_text, plural, utc};

/// The version of the `stats --json` document.
const STATS_SCHEMA: u32 = 1;

/// Exits 1 when the state directory, the run log or the configuration cannot be read (a state
/// error, PROTOCOL.md section 19); a needs file that cannot be read is a notice, and every label's
/// current entry is then none.
pub fn run(opts: &StatsOpts, io: &mut Io) -> ExitStatus {
    match config::paths() {
        Ok(paths) => run_in(&paths, opts, io),
        Err(e) => problem(io, "stats", &format!("state directory: {}", e.text())),
    }
}

fn run_in(paths: &Paths, opts: &StatsOpts, io: &mut Io) -> ExitStatus {
    let read = read_run_log(paths).and_then(|log| config::read(paths).map(|_| log));
    let (runs, skipped) = match read {
        Ok(log) => log,
        Err(e) => return problem(io, "stats", &e.text()),
    };
    let wanted = |s: &LabelStats| opts.label.as_ref().is_none_or(|l| *l == s.label);
    let mut stats = runstats::summarize(&runs);
    stats.retain(wanted);
    let needs = match needs::load(&paths.needs_file) {
        Ok(needs) => needs,
        Err(e) => {
            let path = Untrusted::new(paths.needs_file.as_os_str().as_encoded_bytes().to_vec());
            let (path, why) = (escape_human(&path), escaped(&e.0));
            let notice = format!("robosled: stats: needs file {path}: {why}; ignoring it");
            if let Err(s) = io.err(&notice) {
                return s;
            }
            Needs::default()
        }
    };
    if opts.fit {
        return stats_fit::run(paths, &stats, &needs, io);
    }
    match opts.json {
        true => said(io, &json(&stats_json(&stats, skipped, &needs))),
        false => said(io, &stats_text(&stats, skipped, &needs)),
    }
}

/// Both generations of the run log, and the count of lines that did not decode. A machine where
/// nothing has run has an empty log, and nothing is created.
pub fn read_run_log(paths: &Paths) -> Result<(Vec<RunRecord>, usize), StateError> {
    match Store::open_read_only(&paths.state_dir)? {
        Some(store) => store.read_runs(),
        None => Ok((Vec::new(), 0)),
    }
}

fn stats_text(stats: &[LabelStats], skipped: usize, needs: &Needs) -> String {
    let mut b = String::new();
    if stats.is_empty() {
        b.push_str("no runs recorded\n");
    }
    for s in stats {
        b.push_str(&format!(
            "{}  {}\n",
            label_text(s.label.as_bytes()),
            count(s.runs, "run")
        ));
        let pinned = matches!(needs.lookup(&s.label), Ok(Some(e)) if e.mem.is_some());
        let reserve = match runstats::window_s(s, TAIL_FLOOR_S) {
            _ if pinned => "keeps its need (pinned)".into(),
            _ if !runstats::follows_use(s) => "keeps its need (container work)".into(),
            Some(w) => format!("follows use over a {w} s window"),
            None => format!("follows use over a {TAIL_DEFAULT_S} s window (default)"),
        };
        let waited = format!("{:.0}s", runstats::waited_s(s));
        let lines = [
            ("window", span(&s.window)),
            ("need", need_line(s)),
            ("reserve", reserve),
            ("waited", waited),
            ("current", current_text(needs, &s.label)),
        ];
        for (key, value) in lines {
            b.push_str(&format!("  {key}  {value}\n"));
        }
    }
    if skipped > 0 {
        let lines = plural(skipped, "line", "lines");
        b.push_str(&format!(
            "skipped {skipped} run-log {lines} that did not decode\n"
        ));
    }
    b.trim_end_matches('\n').to_owned()
}

/// The need learned from the window and, as the needs file would pin it, the need its peaks alone
/// give; a need below that is the level the runs sustain, and says so.
fn need_line(s: &LabelStats) -> String {
    let peak = runstats::peak_need_of(s).filter(|p| p.0 > 0);
    match (runstats::need_of(s), peak) {
        (_, None) => "nothing measured".into(),
        (Some(n), Some(p)) if n < p => {
            format!("{} sustained (mem = \"{}\")", format_mib(n), need_text(p))
        }
        (_, Some(p)) => format!("{} (mem = \"{}\")", format_mib(p), need_text(p)),
    }
}

fn current_text(needs: &Needs, l: &Label) -> String {
    let entry = match needs.lookup(l) {
        Err(e) => return format!("unreadable: {}", escaped(&e.0)),
        Ok(None) => return "none".into(),
        Ok(Some(entry)) => entry,
    };
    let mem = entry
        .mem
        .map(|m| format!("mem = \"{}\" ({})", need_text(m), format_mib(m)));
    let parts: Vec<String> = mem
        .into_iter()
        .chain(entry.no_restart.then(|| "no_restart".into()))
        .collect();
    match parts.is_empty() {
        true => "an entry that sets nothing".into(),
        false => parts.join("  "),
    }
}

/// The JSON document: one label each. The window's sums and peaks are over its last runs
/// (`window_runs`); `mem_peak_kib` and `need` are null when no run recorded a peak, `need` being
/// the need the needs file would pin, learned from the peaks; `current` is null when the needs
/// file has no entry.
#[derive(Serialize)]
struct StatsDoc {
    schema: u32,
    skipped_lines: usize,
    labels: Vec<LabelDoc>,
}

#[derive(Serialize)]
struct LabelDoc {
    #[serde(serialize_with = "lossy")]
    label: Label,
    runs: usize,
    window_runs: usize,
    first_ns: i64,
    last_ns: i64,
    mem_peak_kib: Option<u64>,
    need: Option<String>,
    waited_s: f64,
    current: Option<Current>,
}

/// A needs file's entry, or the reason it cannot be read.
#[derive(Serialize)]
struct Current {
    mem: Option<String>,
    no_restart: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn stats_json(stats: &[LabelStats], skipped: usize, needs: &Needs) -> StatsDoc {
    let labels = stats.iter().map(|s| {
        let current = match needs.lookup(&s.label) {
            Err(e) => Some(Current {
                mem: None,
                no_restart: false,
                error: Some(e.0),
            }),
            Ok(entry) => entry.map(|e| Current {
                mem: e.mem.map(need_text),
                no_restart: e.no_restart,
                error: None,
            }),
        };
        let time = |r: Option<&RunRecord>| r.map_or(0, |r| r.time_ns.0);
        LabelDoc {
            label: s.label.clone(),
            runs: s.runs,
            window_runs: s.window.len(),
            first_ns: time(s.window.first()),
            last_ns: time(s.window.last()),
            mem_peak_kib: runstats::peak_of(s).filter(|k| k.0 > 0).map(|k| k.0),
            need: runstats::peak_need_of(s).filter(|m| m.0 > 0).map(need_text),
            waited_s: runstats::waited_s(s),
            current,
        }
    });
    StatsDoc {
        schema: STATS_SCHEMA,
        skipped_lines: skipped,
        labels: labels.collect(),
    }
}

/// A label as a JSON string, its bytes that are not UTF-8 replaced.
pub fn lossy<S: Serializer>(l: &Label, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&String::from_utf8_lossy(l.as_bytes()))
}

/// `doc` indented by two spaces, with what acts on a terminal escaped and no last newline.
pub fn json(doc: &impl Serialize) -> String {
    let mut b = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut b, Indented(PrettyFormatter::new()));
    doc.serialize(&mut ser)
        .unwrap_or_else(|_| unreachable!("a document of numbers and strings serializes"));
    escape_json_line(&mut b);
    String::from_utf8_lossy(&b).into_owned()
}

/// serde_json's indented output, except that a whole number is written without `.0` and every
/// C0 control other than `\n`, `\r` and `\t` as `\u00XX`, as these documents always were.
struct Indented<'a>(PrettyFormatter<'a>);

impl Formatter for Indented<'_> {
    fn write_f64<W: ?Sized + Write>(&mut self, w: &mut W, value: f64) -> io::Result<()> {
        write!(w, "{value}")
    }

    fn write_char_escape<W: ?Sized + Write>(&mut self, w: &mut W, c: CharEscape) -> io::Result<()> {
        let c = match c {
            CharEscape::Backspace => CharEscape::AsciiControl(0x08),
            CharEscape::FormFeed => CharEscape::AsciiControl(0x0c),
            c => c,
        };
        self.0.write_char_escape(w, c)
    }

    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_array(w)
    }

    fn end_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array(w)
    }

    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_array_value(w, first)
    }

    fn end_array_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_array_value(w)
    }

    fn begin_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object(w)
    }

    fn end_object<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object(w)
    }

    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.0.begin_object_key(w, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.begin_object_value(w)
    }

    fn end_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.0.end_object_value(w)
    }
}

/// The window, such as `5 runs 2026-10-20..21`: its dates from first to last, UTC, as
/// `2026-10-20`, `2026-10-20..21`, `2026-10-30..11-02` or `2026-12-30..2027-01-02`.
fn span(window: &[RunRecord]) -> String {
    let head = count(window.len(), "run");
    let (Some(a), Some(b)) = (window.first(), window.last()) else {
        return head;
    };
    let ([ay, am, ad, ..], [by, bm, bd, ..]) = (utc(a.time_ns), utc(b.time_ns));
    let tail = match () {
        _ if (ay, am, ad) == (by, bm, bd) => String::new(),
        _ if (ay, am) == (by, bm) => format!("..{bd:02}"),
        _ if ay == by => format!("..{bm:02}-{bd:02}"),
        _ => format!("..{by:04}-{bm:02}-{bd:02}"),
    };
    format!("{head} {ay:04}-{am:02}-{ad:02}{tail}")
}

#[cfg(test)]
pub mod tests {
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use robosled_core::spec::WallNs;

    use super::*;
    use crate::exit::tests::captured;

    /// A state directory under the temporary directory, removed on drop.
    pub struct Scratch(pub PathBuf);

    impl Scratch {
        /// An empty state directory, or one whose run log is the fixture `fixture`.
        pub fn new(fixture: Option<&str>) -> Scratch {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let name = format!("robosled-readers-{}-{n}", std::process::id());
            let s = Scratch(std::env::temp_dir().join(name));
            let _ = std::fs::remove_dir_all(&s.0);
            DirBuilder::new().mode(0o700).create(&s.0).unwrap();
            if let Some(f) = fixture {
                let data = std::fs::read(format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR")));
                s.write("log/runs.jsonl", &data.unwrap());
            }
            s
        }

        /// Writes `data` to `name` under the state directory, creating its directory.
        pub fn write(&self, name: &str, data: &[u8]) {
            let path = self.0.join(name);
            let dir = path.parent().unwrap();
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(dir)
                .unwrap();
            let mut f = OpenOptions::new();
            let f = f.write(true).create(true).truncate(true).mode(0o600);
            f.open(path).unwrap().write_all(data).unwrap();
        }

        pub fn paths(&self) -> Paths {
            Paths {
                state_dir: self.0.clone(),
                config_file: self.0.join("config.toml"),
                needs_file: self.0.join("needs.toml"),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `stats` over `s`: its exit code, stdout and stderr.
    fn stats(s: &Scratch, label: Option<&str>, json: bool) -> (u8, String, String) {
        let label = label.map(|l| Label::new(l.as_bytes().to_vec()).unwrap());
        let (mut io, out, err) = captured();
        let opts = StatsOpts {
            label,
            json,
            fit: false,
        };
        let code = run_in(&s.paths(), &opts, &mut io).code();
        (code, out.text(), err.text())
    }

    /// A label whose runs never follow what they use says so and why. Mutation: leave out either
    /// reason, and its label "follows use".
    #[test]
    fn the_reserve_line_of_a_label_that_keeps_its_need() {
        let s = Scratch::new(None);
        let line = |label: &str, more: &str| {
            format!(
                "{{\"time_ns\":1,\"label\":\"{label}\",\"waited_s\":0,\"ran_s\":1,\
                 \"mem_peak_kib\":2048,\"exit\":0,\"fail_open\":\"\"{more}}}\n"
            )
        };
        let log = line("free", "") + &line("pin", "") + &line("box", ",\"container\":true");
        s.write("log/runs.jsonl", log.as_bytes());
        s.write("needs.toml", b"[needs.pin]\nmem = \"6G\"\n");
        let reserve = |label| {
            let (code, out, err) = stats(&s, Some(label), false);
            assert_eq!((code, err.as_str()), (0, ""));
            let line = out.lines().find(|l| l.starts_with("  reserve  "));
            line.unwrap_or(&out).to_owned()
        };
        assert_eq!(
            reserve("free"),
            "  reserve  follows use over a 600 s window (default)"
        );
        assert_eq!(reserve("pin"), "  reserve  keeps its need (pinned)");
        assert_eq!(reserve("box"), "  reserve  keeps its need (container work)");
    }

    /// The text names each label's runs, its window and the need learned from it; a fail-open
    /// run's line changes none of it. The JSON keeps its keys and counts the line that did not
    /// decode, and `--label` keeps one label. Mutations: learn from the window's first run
    /// instead of its 90th percentile → 2.1 GiB; leave skipped_lines at 0.
    #[test]
    fn the_text_and_the_json() {
        let s = Scratch::new(Some("runs-stats.jsonl"));
        let (code, out, err) = stats(&s, None, false);
        assert_eq!((code, err.as_str()), (0, ""));
        let want = "fastapi:tests  5 runs\n  window  5 runs 2026-10-20..21\n  \
            need  2.7 GiB (mem = \"2765M\")\n  reserve  follows use over a 600 s window (default)\n  \
            waited  3s\n  current  none\npinned:job  1 run\n";
        assert!(out.starts_with(want), "{out}");
        assert!(
            out.ends_with("\nskipped 1 run-log line that did not decode\n"),
            "{out}"
        );
        let want = r#"{
  "schema": 1,
  "skipped_lines": 1,
  "labels": [
    {
      "label": "pinned:job",
      "runs": 1,
      "window_runs": 1,
      "first_ns": 1792580400000000000,
      "last_ns": 1792580400000000000,
      "mem_peak_kib": 1048576,
      "need": "1G",
      "waited_s": 0,
      "current": null
    }
  ]
}
"#;
        assert_eq!(
            stats(&s, Some("pinned:job"), true),
            (0, want.into(), String::new())
        );
    }

    /// A label whose runs hold less than their peaks shows the need admission uses and suggests
    /// its peak-only need as the pin, in the text and in the JSON. Mutation: suggest the need as
    /// the pin → mem = "7G", or "need": "7G".
    #[test]
    fn a_sustained_need() {
        let s = Scratch::new(Some("runs-stats-sustained.jsonl"));
        let want = "  need  7 GiB sustained (mem = \"8G\")\n";
        assert!(stats(&s, None, false).1.contains(want));
        assert!(stats(&s, None, true).1.contains("\"need\": \"8G\","));
    }

    /// Without a log, or without a state directory at all, there is nothing to show, the JSON
    /// list is empty and not null, and nothing is created. Mutation: open the store for writing
    /// → the missing directory is created.
    #[test]
    fn no_log() {
        let s = Scratch::new(None);
        let none = (0, "no runs recorded\n".into(), String::new());
        assert_eq!(stats(&s, None, false), none);
        std::fs::remove_dir(&s.0).unwrap();
        let (code, out, _) = stats(&s, None, true);
        assert!(
            code == 0 && out.contains("\"labels\": []\n") && !s.0.exists(),
            "{out}"
        );
    }

    /// A needs file that cannot be read is one notice, and stats goes on as if it had no
    /// entries; an entry is shown as the needs file sets it. Mutation: fail on the needs file's
    /// error → exit 1.
    #[test]
    fn the_needs_file() {
        let s = Scratch::new(Some("runs-stats.jsonl"));
        s.write("needs.toml", b"[needs\nnot toml\n");
        for json in [false, true] {
            let (code, out, err) = stats(&s, None, json);
            assert_eq!((code, err.matches("needs.toml").count()), (0, 1), "{err}");
            assert!(err.ends_with("; ignoring it\n"), "{err}");
            assert!(json || out.contains("  current  none\n"), "{out}");
        }
        s.write(
            "needs.toml",
            b"[needs.\"pinned:job\"]\nmem = 3\nno_restart = true\n",
        );
        let (_, out, _) = stats(&s, Some("pinned:job"), false);
        assert!(
            out.contains("  current  mem = \"3G\" (3 GiB)  no_restart\n"),
            "{out}"
        );
        let (_, out, _) = stats(&s, Some("pinned:job"), true);
        let want =
            "\"current\": {\n        \"mem\": \"3G\",\n        \"no_restart\": true\n      }";
        assert!(out.contains(want), "{out}");
    }

    /// Each label shows its reservation window: learned from 3 runs that carry one, and the
    /// default under 3, which says so. Mutation: print the default as learned → d's line lacks
    /// "(default)".
    #[test]
    fn the_reservation_window() {
        let s = Scratch::new(None);
        let keys = r#""waited_s":0,"ran_s":1,"mem_window_s":100,"exit":0,"fail_open":"""#;
        let line = |l| format!("{{\"time_ns\":1,\"label\":\"{l}\",{keys}}}\n");
        s.write(
            "log/runs.jsonl",
            ["w", "w", "w", "d", "d"].map(line).concat().as_bytes(),
        );
        let (code, out, _) = stats(&s, None, false);
        let (w, d) = ("over a 150 s window\n", "over a 600 s window (default)\n");
        for (l, n, reserve) in [("w", 3, w), ("d", 2, d)] {
            let want = format!(
                "{l}  {n} runs\n  window  {n} runs 1970-01-01\n  need  nothing measured\n  \
                 reserve  follows use {reserve}"
            );
            assert!(code == 0 && out.contains(&want), "{want:?} in:\n{out}");
        }
    }

    /// The span names the window's runs and dates across a month and a year. Mutation: print the
    /// last date whole when only the day differs.
    #[test]
    fn the_span() {
        let at = |day: i64| RunRecord {
            time_ns: WallNs(1_792_454_400_000_000_000 + day * 86_400_000_000_000),
            ..crate::cmd::report::tests::rec(0, "x")
        };
        let two = |a, b| span(&[at(a), at(b)]);
        assert_eq!(two(0, 0), "2 runs 2026-10-20");
        assert_eq!(two(0, 1), "2 runs 2026-10-20..21");
        assert_eq!(two(10, 13), "2 runs 2026-10-30..11-02");
        assert_eq!(two(71, 74), "2 runs 2026-12-30..2027-01-02");
        assert_eq!(span(&[at(-20_747)]), "1 run 1969-12-31");
    }
}
