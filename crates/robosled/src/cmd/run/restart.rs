//! A run's attempts (PROTOCOL.md section 24): it waits for its grant and runs its command inside
//! it; a command a stop round killed comes back to the queue at the run's first arrival, until its
//! third stop. One `--timeout` bounds all the waits together.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use robosled_core::engine::Engine;
use robosled_core::engine::errors::{Open, Refusal, Stopped};
use robosled_core::engine::nested::NestedMiss;
use robosled_core::engine::report::Snapshot;
use robosled_core::engine::ticket::Waiting;
use robosled_core::runstats;
use robosled_core::spec::{Kib, MAX_NEED_MIB, MAX_STOPS, Mib, Request, Untrusted};
use robosled_core::telemetry::{Event, Fields};
use robosled_core::wire::names::TicketName;

use super::child::Launch;
use super::failopen::{self, Outside};
use super::line::{Next, summary_line};
use super::record::{Ended, Record, on_timeout, signal_name};
use super::request::{Asked, NeedSource};
use super::signals::SIGINT;
use super::tick::Shared;
use super::wait::{self, Around, Waited, after};
use super::{Await, or_dash};
use crate::cli::{OnTimeout, RunOpts};
use crate::cmd::pool::caller::{Ask, Kept, Pool, away};
use crate::cmd::pool::send::{self, Sent};
use crate::exit::{ExitStatus, Io};
use crate::support::{self, RealClock, command_text};

/// What a run stopped at the floor asks of the agent.
const FLOOR_ASK: &str = "; the whole machine ran out of memory (swap nearly full); free memory \
outside robosled (close something)";

/// Runs `asked` with `opts` on `engine`: waits for its grant and runs the command of `launch`
/// with the environment `env` inside it, again after each stop round that killed it, and returns
/// the run's status; `miss` says why an inherited `ROBOSLED_HOLD` did not make it a pass-through.
/// A restart waits as any request does, under the restart's conditions, its need at least the
/// peak its stopped command reached; it gives up after the third stop, and a `--no-wait` run does
/// not come back, since a restart waits for calm. Under `--await` the first wait reports to
/// `awaiting`, and the start line it reads sets the directory, `TMPDIR` and the `--timeout` end.
pub fn queued(
    io: &mut Io,
    launch: &mut Launch<'_>,
    engine: &Engine,
    (asked, miss, mut awaiting): (&Asked, Option<NestedMiss>, Option<Await>),
    opts: &RunOpts,
    env: &[(OsString, OsString)],
) -> ExitStatus {
    let on = engine.config().is_ok_and(|c| c.telemetry);
    let mut rec = Record::new(engine.store(), &asked.request.label, on);
    let mut end = opts.timeout.map(|t| after(RealClock.now().mono, t));
    // `_lock`, the `--lock` taken at the first admission, is kept until the run exits.
    let (mut env, mut _lock) = (env.to_vec(), None);
    let (mut req, mut source) = (asked.request.clone(), source_name(asked.source));
    let (mut reasons, mut floor, mut least) = (Vec::new(), false, Mib(0));
    let cmd = command_text(&opts.argv);
    let mut kept = Kept::default();
    let repeatable = opts.restart == Some(true) && !asked.no_restart;
    let corner = engine.paths().state_dir.join("pool");
    // What this machine lacks of the needs of a run that may go to a peer, checked once: with
    // something in it the run never waits or starts here, whichever way it comes back.
    let mut lacks = None;
    // Whether the run printed a waiting line, after which it ends with its summary.
    let mut said = false;
    loop {
        rec.attempt(u32::try_from(reasons.len()).unwrap_or(MAX_STOPS) + 1);
        // A run sent to a peer and lost before its command started there waits again in the
        // same attempt, at its first arrival, under the same `--timeout` end.
        let waited = loop {
            let tick = req.restart.then(|| Shared::new(engine, &req.label));
            let mut own = Steps {
                rec: &mut rec,
                engine,
                req: &req,
                source,
                opts,
                tick,
                miss,
                awaiting: awaiting.as_mut(),
                said: &mut said,
            };
            // The pool's sessions end with the wait, however it ends; a restart is never offered.
            let waited = if reasons.is_empty()
                && let Some(mut pool) =
                    Pool::new(&mut own, opts, asked, (engine.paths(), &mut kept))
            {
                if lacks.is_none() {
                    let began = Instant::now();
                    lacks = Some(away::lacks_here(&asked.entry.needs, io));
                    end = end.map(|end| after(end, began.elapsed()));
                    pool.allow(began.elapsed());
                }
                match &lacks {
                    Some(Some(lacks)) => {
                        pool.away(lacks, req.arrival, &corner, &mut launch.events, io)
                    }
                    _ => wait::wait(engine, (&req, end), opts, &mut launch.events, io, &mut pool),
                }
            } else if let Some(Some(lacks)) = &lacks {
                away::nowhere(lacks, &["it can no longer be sent".into()], &kept, io)
            } else {
                wait::wait(engine, (&req, end), opts, &mut launch.events, io, &mut own)
            };
            let away = matches!(lacks, Some(Some(_)));
            if away {
                rec.away();
            }
            let Waited::Sent(taken) = waited else {
                break waited;
            };
            let (first, host) = (taken.first_arrival, taken.host.clone());
            let (ask, at) = (taken.ask, Instant::now());
            rec.wait_end(
                Event::Sent,
                compared(&host, &ask).with("forced", ask.forced),
            );
            let returned = |end: &str, status: ExitStatus| {
                let took = at.elapsed().as_secs_f64();
                let f = Fields::default().with("host", &host).with("took_s", took);
                f.with("end", end).with("exit", status.code())
            };
            let run = (&req.label, repeatable);
            match send::go(*taken, run, &corner, &mut launch.events, io) {
                Sent::Exit(status) => {
                    let end = match status {
                        ExitStatus::Child(_) => "exit",
                        ExitStatus::ChildSignal(_) => "signal",
                        _ => "lost",
                    };
                    rec.emit(Event::Returned, &returned(end, status));
                    return status;
                }
                Sent::Cancelled => {
                    let f = returned("cancelled", ExitStatus::Refusal);
                    rec.emit(Event::Returned, &f);
                    launch.why = Some(super::refusal_name(&Refusal::Cancelled));
                    return support::refusal(io, "run", &Refusal::Cancelled, None);
                }
                Sent::Requeue(why) if away => {
                    let _ = io.err(&format!("robosled: {why}"));
                    kept.decline(&host, why.trim_start_matches(&format!("{host} ")).into());
                    req.arrival = Some(first);
                }
                Sent::Lost(why) => {
                    let back = if away { "" } else { "; back in the queue here" };
                    let _ = io.err(&format!("robosled: {why}{back}"));
                    let gone = at.elapsed();
                    let f = Fields::default().with("host", &host);
                    let f = f.with("took_s", gone.as_secs_f64()).with("end", "lost");
                    rec.emit(Event::Returned, &f);
                    // The time it was gone is no time it waited.
                    kept.lost(&host, gone);
                    end = end.map(|end| after(end, gone));
                    req.arrival = Some(first);
                }
                Sent::Requeue(why) => {
                    let _ = io.err(&format!("robosled: {why}; back in the queue here"));
                    kept.unstage(&host);
                    kept.back_off(&host, Instant::now());
                    req.arrival = Some(first);
                }
            }
        };
        let grant = match waited {
            Waited::Granted(g) => g,
            w => {
                let stop = reasons.last().map(|why: &String| Stopped {
                    command: cmd.clone(),
                    why: why.clone(),
                    floor,
                });
                return not_granted(io, launch, (engine, &mut rec), (&req, opts, &env), w, stop);
            }
        };
        if reasons.is_empty() {
            let start = super::ready(io, launch, (opts, &req, &grant), awaiting.take());
            let (lock, line) = match start {
                Ok(started) => started,
                Err(status) => {
                    let _ = grant.release();
                    return status;
                }
            };
            _lock = lock;
            if let Some(line) = line {
                env.push(("TMPDIR".into(), line.tmpdir.into()));
                let now = RealClock.now().mono;
                end = line.timeout_s.map(|s| after(now, Duration::from_secs(s)));
            }
        }
        rec.admitted(engine, &grant, &req);
        let (first, name) = (grant.arrival_ns, grant.name.clone());
        let stops = reasons.len();
        let mut e = super::run_granted(
            io,
            launch,
            (engine, grant),
            &env,
            (opts, asked),
            (&mut rec, stops),
        );
        let killed = e.killed();
        let stop = e.measured.as_mut().filter(|_| killed);
        let Some(stopped) = stop.and_then(|m| m.stopped.take()) else {
            if (said || !reasons.is_empty()) && !e.unlogged {
                summary(io, engine, asked, &e);
            }
            return e.status;
        };
        reasons.push(stopped.why);
        floor = stopped.floor;
        let (why, ask) = (reasons.last().map_or("", String::as_str), ask(floor));
        if opts.no_wait {
            let restart = Some(Stopped {
                command: cmd,
                why: why.to_owned(),
                floor,
            });
            let container = req.real_memory;
            let r = Refusal::NotAdmittedAtOnce { container, restart };
            return support::refusal(io, "run", &r, Some(engine));
        }
        if reasons.len() >= MAX_STOPS as usize {
            let status = support::refusal(io, "run", &Refusal::GaveUp(name), Some(engine));
            for (i, why) in reasons.iter().enumerate() {
                let _ = io.err(&format!("robosled: stop {}: {why}", i + 1));
            }
            let _ = io.err(&format!("robosled: run {cmd} alone, or narrow it{ask}"));
            return status;
        }
        let back = [ask, " before it comes back"].concat();
        let back = if ask.is_empty() { "" } else { &back };
        let n = reasons.len();
        let _ = io.err(&format!(
            "robosled: memory stop {n} of {MAX_STOPS}: {cmd} was stopped ({why}){back}. This is not \
             a failure of its code: it was declared restartable (--restart=yes), so robosled runs \
             it again by itself; do not run it again"
        ));
        if asked.source == NeedSource::Learned && n == 1 {
            // A learned need comes back with the label's bursts reserved.
            let runs = engine.store().read_runs_of(&req.label).unwrap_or_default();
            least = runstats::peak_need_of(&runstats::of(&req.label, &runs)).unwrap_or(Mib(0));
        }
        let peak = e.measured.and_then(|m| m.peak.max);
        let need = restart_need(peak, asked.request.need.max(least));
        (req.need, req.restart, req.arrival) = (need.min(Mib(MAX_NEED_MIB)), true, Some(first));
        source = "restart_peak";
    }
}

/// What a wait that gave no grant ends the run of `req` with, after `stop`, the last stop, for a
/// restart: a restart's timeout refuses, and never runs outside the budget. The record writes how
/// the wait ended.
fn not_granted(
    io: &mut Io,
    launch: &mut Launch<'_>,
    (engine, rec): (&Engine, &mut Record<'_>),
    (req, opts, env): (&Request, &RunOpts, &[(OsString, OsString)]),
    w: Waited<'_>,
    stop: Option<Stopped>,
) -> ExitStatus {
    let timeout = opts.timeout.unwrap_or_default();
    let fields = Fields::default();
    let failure = match w {
        Waited::Granted(_) | Waited::Sent(_) => return ExitStatus::Internal,
        Waited::Nowhere => {
            rec.wait_end(Event::Refused, fields.with("reason", "cannot_run_here"));
            return ExitStatus::Refusal;
        }
        Waited::Interrupted(sig) => {
            if sig == SIGINT {
                let _ = io.err("robosled: interrupted while waiting");
            }
            rec.wait_end(Event::Interrupted, fields.with("signal", signal_name(sig)));
            return ExitStatus::ChildSignal(sig);
        }
        Waited::TimedOut => {
            let on = on_timeout(opts.on_timeout);
            rec.wait_end(Event::Timeout, fields.with("on_timeout", on));
            if stop.is_none() && opts.on_timeout == OnTimeout::Run {
                let why = Outside::TimedOut(timeout);
                return failopen::run_outside(io, launch, why, (Some(engine), Some(rec)), req, env);
            }
            launch.why = Some("timeout");
            Refusal::Timeout(timeout, stop)
        }
        Waited::Refused(Refusal::Strict(e)) => {
            if opts.strict {
                rec.wait_end(Event::Refused, fields.with("reason", "strict"));
            }
            let e = Open::State(e);
            return super::failed(io, launch, opts, e, (Some(engine), Some(rec)), req, env);
        }
        Waited::Refused(Refusal::OtherFormat(n)) => {
            let e = Open::OtherFormat(n);
            return super::failed(io, launch, opts, e, (Some(engine), Some(rec)), req, env);
        }
        Waited::Refused(r) => {
            launch.why = Some(super::refusal_name(&r));
            match r {
                Refusal::Cancelled => rec.wait_end(Event::Cancelled, fields),
                Refusal::NotAdmittedAtOnce { .. } => {
                    rec.wait_end(Event::Refused, fields.with("reason", "no_wait"));
                }
                _ => {}
            }
            r
        }
    };
    support::refusal(io, "run", &failure, Some(engine))
}

/// What the run does around its wait's steps: the record of each, and a restart's own tick.
struct Steps<'r, 'e> {
    rec: &'r mut Record<'e>,
    engine: &'e Engine,
    req: &'r Request,
    source: &'static str,
    opts: &'r RunOpts,
    /// A restart's part in the shared tick.
    tick: Option<Shared<'e>>,
    miss: Option<NestedMiss>,
    /// Under `--await`, until the first start.
    awaiting: Option<&'r mut Await>,
    /// Set once a waiting line reaches stderr, which under `--await` it does not.
    said: &'r mut bool,
}

impl Around for Steps<'_, '_> {
    fn enqueued(&mut self, name: &TicketName) {
        let (engine, why) = (self.engine, (self.source, self.miss));
        self.rec.enqueued(engine, name, self.req, why, self.opts);
    }

    /// A restart takes its part in the tick in a section entry of its own just before each step,
    /// while a hold is live, so that the watch state its step reads is fresh and calm is measured
    /// when no command's run ticks: the step itself does not tick.
    fn before_step(&mut self) {
        if let Some(own) = &mut self.tick {
            own.tick(true);
        }
    }

    fn stepped(&mut self, w: Option<&Waiting>) {
        self.rec.stepped(w.map(|w| w.reason));
    }

    fn declined(&mut self, host: &str, ask: &Ask) {
        let f = compared(host, ask).with("waited_s", ask.waited.as_secs_f64());
        self.rec.emit(Event::Declined, &f);
    }

    fn line(&mut self, w: &Waiting, snap: Option<&Snapshot>) {
        self.rec.waiting(self.req, w, snap);
        let Some(a) = &mut self.awaiting else {
            *self.said = true;
            return;
        };
        let arrival = self.req.arrival.and_then(|a| u64::try_from(a.0).ok());
        a.say(&format!(
            "wait {} {}",
            or_dash(w.expected.map(|e| e.as_secs())),
            or_dash(arrival)
        ));
    }
}

/// What the comparison of waiting here with the machine `host` weighed.
fn compared(host: &str, ask: &Ask) -> Fields {
    let f = Fields::default().with("host", host);
    let f = f.with("w_s", ask.w_here.map(|w| w.as_secs()));
    let f = f.with("ship_s", ask.ship.as_secs_f64());
    let f = f.with("typical_here_s", ask.d_here);
    f.with("typical_there_s", ask.d_there)
}

/// Says what the run of `asked`, ended as `e` after a wait or a stop, peaked at and what its
/// label's next run reserves: its fixed need, or what admission learns from the run log the run's
/// record has just joined. Nothing without a peak or a learned need.
fn summary(io: &mut Io, engine: &Engine, asked: &Asked, e: &Ended) {
    let rss = e.started.and_then(|s| s.1?.max_rss_kib).map(Kib);
    let Some(peak) = e.measured.as_ref().and_then(|m| m.peak.max).max(rss) else {
        return;
    };
    let label = &asked.request.label;
    let next = match asked.source {
        NeedSource::Flag | NeedSource::Pin => Next::Fixed(asked.request.need),
        _ => {
            let runs = engine.store().read_runs_of(label).unwrap_or_default();
            let Some(need) = runstats::need_of(&runstats::of(label, &runs)) else {
                return;
            };
            Next::Learned(need)
        }
    };
    let label = Untrusted::new(label.as_bytes().to_vec());
    let _ = io.err(&summary_line(&label, Mib(peak.0.div_ceil(1024)), next));
}

/// The need of a stopped command coming back: the larger of its `peak` before the stop, rounded
/// up to a whole MiB, and `need`.
fn restart_need(peak: Option<Kib>, need: Mib) -> Mib {
    Mib(peak.map_or(0, |k| k.0.div_ceil(1024))).max(need)
}

/// What a line about a stop at the floor asks of the agent; nothing after a red stop.
fn ask(floor: bool) -> &'static str {
    if floor { FLOOR_ASK } else { "" }
}

/// Where a need came from, as the record names it.
fn source_name(s: NeedSource) -> &'static str {
    match s {
        NeedSource::Flag => "flag",
        NeedSource::Pin => "pin",
        NeedSource::Learned => "learned",
        NeedSource::Container => "container",
        NeedSource::Cold => "cold",
    }
}

#[cfg(test)]
mod tests {
    use super::super::peak::Peak;
    use super::*;

    /// A stopped command comes back with its peak rounded up to a whole MiB, or the need when it
    /// is larger: a 2047.5 MiB peak asks for 2048. Mutation: cut
    /// the peak to whole MiB (it asks for 2047).
    #[test]
    fn a_restart_asks_for_its_peak_rounded_up() {
        let mut p = Peak::default();
        p.listing(Some(Kib(2_096_640)));
        assert_eq!(restart_need(p.max, Mib(1)), Mib(2048));
        assert_eq!(restart_need(Some(Kib(2 << 20)), Mib(1)), Mib(2048));
        assert_eq!(restart_need(p.max, Mib(3000)), Mib(3000));
        assert_eq!(restart_need(None, Mib(5)), Mib(5));
    }
}
