//! `robosled quiet` and `robosled no-stop`: a job's marks (PROTOCOL.md section 7.18).

use robosled_core::engine::Engine;
use robosled_core::engine::marks::{MarkKind, Marked, Target};

use crate::cli::Mark;
use crate::cmd::cancel::request;
use crate::exit::{ExitStatus, Io};
use crate::support::said;

/// Marks the waiting or running job `mark` names quiet: while it runs, no other job is admitted.
/// With `off` it removes the mark.
pub fn run(mark: Mark, io: &mut Io) -> ExitStatus {
    marked(mark, MarkKind::Quiet, io)
}

/// Marks the waiting or running job `mark` names do-not-stop: the watchdog never stops it. With
/// `off` it removes the mark.
pub fn no_stop(mark: Mark, io: &mut Io) -> ExitStatus {
    marked(mark, MarkKind::NoStop, io)
}

/// Sets or removes the mark `kind` of the job a ticket's or a hold's id names, in the section.
/// Exit 0 once marked (or already) or unmarked; nothing live to mark, no mark to remove, a state
/// directory that cannot be used and a section held past its bound are refusals, 75.
fn marked(Mark { id, off }: Mark, kind: MarkKind, io: &mut Io) -> ExitStatus {
    let command = match (kind, off) {
        (MarkKind::Quiet, false) => "quiet",
        (MarkKind::Quiet, true) => "quiet --off",
        (MarkKind::NoStop, false) => "no-stop",
        (MarkKind::NoStop, true) => "no-stop --off",
    };
    let verb = |e: &Engine, now, bound| e.mark(Target(id), kind, !off, now, bound);
    let outcome = match request(io, command, "so nothing is waiting or running", verb) {
        Ok((_, outcome)) => outcome,
        Err(status) => return status,
    };
    let id = id.format();
    let line = match (kind, outcome) {
        (_, Marked::Set { already: true }) => format!("{id} was already marked"),
        (MarkKind::Quiet, Marked::Set { .. }) => {
            format!("quiet window set for {id}: while it runs, no other job starts")
        }
        (MarkKind::NoStop, Marked::Set { .. }) => {
            format!("{id} marked do-not-stop: the watchdog will not stop it")
        }
        (MarkKind::Quiet, Marked::Removed(_)) => format!("quiet window removed from {id}"),
        (MarkKind::NoStop, Marked::Removed(_)) => format!("do-not-stop removed from {id}"),
    };
    said(io, &format!("robosled: {line}"))
}
