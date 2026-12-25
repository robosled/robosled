//! `robosled watch`.

use robosled_core::config::Mode;
use robosled_core::store::settings::Change;

use crate::cli::WatchTo;
use crate::cmd::cancel::opened;
use crate::exit::{ExitStatus, Io};
use crate::support::{CANCEL_WAIT, refusal, said};

/// Sets this machine's override of the watchdog's mode in its settings (PROTOCOL.md section
/// 7.15), which holds until `watch config` removes it or a reset; never the configuration file. A
/// section held past its bound and a state directory that cannot be used are refusals, 75, and
/// change nothing.
pub fn run(to: WatchTo, io: &mut Io) -> ExitStatus {
    let mode = match to {
        WatchTo::Observe => Some(Mode::Observe),
        WatchTo::Enforce => Some(Mode::Enforce),
        WatchTo::Config => None,
    };
    let engine = match opened(io, "watch", "so the mode was not changed") {
        Ok(engine) => engine,
        Err(status) => return status,
    };
    if let Err(r) = engine.update_settings(Change::WatchMode(mode), CANCEL_WAIT) {
        return refusal(io, "watch", &r, Some(&engine));
    }
    let Some(m) = mode else {
        return said(
            io,
            "robosled: the watchdog follows the configuration's mode on this machine",
        );
    };
    let line = format!(
        "robosled: the watchdog is in {} mode on this machine, switched by hand until switched \
         back (`robosled watch config` returns to the configuration)",
        m.name()
    );
    said(io, &line)
}
