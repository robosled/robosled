//! `robosled setup` and the top-level help as the binary prints them, with `PATH` a temporary
//! directory of fake agents that append their arguments to the file `calls` beside them.

#[path = "support/script.rs"]
mod script;

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A directory of its own for one test, with the fake programs in `bin`; removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("robosled-setup-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        Scratch(dir)
    }

    /// The fake agent `bin/<name>`: it appends `<name> <args>` to `calls`, then runs `more`.
    fn agent(&self, name: &str, more: &str) {
        let p = self.0.join("bin").join(name);
        let body = format!(
            "#!/bin/sh\nprintf '%s %s\\n' \"${{0##*/}}\" \"$*\" >> \"${{0%/*}}/../calls\"\n{more}\n"
        );
        script::script(&p, &body);
    }

    /// `robosled <args>` with only `PATH`, `HOME` and a state directory of this test's, its stdin
    /// `stdin`.
    fn start(&self, args: &[&str], stdin: Stdio) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_robosled"));
        cmd.args(args).env_clear().env("PATH", self.0.join("bin"));
        cmd.env("HOME", &self.0)
            .env("ROBOSLED_STATE_DIR", self.0.join("state"));
        cmd.stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.spawn().unwrap()
    }

    /// `robosled <args>` to its end, within 30 s: its exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        ended(self.start(args, Stdio::null()), Duration::from_secs(30))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `child`'s exit code, stdout and stderr; killed, and the test fails, past `within`.
fn ended(mut child: Child, within: Duration) -> (i32, String, String) {
    let deadline = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running after {within:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    let code = out.status.code().unwrap_or(-1);
    (code, text(out.stdout), text(out.stderr))
}

const SNIPPET: &str = "`robosled run --restart=yes -- <command>`";
const SKILL: &str = "or install the skill: npx skills add robosled/robosled\n";

/// With only `codex` on `PATH`: codex's two commands, how to undo them, its trust step and that
/// `--apply` runs them, no claude line, the snippet for every other agent and the skill, exit 0, and
/// without `--apply` nothing run (`without_apply_runs_nothing`). Mutations: print every agent's
/// commands; run them regardless of `--apply`; leave out the line after the commands.
#[test]
fn prints_commands_for_found_agents_only() {
    let s = Scratch::new("codex");
    s.agent("codex", "");
    let (code, out, _) = s.run(&["setup"]);
    let want = "  codex plugin marketplace add robosled/robosled\n  \
                codex plugin add robosled@robosled\n  \
                (Codex runs its hook once you trust it in /hooks, and again after each plugin update)\n  \
                (undo: codex plugin remove robosled@robosled; \
                codex plugin marketplace remove robosled)\n\
                robosled setup --apply runs the commands of each agent without the plugin.\n";
    let ok = code == 0 && out.contains(want) && !out.contains("claude");
    assert!(ok && out.contains(SNIPPET) && out.ends_with(SKILL), "{out}");
    assert!(!s.0.join("calls").exists());
}

/// With no agent on `PATH`, the snippet and the skill alone, exit 0.
#[test]
fn no_agent_prints_snippet() {
    let (code, out, _) = Scratch::new("none").run(&["setup"]);
    let ok = code == 0 && out.contains(SNIPPET) && out.ends_with(SKILL);
    assert!(ok && !out.contains("plugin"), "{out}");
}

/// `--apply` runs the commands in order and stops at the first that fails, saying which and how,
/// with 1. Mutation: go on after a failure (codex's commands run).
#[test]
fn apply_runs_in_order_and_stops_at_failure() {
    let s = Scratch::new("fails");
    s.agent("claude", "[ \"$2\" = install ] && exit 3; exit 0");
    s.agent("codex", "");
    let (code, _, err) = s.run(&["setup", "--apply"]);
    let calls = std::fs::read_to_string(s.0.join("calls")).unwrap();
    let want = "claude plugin list --json\n\
                claude plugin marketplace add robosled/robosled\n\
                claude plugin install robosled@robosled\n";
    assert_eq!((code, calls.as_str()), (1, want), "{err}");
    let said = "robosled: setup: claude plugin install robosled@robosled exited 3\n";
    assert!(err.ends_with(said), "{err}");
}

/// `--apply` with every command succeeding ends with doctor's report and exits with its status.
/// Mutation: exit 0 without running doctor.
#[test]
fn apply_ends_with_doctor_status() {
    let s = Scratch::new("doctor");
    s.agent("claude", "[ \"$2\" = list ] && echo '[]'; exit 0");
    let (code, out, err) = s.run(&["setup", "--apply"]);
    let ok = code == 0 && out.ends_with("no problems found\n");
    assert!(ok, "{out}{err}");
    let calls = std::fs::read_to_string(s.0.join("calls")).unwrap();
    let first = calls.starts_with("claude plugin list --json\nclaude plugin marketplace add ");
    assert!(
        first && calls.ends_with("claude plugin list --json\n"),
        "{calls}"
    );
}

/// An agent whose plugin is enabled is named and skipped, so its refusal of a repeated command cannot
/// keep the next agent from the hook. Mutations: run every agent's commands (claude's `add` ends it);
/// leave the marketplace out of claude's undo.
#[test]
fn apply_skips_an_agent_that_has_the_plugin() {
    let s = Scratch::new("skips");
    let list = r#"[{"id":"robosled@robosled","enabled":true}]"#;
    s.agent(
        "claude",
        &format!("[ \"$2\" = list ] && echo '{list}' || exit 1"),
    );
    s.agent(
        "codex",
        "[ \"$2\" = list ] && echo '{\"installed\":[]}'; exit 0",
    );
    let (code, out, err) = s.run(&["setup", "--apply"]);
    let calls = std::fs::read_to_string(s.0.join("calls")).unwrap();
    let want = "claude plugin list --json\ncodex plugin list --json\n\
                codex plugin marketplace add robosled/robosled\ncodex plugin add robosled@robosled\n";
    assert!(code == 0 && calls.starts_with(want), "{calls}{err}");
    let said = "\nclaude: looking for the plugin (up to 10s)\n\
                claude: skipped, it has the plugin robosled@robosled already\n\
                codex: looking for the plugin (up to 10s)\n";
    let undo = "\n  (undo: claude plugin uninstall robosled@robosled; \
                claude plugin marketplace remove robosled)\n";
    assert!(out.contains(said) && out.contains(undo), "{out}");
}

/// The plugin enabled for one project does not count: the commands, whose install is for the user,
/// run. An agent that gives no list is named with why, and its commands run too. Mutations: take a
/// project's entry for the user's (claude is skipped); say nothing of a list that failed.
#[test]
fn apply_installs_for_the_user_beside_a_project_or_no_answer() {
    let s = Scratch::new("scope");
    for (scope, why) in [
        ("project", ""),
        ("local", ""),
        (
            "",
            "claude: could not tell (exited 7); running its commands\n",
        ),
    ] {
        let _ = std::fs::remove_file(s.0.join("calls"));
        let list = format!(
            r#"[{{"id":"robosled@robosled","scope":"{scope}","enabled":true,"projectEnabled":true}}]"#
        );
        let list = match scope {
            "" => "exit 7".into(),
            _ => format!("echo '{list}'"),
        };
        s.agent("claude", &format!("[ \"$2\" = list ] && {list}; exit 0"));
        let (code, out, err) = s.run(&["setup", "--apply"]);
        let calls = std::fs::read_to_string(s.0.join("calls")).unwrap();
        let ran = calls.contains("claude plugin install robosled@robosled\n");
        assert!(code == 0 && ran && out.contains(why), "{scope}: {out}{err}");
        assert!(!out.contains("skipped"), "{scope}: {out}");
    }
}

/// A command that reads its stdin gets end of file, not setup's own stdin, which a test holds open
/// as an agent's tool would: setup stops with 1 within 5 s. Mutation: let the commands inherit
/// setup's stdin (the fake waits on the open pipe).
#[test]
fn apply_with_closed_stdin_stops() {
    let s = Scratch::new("stdin");
    s.agent("claude", "read line || exit 1");
    let mut child = s.start(&["setup", "--apply"], Stdio::piped());
    let _held = child.stdin.take();
    let (code, _, err) = ended(child, Duration::from_secs(5));
    assert!(code == 1 && err.contains(" exited 1\n"), "{err}");
}

/// `robosled` alone opens its usage with what robosled is, lists `setup`, and ends with where it
/// lives.
#[test]
fn usage_opens_with_definition_and_ends_with_url() {
    let (code, _, err) = Scratch::new("usage").run(&[]);
    let first = "robosled: a memory-aware queue for the heavy commands coding agents run in \
                 parallel\n";
    let ok = code == 64 && err.starts_with(first) && err.contains("\n  setup ");
    assert!(
        ok && err.ends_with("\nhttps://github.com/robosled/robosled\n"),
        "{err}"
    );
}

/// `doctor --help` gives `--clear` and `--reset` a line each.
#[test]
fn doctor_help_explains_clear_and_reset() {
    let (code, out, _) = Scratch::new("help").run(&["doctor", "--help"]);
    let ok = code == 0 && out.contains("\n  --clear  ");
    assert!(ok && out.contains("\n  --reset  "), "{out}");
}
