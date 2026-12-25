//! `robosled setup [--apply]`: the commands that install robosled's hook for the coding agents on
//! `PATH`, and for every other agent the lines for the instructions file it reads; `--apply` runs
//! those commands for each agent without the plugin, then `doctor`. The agents, their plugin and the
//! hook's `python3`, which `doctor` reports too.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use robosled_sys::spawn::{Captured, Exit, Input, Output, capture, is_executable};
use serde_json::Value;

use crate::cli::DoctorOpts;
use crate::exit::{ExitStatus, Io};
use crate::text::escaped;

type Env = (OsString, OsString);

/// What an agent without the plugin adds to the instructions file it reads.
pub const AGENTS_SNIPPET: &str = "Heavy commands (test suites, builds, type checks) run under \
robosled, which starts each one when the
machine has the memory it needs: `robosled run --restart=yes -- <command>`. Use --restart=no for a
command that changes anything outside its own output (migrations, deploys, pushes). If robosled says
a command was stopped for memory, it runs it again by itself: do not run it again or change code.";

/// The plugin's id in both agents, as a literal for `concat!`.
macro_rules! plugin {
    () => {
        "robosled@robosled"
    };
}

/// The plugin's id in both agents.
pub const PLUGIN: &str = plugin!();

/// Codex runs a plugin's hook only once the user trusts it, which its CLI cannot show.
pub const CODEX_TRUST: &str =
    "Codex runs its hook once you trust it in /hooks, and again after each plugin update";

/// An agent that loads the plugin's hook: its program, the commands that install the plugin, in
/// order, each split on its spaces, and what to know after them.
pub type Agent = (&'static str, [&'static str; 2], &'static [&'static str]);
pub const AGENTS: [Agent; 2] = [
    (
        "claude",
        [
            "claude plugin marketplace add robosled/robosled",
            concat!("claude plugin install ", plugin!()),
        ],
        &[concat!(
            "undo: claude plugin uninstall ",
            plugin!(),
            "; claude plugin marketplace remove robosled"
        )],
    ),
    (
        "codex",
        [
            "codex plugin marketplace add robosled/robosled",
            concat!("codex plugin add ", plugin!()),
        ],
        &[
            CODEX_TRUST,
            concat!(
                "undo: codex plugin remove ",
                plugin!(),
                "; codex plugin marketplace remove robosled"
            ),
        ],
    ),
];

/// Whether the plugin is installed and enabled, as the agent's own `plugin list --json` says.
pub enum PluginState {
    Enabled,
    /// Enabled for the current project alone, so not in the user's other projects.
    ProjectOnly,
    Absent,
    CouldNotTell(String),
}

/// The first executable file named `name` in an absolute entry of `path`.
fn find(name: &str, path: &OsStr) -> Option<PathBuf> {
    let dirs = std::env::split_paths(path).filter(|d| d.is_absolute());
    dirs.map(|d| d.join(name)).find(|p| is_executable(p))
}

/// The agents with a program on `path`.
pub fn detect_agents(path: &OsStr) -> Vec<Agent> {
    AGENTS
        .into_iter()
        .filter(|a| find(a.0, path).is_some())
        .collect()
}

/// What a program that [`captured`] gave up on is said to have given.
pub(crate) const TIMED_OUT: &str = "no answer within 10s";

/// `program args` to its end with stdin `/dev/null`, in a process group of its own that is killed
/// after 10 s: an agent's program can be a wrapper whose own child holds the output open.
pub(crate) fn captured(program: &OsStr, args: &[OsString], env: &[Env]) -> io::Result<Captured> {
    let limit = Duration::from_secs(10);
    capture(
        program,
        args,
        env,
        Input::Null,
        Output::Captured,
        limit,
        1 << 20,
    )
}

/// [`captured`] of `program args`: its output when it exits 0, else why it gave none.
fn answer(program: &OsStr, args: &[&str], env: &[Env]) -> Result<Captured, String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    match captured(program, &args, env) {
        Ok(c) if c.exit == Exit::Code(0) => Ok(c),
        Ok(c) => Err(failed(&c)),
        Err(e) if e.kind() == ErrorKind::TimedOut => Err(TIMED_OUT.into()),
        Err(e) => Err(e.to_string()),
    }
}

/// How the program of `c` ended, and the last line it left on stderr, if any.
pub(crate) fn failed(c: &Captured) -> String {
    let how = match c.exit {
        Exit::Code(n) => format!("exited {n}"),
        Exit::Signal(n) => format!("was killed by signal {n}"),
    };
    match last_line(&c.stderr) {
        line if line.is_empty() => how,
        line => format!("{how}: {line}"),
    }
}

/// The last line of `bytes`, escaped for a terminal.
pub(crate) fn last_line(bytes: &[u8]) -> String {
    let line = bytes.trim_ascii().rsplit(|&b| b == b'\n').next();
    escaped(line.unwrap_or_default())
}

/// The plugin's state in `agent`, from its `plugin list --json` run with `env`. Claude Code lists
/// an array of `{id, scope, enabled}`, an entry per scope, a project's enabled only inside it; Codex
/// an object whose `installed` array holds `{pluginId, enabled}`.
pub fn plugin_state(agent: Agent, env: &[Env]) -> PluginState {
    let out = match answer(agent.0.as_ref(), &["plugin", "list", "--json"], env) {
        Ok(c) => c.stdout,
        Err(why) => return PluginState::CouldNotTell(why),
    };
    let v: Value = serde_json::from_slice(&out).unwrap_or_default();
    let (list, key) = match agent.0 {
        "claude" => (v.as_array(), "id"),
        _ => (v.get("installed").and_then(Value::as_array), "pluginId"),
    };
    let Some(list) = list else {
        return PluginState::CouldNotTell("its list is not in the shape known".into());
    };
    let ours = |e: &Value| e[key] == PLUGIN && e["enabled"] == true;
    let project = |e: &Value| e["scope"] == "project" || e["scope"] == "local";
    let found: Vec<&Value> = list.iter().filter(|e| ours(e)).collect();
    if found.is_empty() {
        PluginState::Absent
    } else if found.iter().all(|e| project(e)) {
        PluginState::ProjectOnly
    } else {
        PluginState::Enabled
    }
}

/// The `python3` the hook runs with, found on `path`: its version and whether the hook can use it.
pub fn python_line(path: &OsStr) -> String {
    let Some(python) = find("python3", path) else {
        return "python3: not found; the hook cannot run (on macOS: xcode-select --install)".into();
    };
    let env: Vec<Env> = std::env::vars_os().collect();
    let out = match answer(python.as_os_str(), &["--version"], &env) {
        Ok(c) => [c.stdout, c.stderr].concat(),
        Err(why) => return format!("python3: could not tell its version ({why})"),
    };
    let text = String::from_utf8_lossy(&out);
    let version = text.trim().strip_prefix("Python ").unwrap_or_default();
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) if (major, minor) >= (3, 9) => format!("python3 {version}: ok"),
        (Some(_), Some(_)) => format!("python3 {version}: the hook needs 3.9 or newer"),
        _ => format!("python3: could not tell its version ({})", last_line(&out)),
    }
}

/// Prints the commands for the agents found and the snippet for the others; with `apply`, runs the
/// commands in order for each agent whose plugin is not enabled for the user, each with stdin
/// `/dev/null`, stops at the first that fails (1), and after them all runs `doctor`, whose status it
/// exits with.
pub fn run(apply: bool, io: &mut Io) -> ExitStatus {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let agents = detect_agents(&path);
    let mut text = String::new();
    for (name, commands, after) in &agents {
        text += &format!("For {name}:\n");
        for c in commands {
            text += &format!("  {c}\n");
        }
        for line in *after {
            text += &format!("  ({line})\n");
        }
    }
    if !agents.is_empty() {
        text += "robosled setup --apply runs the commands of each agent without the plugin.\n";
    }
    text += &format!(
        "\nFor any other agent, add this to the instructions file it reads:\n\n{AGENTS_SNIPPET}\n\n\
         or install the skill: npx skills add robosled/robosled"
    );
    if let Err(s) = io.out(&text) {
        return s;
    }
    if !apply {
        return ExitStatus::Ok;
    }
    let env: Vec<Env> = std::env::vars_os().collect();
    for agent in agents {
        let (name, commands, _) = agent;
        if let Err(s) = io.out(&format!("{name}: looking for the plugin (up to 10s)")) {
            return s;
        }
        let state = plugin_state(agent, &env);
        let said = match &state {
            PluginState::Enabled => io.out(&format!(
                "{name}: skipped, it has the plugin {PLUGIN} already"
            )),
            PluginState::CouldNotTell(why) => io.out(&format!(
                "{name}: could not tell ({why}); running its commands"
            )),
            PluginState::ProjectOnly | PluginState::Absent => Ok(()),
        };
        if let Err(s) = said {
            return s;
        }
        if matches!(state, PluginState::Enabled) {
            continue;
        }
        let program = find(name, &path).unwrap_or_default();
        for c in commands {
            let args = c.split(' ').skip(1);
            let status = Command::new(&program)
                .args(args)
                .stdin(Stdio::null())
                .status();
            let failed = match status {
                Ok(s) if s.success() => continue,
                Ok(s) => s
                    .code()
                    .map_or("was killed by a signal".into(), |n| format!("exited {n}")),
                Err(e) => format!("did not start: {e}"),
            };
            let said = io.err(&format!("robosled: setup: {c} {failed}"));
            return said.err().unwrap_or(ExitStatus::Problem);
        }
    }
    crate::cmd::doctor::run(&DoctorOpts::default(), io)
}
