# Robosled for coding agents

Claude Code and Codex load Robosled's plugin: its hook refuses a bare heavy command once and offers it
back wrapped in `robosled run`. `robosled setup` prints the commands that install it for the agents on
your `PATH`, and `robosled setup --apply` runs them for each agent that does not have the plugin enabled
for you; one enabled for a single project does not count. Every other agent gets the same rule as a
paragraph in the instructions file it reads:

```markdown
Heavy commands (test suites, builds, type checks) run under robosled, which starts each one when the
machine has the memory it needs: `robosled run --restart=yes -- <command>`. Use --restart=no for a
command that changes anything outside its own output (migrations, deploys, pushes). If robosled says
a command was stopped for memory, it runs it again by itself: do not run it again or change code.
```

This is the paragraph `robosled setup` prints, word for word; a test keeps the two equal.

## The plugin

For Claude Code:

```sh
claude plugin marketplace add robosled/robosled
claude plugin install robosled@robosled
```

For Codex:

```sh
codex plugin marketplace add robosled/robosled
codex plugin add robosled@robosled
```

Codex runs a plugin's hook only once you trust it in `/hooks`, and again after each update of the
plugin. The hook runs with `python3` (3.9 or newer); without it the hook cannot run and the command
runs unguarded.

To remove the plugin and its marketplace from Claude Code:

```sh
claude plugin uninstall robosled@robosled
claude plugin marketplace remove robosled
```

From Codex:

```sh
codex plugin remove robosled@robosled
codex plugin marketplace remove robosled
```

Do not rely on this plugin in Grok's terminal app or in Factory Droid. Both can load plugins made for Claude
Code, but Grok names the hook's input fields differently, and Droid the shell tool, so the hook does not
recognise the command and it runs unguarded. Use [the skill](#the-skill) there.

## Gemini CLI and Copilot CLI: an untested hook

The same hook script can refuse a bare heavy command in Gemini CLI and in Copilot CLI. It follows
their documentation as of 2026-12-23 (Gemini CLI 0.74.1, Copilot CLI 1.0.129) and is tested only
against payloads written from it: **no run in either program has confirmed it**. So `robosled setup`
does not install it and `robosled doctor` does not report it. Without it, both take the paragraph
above.

To try it, clone this repository (v1.0.2 and older do not have it), put the clone's path in place of
`/path/to/robosled`, and restart the agent.

For Gemini CLI, merge this into `~/.gemini/settings.json`; to remove it, delete the entry:

```json
{
  "hooks": {
    "BeforeTool": [
      {
        "matcher": "run_shell_command",
        "hooks": [
          {
            "name": "robosled",
            "type": "command",
            "command": "python3 \"/path/to/robosled/integrations/claude-code/hooks/robosled_hook.py\" gemini || true",
            "timeout": 10000
          }
        ]
      }
    ]
  }
}
```

Gemini CLI skips this hook, without a message, in a folder you have not trusted.

For Copilot CLI, save this as `~/.copilot/hooks/robosled.json` (`$COPILOT_HOME/hooks/` when that is
set); to remove it, delete the file:

```json
{
  "version": 1,
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "command": "python3 \"/path/to/robosled/integrations/claude-code/hooks/robosled_hook.py\" copilot || true",
            "timeout": 10
          }
        ]
      }
    ]
  }
}
```

Keep `|| true`: both programs can deny a shell command when its hook fails, so without it a missing
`python3` or a moved clone could block every one. For the same reason, do not install the Claude Code
plugin in Copilot CLI: its command has no such guard.

To check the hook, ask the agent to run `cargo test` in an empty folder (one you trust, for Gemini CLI).
A working hook refuses it with a message that starts with `robosled:`. If the command runs instead, the
hook does not work: remove it, and please open an issue. The hook refuses a command once per session, so
check again in a new one.

## The skill

An agent that loads Agent Skills can install Robosled's skill instead:

```sh
npx skills add robosled/robosled
```

Grok's terminal app reads such skills only from your home directory, so add `-g` for it:

```sh
npx skills add robosled/robosled -g
```

The skill ([`skills/robosled/SKILL.md`](../skills/robosled/SKILL.md)) checks whether Robosled fits the
machine, installs it after asking, wraps the heavy commands the agent runs (never the project's
shared scripts), and verifies one wrapped run. `robosled setup` prints this command but never runs it.

## Choosing `--restart`

- `--restart=yes`: the command only reads the code and writes its own output (tests, builds, type
  checks, linters). Under memory danger Robosled may stop it and run it again by itself.
- `--restart=no`: the command changes something outside its own output (a migration, a deploy, a
  push). It is never stopped and never run twice.

## What an agent sees

A command admitted at once prints nothing of Robosled's. A command that waited, or was stopped, gets
lines on stderr:

- `robosled: memory stop 1 of 3: … This is not a failure of its code …; do not run it again`: Robosled
  stopped the command and starts it again itself.
- at the end, `robosled: <label> peaked at <size>; its next run reserves <size>`, or `…; its need is
  fixed at <size>` for a command whose need `--mem` or a pin sets: what the next run of the same
  command will wait for.

## Checking the setup

```sh
robosled doctor
```

Its `agents` section says, for Claude Code and Codex, whether the plugin is installed, and whether the
`python3` the hook runs with is new enough. It never changes the exit status.

Run this check inside the same sandbox the agent uses for builds. On macOS a sandbox can
allow Robosled to measure the command and its workers while denying the full process list.
It may also allow a cached Mach memory reading while denying swap counters. In that case
admission can work even though the watchdog cannot detect memory danger. Near the limit,
a concurrent job may wait for a fresh reading or exit 75 with `--no-wait`.
