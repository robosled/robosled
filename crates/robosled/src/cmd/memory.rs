//! `robosled memory`.

use robosled_core::config;
use robosled_core::engine::Engine;
use robosled_core::engine::errors::{Open, Refusal};
use robosled_core::engine::report::{MemView, mem_view};
use robosled_core::spec::format_mib;
use robosled_core::store::settings::Change;

use crate::cli::MemoryOpts;
use crate::exit::{ExitStatus, Io};
use crate::support::{CANCEL_WAIT, RealClock, open_engine, refusal, said};

/// Sets this machine's reserve, a whole percent of its memory, in its settings (PROTOCOL.md
/// section 7.15), which holds until set again or a reset. Then, or with nothing to set, prints it
/// and what everything outside robosled uses. A setting creates the state directory, as a run
/// does; a print creates nothing, and without the holds, when they cannot be listed, leaves out what
/// is outside robosled. A section held past its bound and a state directory that cannot be used are
/// refusals, 75.
pub fn run(opts: MemoryOpts, io: &mut Io) -> ExitStatus {
    let engine = match opts.reserve_pct {
        None => match open_engine(io, "memory", true) {
            Ok(engine) => engine,
            Err(status) => return status,
        },
        Some(pct) => {
            let engine = match Engine::open() {
                Ok(engine) => engine,
                Err(Open::State(e)) => return refusal(io, "memory", &Refusal::Strict(e), None),
                Err(Open::OtherFormat(n)) => {
                    return refusal(io, "memory", &Refusal::OtherFormat(n), None);
                }
            };
            if let Err(r) = engine.update_settings(Change::ReservePct(pct), CANCEL_WAIT) {
                return refusal(io, "memory", &r, Some(&engine));
            }
            Some(engine)
        }
    };
    let cfg = match &engine {
        Some(e) => e.config(),
        None => config::paths().and_then(|p| config::read(&p)),
    };
    let mut live = engine.as_ref().map(|e| e.store().live_holds_unlocked());
    let mut unread = false;
    if let (None, Some(Err(e))) = (opts.reserve_pct, &live) {
        let why = e.text();
        let _ = io.err(&format!(
            "robosled: memory: the running jobs cannot be read: {why}"
        ));
        (live, unread) = (None, true);
    }
    let read = cfg.and_then(|c| Ok((c, config::machine()?, live.transpose()?)));
    match read {
        Ok((c, m, live)) => {
            let mut v = mem_view(&c, &m, &live.unwrap_or_default(), RealClock.now().wall);
            v.outside = v.outside.filter(|_| !unread);
            said(io, &memory_text(&v))
        }
        Err(e) => refusal(io, "memory", &Refusal::Strict(e), engine.as_ref()),
    }
}

/// The line of the reserve `v` keeps, and of what everything outside robosled uses when the
/// headroom can be read.
fn memory_text(v: &MemView) -> String {
    let (total, kept) = (format_mib(v.total), format_mib(v.reserve));
    let mut line = format!(
        "robosled: memory reserve {} % of {total} ({kept}) kept free",
        v.reserve_pct
    );
    if let (Some(mib), Some(pct)) = (v.outside, v.outside_pct()) {
        line += &format!(
            "; everything outside robosled uses {pct} % ({})",
            format_mib(mib)
        );
    }
    line
}
