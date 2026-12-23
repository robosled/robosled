//! `robosled move`.

use crate::cli::MoveOpts;
use crate::cmd::cancel::{NO_TICKET, request};
use crate::exit::{ExitStatus, Io};
use crate::support::said;

/// Changes a waiting ticket's place in the queue by publishing its order override (PROTOCOL.md
/// section 13.3), never touching the ticket or its run. A ticket or a reference that is not
/// waiting is refused, and nothing is moved.
pub fn run(opts: MoveOpts, io: &mut Io) -> ExitStatus {
    let MoveOpts { ticket, place } = opts;
    match request(io, "move", NO_TICKET, |e, now, bound| {
        e.move_ticket(ticket, place, now, bound)
    }) {
        Ok((_, m)) => said(io, &format!("robosled: moved ticket {}", m.id.format())),
        Err(status) => status,
    }
}
