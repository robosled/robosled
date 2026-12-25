//! A peer's answer to an offer: whether it can take the run, what its store already has, and
//! whether a workspace is prepared for it.

use std::ffi::OsStr;

use robosled_core::spec::{Label, MAX_LABEL_BYTES, PoolName};
use robosled_sys::spawn::{Search, is_executable, resolve};

use super::corner::{Corner, class};
use super::wire::{OfferRequest, PeerEvent, valid_id, valid_relative};

/// Validates the offer and answers it, reading only: `missing` names each need not found on
/// `PATH`, and the command's program when it has no slash; `bases` are the store's of `repo`
/// when there is one; `prepared` says a free workspace is stamped with the key.
pub fn answer_offer(req: &OfferRequest, corner: &Corner) -> PeerEvent {
    // Checks against a caller bug, not an adversary: names and paths that stay in the corner, a
    // key that is an object id or none, and the label as `robosled run` takes it.
    let valid = PoolName::new(&req.caller).is_some()
        && PoolName::new(&req.repo).is_some()
        && valid_relative(&req.subdir)
        && matches!(req.restart.as_str(), "yes" | "no")
        && Label::new(req.label.clone().into_bytes()).is_ok()
        && req.key.as_deref().is_none_or(valid_id);
    let Some(program) = req.argv.first().filter(|_| valid) else {
        return PeerEvent::Withdrawn {
            why: "invalid".into(),
        };
    };
    let mut missing: Vec<String> = req.needs.iter().filter(|n| !found(n)).cloned().collect();
    if !program.contains('/') && !found(program) && !missing.contains(program) {
        missing.push(program.clone());
    }
    let class = class(req.prepare.as_deref());
    let key = req.key.as_deref();
    let prepared = key.is_some_and(|key| corner.prepared(&req.repo, &class, key));
    let bases = corner.bases(&req.repo).unwrap_or_default();
    PeerEvent::Offer {
        missing,
        bases,
        prepared,
        prepare_s: (req.prepare.as_ref())
            .and_then(|_| corner.typical_s(&prepare_label(&req.label))),
        machine: robosled_sys::host::machine_name(),
    }
}

/// The label of a stage's `prepare` for runs labelled `label`, cut so that it is one.
pub fn prepare_label(label: &str) -> String {
    let kept = label.floor_char_boundary(MAX_LABEL_BYTES - ":prepare".len());
    format!("{}:prepare", &label[..kept])
}

/// Whether `name` is found as the spawn primitive finds a program, and is executable.
fn found(name: &str) -> bool {
    resolve(OsStr::new(name), Search::NoRelativeEntries).is_ok_and(|p| is_executable(&p))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::super::corner::fixture::{Scratch, until};
    use super::super::corner::{Want, class};
    use super::super::wire::POOL;
    use super::*;

    const REPO: &str = "examplemac";

    fn offer() -> OfferRequest {
        OfferRequest {
            pool: POOL,
            nonce: "ab".repeat(16),
            caller: "alpha".into(),
            repo: REPO.into(),
            label: "unit".into(),
            argv: vec!["sh".into()],
            subdir: String::new(),
            restart: "no".into(),
            mem_mib: None,
            timeout_s: None,
            age_ms: 0,
            needs: vec![],
            prepare: Some("make deps".into()),
            key: Some("ab".repeat(32)),
            stage: false,
            ahead_of: None,
        }
    }

    /// The offer's `missing`, `bases` and `prepared`; it panics on another answer.
    fn read(req: &OfferRequest, corner: &Corner) -> (Vec<String>, Vec<String>, bool) {
        match answer_offer(req, corner) {
            PeerEvent::Offer {
                missing,
                bases,
                prepared,
                ..
            } => (missing, bases, prepared),
            other => panic!("{other:?}"),
        }
    }

    /// A need missing from `PATH` is named, and so is a command whose program has no slash; a
    /// program with one is not looked up. Mutation: look up no need.
    #[test]
    fn missing_need_named() {
        let s = Scratch::new("missing");
        let corner = Corner::new(&s.state());
        let mut req = offer();
        req.needs = vec!["sh".into(), "no-such-need".into()];
        req.argv = vec!["no-such-program".into()];
        assert_eq!(read(&req, &corner).0, ["no-such-need", "no-such-program"]);
        (req.needs, req.argv) = (vec!["sh".into()], vec!["./no-such-program".into()]);
        assert!(read(&req, &corner).0.is_empty());
    }

    /// No bases for a new repository, whose directory is not made, and the store's for a known
    /// one; `prepared` only for a free workspace stamped with the key. Mutations: open the store
    /// to read it; count a held workspace.
    #[test]
    fn bases_and_prepared() {
        let s = Scratch::new("answer");
        let corner = Corner::new(&s.state());
        let req = offer();
        assert_eq!(read(&req, &corner), (vec![], vec![], false));
        assert!(!s.state().exists());
        let repo = s.repo();
        let snap = repo.snapshot(&[("a", "1")]);
        let store = corner.store(REPO).unwrap();
        let (pack, n) = repo.pack(&snap, &[]);
        store.add_pack(&pack, n, "alpha", &snap).unwrap();
        let ws = corner.take(REPO, &class(Some("make deps")), Want::default());
        let ws = ws.unwrap();
        std::fs::write(&ws.stamp, format!("{} 3\n", "ab".repeat(32))).unwrap();
        assert_eq!(read(&req, &corner), (vec![], vec![snap.clone()], false));
        drop(ws);
        until(|| read(&req, &corner) == (vec![], vec![snap.clone()], true));
        let other = OfferRequest {
            key: Some("cd".repeat(32)),
            ..offer()
        };
        assert!(!read(&other, &corner).2);
    }

    /// `prepare_s` is the typical time of the label's `prepare` in the log here, which a stage logs
    /// under a label of its own. Mutation: read the log of the label itself.
    #[test]
    fn prepare_time_is_its_own() {
        let s = Scratch::new("prepare-time");
        drop(robosled_core::store::Store::open(&s.state()).ok().unwrap());
        let run = |label, s| {
            format!(
                "{{\"time_ns\":1,\"label\":\"{label}\",\"waited_s\":0,\"ran_s\":{s},\"exit\":0}}\n"
            )
        };
        std::fs::create_dir_all(s.state().join("log")).unwrap();
        let log = run("unit", 200) + &run("unit:prepare", 13);
        std::fs::write(s.state().join("log/runs.jsonl"), log).unwrap();
        let PeerEvent::Offer { prepare_s, .. } = answer_offer(&offer(), &Corner::new(&s.state()))
        else {
            panic!("declined");
        };
        assert_eq!(prepare_s, Some(13));
    }

    /// A caller, subdir, key or label that `robosled run` would not take is `invalid`. Mutation:
    /// take a key unchecked.
    #[test]
    fn offer_answers_its_protocol() {
        let corner = Corner::new(Path::new("/nonexistent"));
        let why = |change: fn(&mut OfferRequest)| {
            let mut req = offer();
            change(&mut req);
            match answer_offer(&req, &corner) {
                PeerEvent::Withdrawn { why } => why,
                other => panic!("{other:?}"),
            }
        };
        let invalid: [fn(&mut OfferRequest); 4] = [
            |r| r.caller = "../x".into(),
            |r| r.subdir = "/a".into(),
            |r| r.key = Some(format!("-x{}", "0".repeat(62))),
            |r| r.label = "x".repeat(129),
        ];
        for change in invalid {
            assert_eq!(why(change), "invalid");
        }
    }
}
