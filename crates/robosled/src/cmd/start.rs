//! `robosled start`.

use robosled_core::engine::cancel::TicketRef;
use robosled_core::memsample::Sampler;
use robosled_core::spec::{WallNs, format_mib};

use crate::cmd::cancel::{NO_TICKET, request};
use crate::exit::{ExitStatus, Io};
use crate::support::{ANSWER_WAIT, RealClock, await_ticket_gone, said};
use crate::text::label_text;

/// Publishes a start request for the waiting ticket `target` (PROTOCOL.md section 7.16), then
/// waits outside the section, up to 8 s, for the ticket's own run to admit itself with a forced
/// hold, and says so of one admitted in its turn meanwhile. The refusals are cancel's; a run that
/// does not answer in time is no refusal, exit 0.
pub fn run(target: TicketRef, io: &mut Io) -> ExitStatus {
    let TicketRef::Id(id) = target else {
        // The parser names a ticket to start by its id only.
        let said = io.err("robosled: start takes a ticket id");
        return said.err().unwrap_or(ExitStatus::Usage);
    };
    let engine = match request(io, "start", NO_TICKET, |e, now, bound| {
        e.start_now(&id, now, bound)
    }) {
        Ok((engine, _)) => engine,
        Err(status) => return status,
    };
    let ticket = id.format();
    if !await_ticket_gone(&engine, &id, ANSWER_WAIT) {
        return said(
            io,
            &format!(
                "robosled: ticket {ticket}: asked; the run has not answered yet. A run started by \
                 an older robosled never will; see robosled status"
            ),
        );
    }
    // The run publishes its hold before its ticket goes, so a snapshot read now shows it.
    let snap = engine.snapshot(Some(&mut Sampler::new()), || RealClock.now());
    let mut holds = snap.map(|s| s.holds).unwrap_or_default().into_iter();
    // Its own attempt: one stopped before has the same pid and arrival, and a descendant may keep
    // that hold live after its command has ended.
    let arrived = |a: WallNs| u64::try_from(a.0) == Ok(id.order_key);
    let own =
        holds.find(|h| h.pid == id.pid && !h.child_exited && h.arrival_ns.is_some_and(arrived));
    let line = match own {
        Some(h) if !h.forced => format!(
            "robosled: {} started in its turn",
            label_text(h.label.as_bytes())
        ),
        Some(h) => format!(
            "robosled: {} started now, out of turn; its full need ({}) still counts",
            label_text(h.label.as_bytes()),
            format_mib(h.asked)
        ),
        None => format!(
            "robosled: ticket {ticket} left the queue and no command of its run is in the \
             budget (cancelled, withdrawn, finished, or running outside the budget)"
        ),
    };
    said(io, &line)
}
