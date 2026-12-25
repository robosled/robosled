# robosled for Claude Code and Codex

One plugin with one `PreToolUse` hook, for Claude Code and Codex. When an agent is about to run a
heavy test or build command bare, the hook refuses it once and offers the same command back under
robosled:

```text
agent:   go test -race ./...
hook:    robosled: several agents share this machine's memory, and this command is one of the
         heavy ones. Run it with the `robosled run --restart=yes --` prefix inserted, ...
         robosled run --restart=yes -- go test -race ./...
agent:   robosled run --restart=yes -- go test -race ./...
```

The offered command starts when the machine has the memory for it, so four sessions that each start
a test suite do not pile four suites onto a machine that is already short; if memory still runs out,
robosled stops the newest commands and restarts them by itself, which `--restart=yes` allows: every
command the hook recognises is a test suite or a build, safe to kill at any moment and run again
from scratch. The refusal tells the agent to change it to `--restart=no` when the tests or their
setup or teardown scripts touch a shared database, external services or shared files. robosled
labels the command on its own, so the offer carries no label. It goes through your permission rules
like any command you type: the hook only refuses, it never approves anything.

## Install

1. Install robosled itself and put it on `PATH`
   ([the main README's Install section](../../README.md#install) has the archives):

   ```sh
   brew install robosled/tap/robosled
   ```

2. Add the plugin to Claude Code:

   ```sh
   claude plugin marketplace add robosled/robosled
   claude plugin install robosled@robosled
   ```

   The marketplace entry serves the plugin from the release tag it names, not from `main`. It needs
   Claude Code 2.1.69 or newer. Add the marketplace as shown, without a tag: the entry in a tagged
   copy still names the release before it.

A run whose label may go to another machine of a [pool](../../README.md#run-on-your-other-machines-a-peer-pool-over-ssh)
goes only when the hook has understood the line up to it. The offer names the variables the line sets,
`PATH` aside: `A=1 go test ./...` is offered as `A=1 robosled run --restart=yes --needs-env A -- go test ./...`,
which stays on this machine unless the label's `env` in `needs.toml` names `A`. Only assignments, `export` and
`cd` are understood: after any other command (`npm ci && ...`, `source x; ...`), in a loop, or on a line with
`$(...)`, braces or a comment, the offer says `--where local`.
A command that is already under `robosled run` is refused once too, when the offer for it would have one of the two
options and it has neither, or names too few variables: `npm ci && robosled run --restart=yes -- npm test` is, `robosled run --restart=yes -- npm test`
is not.

There is nothing to configure: robosled learns how much memory each command needs from its past
runs.

The hook needs `python3` (3.9 or newer) and nothing else. Without `python3` the agent's hook
call fails and the command runs without the guard; `robosled doctor` reports it. The hook does
nothing on a machine where `robosled` is not on `PATH`, and runs nothing, not even `robosled`
(the one on `PATH` may be a repository's own).

### Codex

Codex reads the same plugin from this repository:

```sh
codex plugin marketplace add robosled/robosled
codex plugin add robosled@robosled
```

Codex runs a plugin's hook only once you trust it in `/hooks`, and it ties that trust to the
plugin's files: trust it after installing, and again after each update. Each Codex subagent is
refused once, like each Claude Code subagent.

### Without the plugin system

Clone the repository and register the hook yourself, in Claude Code's user `settings.json`
([its hooks documentation](https://code.claude.com/docs/en/hooks) says where that file lives):

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {"type": "command", "command": "python3 /path/to/robosled/integrations/claude-code/hooks/robosled_hook.py"}
        ]
      }
    ]
  }
}
```

## What counts as heavy

[`hooks/shapes.json`](hooks/shapes.json) lists the commands the hook recognises: `go test ./...`,
`cargo test` / `build` / `nextest` / `clippy`, pytest with `-n`, `jest`, `vitest` and the
`npm`/`pnpm`/`yarn`/`bun` test scripts, and `bazel test` / `build`. `make -j`, Gradle and
`xcodebuild` are not in it: their targets can deploy, migrate or upload, which must not run twice. A
shape matches a command whose words begin with one of its `programs` (a path such as
`.venv/bin/pytest` may also be written `./.venv/bin/pytest`) and, when it lists `requires`, that has
a later word equal to or starting with one of them (`-j` takes `-j8`).

To change the list, copy the file to `~/.config/robosled/claude-code-shapes.json` and edit it;
when that file exists it replaces the defaults. The hook offers every shape with `--restart=yes`,
so add only commands that are safe to kill at any moment and run again from scratch; a refusal
for a shape that is not one of the defaults says so:

```json
{
  "shapes": [
    {"programs": [["./scripts/test.sh"]]},
    {"programs": [["go", "test"]], "requires": ["./..."]}
  ]
}
```

## Your permission rules

A wrapped command does not match a rule written for the bare one: before matching, Claude Code strips
only [a fixed list of wrappers](https://code.claude.com/docs/en/permissions#process-wrappers), and
`robosled run` is not on it.

- **Allow** the wrapped command itself, such as `Bash(robosled run --restart=yes -- go test *)`.
  Never allow `Bash(robosled run *)`: it approves any command put after it.
- **Deny and ask** rules need two more for the wrapped form, without and with arguments: next to
  `Bash(git push *)`, add `Bash(robosled run * git push)` and `Bash(robosled run * git push *)`. Like
  any Bash rule, they stop the usual spelling, not every one: they are no security boundary.

## What it does not do

It is a nudge, not enforcement. It passes a command silently when it is not sure:

- a command it cannot split with certainty: `$(...)`, backticks, heredocs, subshells, a `{` or
  `}` anywhere, even quoted (`${...}`), `[[`, unbalanced quotes, line
  continuations, comments;
- a command whose program word is not a shape's (`ssh host go test ./...`, `env go test ./...`,
  anything already starting with `robosled`);
- a command it already refused for the same session and agent: from then on that session and
  agent run it outside robosled every time they send it unchanged, not just the first retry.
  The refusal says so, so an agent you told to run something bare can;
- any failure of its own, such as an unreadable shape file.

Inside `&&`, `;` and `|` chains it offers the prefix at every heavy segment and leaves every other
byte as it was. It remembers refusals in `~/.local/state/robosled-claude-code/`, one file per
session and agent of SHA-256 digests of the commands, never the commands; the next refusal deletes
every file whose last refusal is more than seven days old.

Two things to know about a waiting command:

- The wait counts against the agent's shell tool timeout. When memory is short, a suite that waited
  for it may need a longer timeout than the same suite run bare: run it in the background or raise
  the limit.
- When memory runs short, robosled stops the newest commands and restarts them by itself, so a
  command it stopped may run twice. Run a command that must never run twice with
  `robosled run --restart=no --`, or mark its label `no_restart` in its `needs.toml` entry.

## Other coding agents

The same rule works as an instruction for any agent that reads an instructions file:

```markdown
## Heavy commands
Several agent sessions share this machine's memory through robosled. Run test suites and
builds that use a lot of it through robosled: `robosled run --restart=yes|no -- <command>`.
robosled may kill a command when memory runs short and run it again from scratch; choose for
each command:
- `--restart=yes` when it is safe to kill at any moment and run again: tests, builds, linters,
  type checks, for example `robosled run --restart=yes -- go test ./...`;
- `--restart=no` when it changes anything outside its own output: databases, migrations,
  deploys, pushes, sending messages, writing shared files. When unsure, choose no.
If your tool has a time limit, run it in the background or raise the limit. Never run them bare
in parallel.
```

## Tests

```sh
cd integrations/claude-code && python3 -m unittest
```
