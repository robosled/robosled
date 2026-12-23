//! `robosled cancel`, and the path every verb that names a waiting ticket or a live hold shares:
//! the engine opened read only, or the reason it was not, and the verb's refusal printed once.

use std::time::Duration;

use robosled_core::engine::Engine;
use robosled_core::engine::cancel::TicketRef;
use robosled_core::engine::decide::Clock;
use robosled_core::engine::errors::Refusal;

use crate::exit::{ExitStatus, Io};
use crate::support::{CANCEL_WAIT, RealClock, open_engine, refusal, said};

/// What a machine where nothing has run means for a verb that names a waiting ticket.
pub const NO_TICKET: &str = "so no ticket is waiting";

/// Publishes a cancel request for the waiting ticket `target` (PROTOCOL.md section 13.1), named
/// by its id or by the label of the one waiting ticket that has it. The ticket's own run finds
/// the request and leaves the queue; nothing is signalled. A request already there is no error.
pub fn run(target: TicketRef, io: &mut Io) -> ExitStatus {
    match request(io, "cancel", NO_TICKET, |e, now, bound| {
        e.cancel(target, now, bound)
    }) {
        Ok((_, c)) => said(
            io,
            &format!("robosled: cancel requested for ticket {}", c.id.format()),
        ),
        Err(status) => status,
    }
}

/// The state directory opened read only for `command`, creating nothing; or the exit status after
/// saying why not. A machine where nothing has run is a refusal, 75, said with `so`, what that
/// means for the command (`so no ticket is waiting`).
pub fn opened(io: &mut Io, command: &str, so: &str) -> Result<Engine, ExitStatus> {
    match open_engine(io, command, true)? {
        Some(engine) => Ok(engine),
        None => {
            let line =
                format!("robosled: {command}: no state directory yet (nothing has run), {so}");
            Err(io.err(&line).err().unwrap_or(ExitStatus::Refusal))
        }
    }
}

/// What `cancel`, `start`, `move` and the marks share once their arguments are read: the engine opened for
/// `command`, `so` as [`opened`] says it, then `verb` on it with the command's clock and the section's
/// bound. Every refusal,
/// a ticket that is not waiting and a section held past the bound among them, is printed in the
/// command's frame and is its exit status.
pub fn request<T>(
    io: &mut Io,
    command: &str,
    so: &str,
    verb: impl FnOnce(&Engine, Clock, Duration) -> Result<T, Refusal>,
) -> Result<(Engine, T), ExitStatus> {
    let engine = opened(io, command, so)?;
    match verb(&engine, RealClock.now(), CANCEL_WAIT) {
        Ok(done) => Ok((engine, done)),
        Err(r) => Err(refusal(io, command, &r, Some(&engine))),
    }
}
