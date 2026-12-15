//! `robosled stop`.

use robosled_core::engine::stop::Stopped;
use robosled_core::memsample::Sampler;
use robosled_core::spec::HoldName;
use robosled_core::store::side::hold_id;

use crate::cmd::cancel::opened;
use crate::exit::{ExitStatus, Io};
use crate::support::{refusal, said};

/// Sends SIGTERM to the run of the live hold `hold`, through the engine, which signals only the
/// process the listing just confirmed. It writes nothing; a refusal sends nothing, 75.
pub fn run(hold: HoldName, io: &mut Io) -> ExitStatus {
    let engine = match opened(io, "stop", "so no hold is live") {
        Ok(engine) => engine,
        Err(status) => return status,
    };
    match engine.stop(&hold, &mut Sampler::new()) {
        Ok(Stopped { pid }) => {
            let id = hold_id(&hold).map_or_else(|| "?".into(), |id| id.format());
            let line = format!(
                "robosled: sent SIGTERM to pid {}, the run of hold {id}",
                pid.get()
            );
            said(io, &line)
        }
        Err(r) => refusal(io, "stop", &r, Some(&engine)),
    }
}
