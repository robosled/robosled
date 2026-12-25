//! A run this machine cannot take, because it lacks something of its label's `needs`: it takes no
//! place in the queue here, goes to a peer that has them, and is refused when none is left.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use robosled_core::engine::errors::Refusal;
use robosled_core::engine::report::SentRun;
use robosled_core::engine::tunables::line_s;
use robosled_core::needs::is_check;
use robosled_core::spec::{Pid, TicketId, WallNs};
use robosled_sys::event::EventLoop;

use super::super::offer::lacks;
use super::super::send::Away;
use super::{Kept, NO_ROOM, Pool, Turn};
use crate::cmd::run::wait::{Around, Waited, signal};
use crate::exit::Io;
use crate::support::RealClock;
use crate::text::escaped;

/// The longest the wait sleeps: a peer's deadline and the run's end are read this often.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// How long a peer that is slow or was lost is asked again, and how often at most.
const ASKED_FOR: Duration = Duration::from_secs(60);
const ASKED_EVERY: Duration = Duration::from_secs(5);

/// What this machine lacks of `needs`, as a line names it; `None` when it can take the run. Only a
/// check that said no counts: one that gave no answer is said.
pub fn lacks_here(needs: &[String], io: &mut Io) -> Option<String> {
    let found = lacks(needs);
    for check in &found.silent {
        let line = format!("robosled: {check} here, so it is not counted as missing");
        let _ = io.err(&escaped(line));
    }
    let how = |n: &String| if is_check(n) { "failed" } else { "not found" };
    let named = found.failed.iter().map(|n| format!("{n} {}", how(n)));
    let named = named.collect::<Vec<_>>().join(", ");
    Some(named).filter(|n| !n.is_empty())
}

/// Says of a run that `lacks` something here, after `rest`, why each peer in `kept` did not take it.
pub fn nowhere(lacks: &str, rest: &[String], kept: &Kept, io: &mut Io) -> Waited<'static> {
    let each = kept.declined.iter().map(|(n, why)| format!("{n}: {why}"));
    let each: Vec<_> = rest.iter().cloned().chain(each).collect();
    say(lacks, &each.join("; "), io);
    Waited::Nowhere
}

fn say(lacks: &str, rest: &str, io: &mut Io) {
    let line = format!("robosled: cannot run here: {lacks}; {rest}");
    let _ = io.err(&escaped(line));
}

impl Pool<'_> {
    /// Adds `more` to the run's `--timeout`: what the checks took is not its wait.
    pub fn allow(&mut self, more: Duration) {
        self.end = self.end.map(|end| end + more);
        self.kept.end = self.end;
    }

    /// Asks every peer at once and gives the run to the first of the order that admits it, however
    /// long that takes: it `lacks` something here, so nothing is compared with this machine. Without
    /// a peer left, or at the end of `--timeout`, it says what is missing where: `Nowhere`. A
    /// peer that is slow, or lost while the run waits there, is asked again for a minute, each time; any
    /// other that does not take the run leaves at once. A run that may not leave is refused so too.
    pub fn away(
        &mut self,
        lacks: &str,
        arrival: Option<WallNs>,
        corner: &Path,
        events: &mut EventLoop,
        io: &mut Io,
    ) -> Waited<'static> {
        let now = RealClock.now().wall;
        // Longer than any forecast: every peer with room is better, and the machine order picks.
        self.w_here = Some(Duration::MAX);
        self.first_arrival = arrival.or(Some(now));
        let names: Vec<_> = (self.hosts.iter().map(|(n, _)| n.as_str().to_owned())).collect();
        self.id = Pid::new(std::process::id().into()).map(|pid| TicketId {
            order_key: u64::try_from(now.0).unwrap_or(0),
            pid,
            seq: 0,
        });
        let seen = Away::publish(
            corner,
            &SentRun {
                id: self.id.as_ref().map_or_else(String::new, TicketId::format),
                label: self.offer.label.clone(),
                host: names.join(", "),
                since_ns: now.0,
                asking: true,
            },
        );
        let (mut slow, mut next_line) = (BTreeMap::new(), Instant::now());
        loop {
            let now = Instant::now();
            // Nobody is asked before it is known that the run may leave.
            let leaves = match self.may_leave() {
                Some(Err(why)) => {
                    let why = format!("it may not leave: {why}");
                    return nowhere(lacks, &[why], self.kept, io);
                }
                leaves => leaves.is_some(),
            };
            let unstarted = match leaves {
                true => self.offer(now, false).into_iter(),
                false => Vec::new().into_iter(),
            };
            let unstarted =
                unstarted.map(|n| (n, now, false, Turn::Slow("ssh did not start here".into())));
            let ended = self.turns(now).into_iter();
            let ended = ended.map(|(n, s, turn)| (n, s.opened, s.answered, turn));
            for (name, opened, answered, turn) in ended.chain(unstarted) {
                // One that had the run for longer has a minute of its own again.
                if answered && now - opened >= ASKED_FOR {
                    slow.remove(&name);
                }
                let (why, first) = match turn {
                    Turn::Slow(why) => (why, Some(opened)),
                    Turn::Declined(why) => (why, None),
                    Turn::Asleep => ("asleep".into(), None),
                    _ if answered => ("lost while the run waited there".into(), Some(now)),
                    _ => (
                        "asleep, unreachable or without Robosled".into(),
                        slow.get(&name).copied(),
                    ),
                };
                let Some(first) = first else {
                    self.kept.decline(&name, why);
                    continue;
                };
                if !slow.contains_key(&name) {
                    let line =
                        format!("robosled: {name}: {why}; asking it again for up to a minute");
                    let _ = io.err(&escaped(line));
                }
                if now - *slow.entry(name.clone()).or_insert(first) >= ASKED_FOR {
                    self.kept.decline(&name, why);
                } else {
                    let next = (opened + ASKED_EVERY, ASKED_EVERY);
                    self.kept.backoff.insert(name, next);
                }
            }
            let mut left = names.clone();
            left.retain(|n| !self.kept.declined.contains_key(n));
            if left.is_empty() || self.end.is_some_and(|end| now >= end) {
                let late: Vec<_> = left.iter().map(|n| format!("{n}: {NO_ROOM}")).collect();
                return nowhere(lacks, &late, self.kept, io);
            }
            if leaves && now >= next_line {
                say(lacks, &format!("asking {}", left.join(", ")), io);
                next_line = now + Duration::from_secs(line_s());
            }
            if seen.as_ref().is_some_and(Away::cancelled) {
                return Waited::Refused(Refusal::Cancelled);
            }
            if let Some(mut taken) = self.taken() {
                taken.ask.w_here = None;
                return Waited::Sent(Box::new(taken));
            }
            self.register(events);
            if let Some(sig) = signal(events, LOOK_EVERY) {
                return Waited::Interrupted(sig);
            }
        }
    }
}
