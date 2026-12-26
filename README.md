# Robosled

[![Release](https://img.shields.io/github/v/release/robosled/robosled?sort=semver)](https://github.com/robosled/robosled/releases/latest)
[![runs on: macOS · Linux · WSL2](https://img.shields.io/badge/runs%20on-macOS%20%C2%B7%20Linux%20%C2%B7%20WSL2-blue)](#status-and-limits-what-does-not-work)
[![License: MIT](https://img.shields.io/github/license/robosled/robosled)](/LICENSE)

**Robosled keeps parallel coding agents from freezing your computer. Each test run or build waits until
the RAM it needed before is free.**

**30 failed checks without Robosled, none with it\*, and sets finished more than twice as fast (median).**
That is 16 agents on a 16 GiB MacBook Air, started 2 s apart, each running one real check such as a test
suite, a type check or a build, in ten sets without Robosled and ten with it:

| | Without Robosled | With Robosled |
|---|---|---|
| Failed checks | 30 of 160 \* | **0 of 160** \* |
| Time to finish a set (median) | 100 % | **46 %** |
| Swap growth in a set | 2.2 to 4.6 GiB | **none** |
| macOS memory pressure at warn or above | 256 to 525 s of each set | **never** |

<sub>\* Counted apart: six Vue tests that assert wall-clock times and fail under CPU load either way. With
them, 37 failed checks without Robosled and 14 with it.</sub>

In WSL2 (31 GiB) on a Windows PC, with 19 agents and ten sets each way, the kernel's out-of-memory killer
struck 15 times without Robosled and never with it. Failed checks fell from 55 of 190 to 2, neither caused
by RAM, and every set finished sooner.

The loads were tuned beforehand, on the Mac until checks failed without Robosled and not with it, in WSL2
until the out-of-memory killer struck without it, and no run tried a plain job limit:
[how it was measured](/docs/measured.md).

Install it, on macOS (Apple silicon), Linux or WSL2:

```sh
curl -fsSL https://raw.githubusercontent.com/robosled/robosled/v1.1.0/install.sh | sh
```

Or `brew install robosled/tap/robosled`, `pipx install robosled`, `uv tool install robosled` or
`cargo install --locked robosled` ([what the script checks, and the manual steps](#install)).

Then put it in front of a heavy command that is safe to stop and run again:

```sh
robosled run --restart=yes -- go test ./...
```

`robosled status` shows what runs, what waits, and why. `robosled setup` prints how to
[teach your agents to do this themselves](#for-coding-agents-claude-code-codex-and-others).

<p align="center"><img src="https://raw.githubusercontent.com/robosled/robosled/main/docs/img/header.svg" width="520" alt="Robosled: a hooded robot with a stopwatch drives a sled loaded with build jobs, pulled by a server, a laptop and a tiny machine."></p>

## What it does not do

- **It does not shrink the agents' own RAM.** Claude Code, Codex and their MCP servers use what they
  used before. Robosled manages the commands they run.
- **It guards only what you start with `robosled run`.** Nothing else is queued, slowed or stopped.
- **It goes by RAM, not CPU.** Commands that fit together can still slow each other down.
- **It does not cap a command.** One that grows past what it needed before can still fill the RAM; then
  Robosled stops the newest command it may restart, and runs it again once there is room. On Linux
  without swap, the kernel killed such a command first in our trials.
- **It does not know a new command.** The first run reserves a default, the smaller of 4 GiB and a
  quarter of the machine's RAM, unless you pass `--mem`.
- **One agent, or plenty of RAM?** Then [you do not need it](#when-you-do-not-need-robosled).

No telemetry, no account, no daemon, no root:
[what it does on your machine](#does-it-need-a-daemon-or-root-or-send-anything-anywhere).

## What you see when commands do not fit

A command that does not fit waits its turn in one queue and says why. This film of half a minute shows
how; its machines and numbers are illustrative:

![Animated explainer, about 30 s, with illustrative machines and numbers: eight agents on a 24 GB Mac hand their test runs to Robosled; a run starts on this Mac when its memory fits, and otherwise waits here first; while it waits, a label opted in as "anywhere" is offered to a Mac mini, a Linux box and a Windows PC (WSL2), and another machine takes it only if it has the right system, the program it needs and room; labels stay local by default, so e2e waits on this Mac; a short run that ends before the head of the line could start goes first; the watchdog, on by default, stops a new run that grows far past its reservation while swap fills, and it runs again from its place in line; a higher reserve sends new runs that may leave to the other machines.](https://raw.githubusercontent.com/robosled/robosled/main/docs/img/explainer.gif)

A command leaves this machine only if you
[allow it](#run-on-your-other-machines-a-peer-pool-over-ssh), and it goes from a Mac to a Linux or WSL2
machine only if its label also says `system = "any"`. An untracked or ignored `.env` file keeps it here
unless the label's `env_files` says which of them travel
([how](#run-on-your-other-machines-a-peer-pool-over-ssh)).

A longer film (68 s), with the peer pool, the custom reserve and the menu bar app, is
[on YouTube](https://youtu.be/mtUuQ9Q42r4).

In a terminal, a queue of four commands looks like this:

![Four agents each start a command that asks for 60 % of the machine's memory: Robosled admits the first, queues the other three in arrival order, admits each in turn as the one before finishes, and robosled status shows what runs and what waits at each step.](/docs/demo/demo.gif)

## For coding agents: Claude Code, Codex and others

```sh
robosled setup
```

It prints the commands for the agents it finds, and the rule for the others. `robosled setup --apply`
runs them, then `robosled doctor`.

For Claude Code and Codex, `setup` installs one plugin whose hook refuses a bare `go test ./...`,
`cargo test` or `pytest -n 8` once and offers it back as `robosled run --restart=yes -- <the same
command>` ([the plugin](/integrations/claude-code/README.md)). By hand:

```sh
claude plugin marketplace add robosled/robosled && claude plugin install robosled@robosled
codex plugin marketplace add robosled/robosled && codex plugin add robosled@robosled
```

Codex runs a plugin's hook only once you trust it in `/hooks`, and it ties that trust to the plugin's
files: trust it after installing, and again after each update.

Robosled works with any coding agent that runs shell commands: Claude Code, Codex, Cursor (now Grok Build),
OpenCode, Gemini CLI, Antigravity, GitHub Copilot, Windsurf (now Devin Desktop), Cline, Kilo Code, Zed, Goose,
Amp and others.

| Agent | How it learns to use Robosled |
|---|---|
| Claude Code, Codex | The plugin: its hook refuses a bare heavy command once and offers it back under Robosled. Tested. |
| Cursor (Grok Build), OpenCode, Gemini CLI, Antigravity, GitHub Copilot, Windsurf (Devin Desktop), Cline, Kilo Code, Zed, Goose, Amp, Kiro CLI (3.7.1 or newer), Factory Droid, Qwen Code, Junie, Warp, Pi, Crush, OpenHands | [The skill](/skills/robosled/SKILL.md): `npx skills add robosled/robosled`, with `-g` for Grok Build's terminal app. Each one's documentation says it loads skills from `.agents/skills`; we have run it only in Claude Code and Codex. |
| Any other agent | [One paragraph](/docs/agent-setup.md) in the rules file it reads. |

Gemini CLI and Copilot CLI also have
[a hook to register by hand](/docs/agent-setup.md#gemini-cli-and-copilot-cli-an-untested-hook), not yet
tested in either program.

The optional macOS menu bar app, [robosled/robosled-menubar](https://github.com/robosled/robosled-menubar),
shows what runs, what waits and why, on this machine and on others over `ssh`.

## How it learns

Each label (the automatic one from the command, or `--label`) needs what its last 20 counted runs
needed; a run counts when it is labelled, ran inside the budget and was not stopped. A run's figure is
its sustained memory level, never above its peak and never more than 1 GiB under it (its peak when it
has no sustained level). The next run reserves the 90th percentile of those figures, rounded up to a
whole MiB. Before a label's first counted run it gets the machine's cold-start default, the smaller of
4 GiB and a quarter of its memory; `--mem` or a pin in `needs.toml` replaces the learned value; and a
run stopped for memory comes back with the 90th percentile of the peaks. A run that waited or was
stopped ends with a line saying what it peaked at and what its next run reserves (or that its need
is fixed), and `robosled stats` shows what each
label's need is learned from.

### How many of a command fit

`robosled stats --fit` prints, for the five heaviest of the commands it knows by name (`npm test`, `pytest` and
others), how many have room to start at once when no other Robosled command runs, from what the next run would ask
for. It names no label, so no repository, and leaves out names of your own, fewer than three runs in 14 days and
container work.
It counts memory at the start: the CPU may be busy sooner, and since a need can be up to 1 GiB under a run's peak,
runs that all peak at once may want more than there is, which is the watchdog's part. It moves with what else is open.

## Measured: parallel agents on a 16 GiB Mac and on Linux

All on Robosled 1.0.0 with its default settings. The 16- and 19-agent runs and the watchdog demo were
registered in a dated commit before they ran and judged by scripts committed with them; their records
and those scripts are public in [robosled/evidence](https://github.com/robosled/evidence/tree/main/1.0),
and each verdict recomputes byte for byte from them. (The Linux burn-in and the
watchdog demo also kept the local telemetry record.) The story behind these runs is an article on dev.to:
[Four agents froze my MacBook with their test suites, so I wrote a queue in Rust](https://dev.to/nezhinsky/four-agents-froze-my-macbook-with-their-test-suites-so-i-wrote-a-queue-in-rust-1fcb).

- **16 agents on a 16 GiB MacBook Air:** 30 of 160 checks failed in ten sets without Robosled and none
  with it, six Vue tests that assert wall-clock times counted apart (14 against 37 counting them); fewer
  failures in 10 of 10 pairs (p = 0.001). Without it swap grew 2.2 to 4.6 GiB a set and macOS's memory
  pressure sat at warn or above for 256 to 525 s; with it swap never grew and pressure never reached
  warn. It was faster too: in this run agents got their verdict, at the median, more than three times as
  fast (0.33 of the time) and sets finished, at the median, more than twice as fast (0.46 of the time,
  0.33 to 0.54; faster in 10 of 10 pairs).
- **19 agents in WSL2 (31 GiB, 8 GiB swap) on a Windows PC:** 55 of 190 checks failed without Robosled
  and 2 with it, neither from memory; fewer failures in 10 of 10 pairs (p = 0.001). Without it, in every
  set, available memory hit 0 MiB and swap grew by 8,088 to 8,112 MiB, and the kernel's out-of-memory
  killer acted 15 times in all; with it swap never grew, the kernel killed nothing, and memory stall time
  was at most 0.11 s a set against a median 108 s. Every set still finished sooner with it: a median
  499.1 s against 537.6 s, a figure that counts the killed and timed-out checks as done.
- **Linux on five machines** (two AWS EC2 instances and GitHub-hosted runners, x86_64 and arm64, 16 GiB,
  with and without swap, and the WSL2 PC): in all 27 burn-in sets no check under Robosled failed, timed
  out or was killed by the kernel, and memory stall time stayed at most 2.5 s a set; without it every set
  overloaded (on GitHub's runners: ended by the kit's guard at 2 GiB available).
- **The memory watchdog:** on the Air, in 3 of 3 demos it stopped the two youngest of three memory hogs
  once each, never the oldest, and both ran again to exit 0. On Linux with swap, in 15 of 15 trials on
  five machines, it stopped the youngest hog first, never the oldest, and every hog finished with exit 0.
- **Its own cost, on the Air:** under a quarter of one percent of one core per run (0.097 to 0.237 %),
  with 1, 4 or 8 runs at once.

How each was run, its limits and every number: [docs/measured.md](/docs/measured.md).

## FAQ

### Why does my Mac freeze when several coding agents run tests at once?

Because each test suite or build sizes itself to the whole machine, and together they need more memory
than it has: it swaps, and everything slows ([one such
report](https://github.com/anthropics/claude-code/issues/101193)). Robosled starts each one when its
memory is there. In the 16-agent run on a 16 GiB Mac, memory pressure sat at warn or above for 256 to
525 s of every set without Robosled and never reached warn with it.

### Does Robosled reduce the memory Claude Code or Codex itself uses?

No. It queues the commands agents run; the agents' own processes, idle sessions and MCP servers are
outside it. It does avoid starting a heavy suite on a machine that is already short.

### How many agents can I run on a 16 GiB Mac?

It depends on what they run, not on how many there are. 16 agents running real test suites, type checks
and builds at once on a 16 GiB MacBook Air never grew swap under Robosled, in ten sets out of ten, and no
check failed except on Vue's six tests that assert wall-clock times. Robosled lets them share the machine by
starting heavy commands when they fit. Once your own commands have run a few times, `robosled stats --fit`
says how many of the heaviest have room to start at once when no other Robosled command runs
([what it counts](#how-many-of-a-command-fit)).

### Will it kill my tests?

Only under real memory danger, only commands started with `--restart=yes`, the newest first, and it runs
them again; after a third stop it gives up and says so. A `--restart=no` command is never stopped. The
stop line tells the agent it was no failure of the code and not to run the command again. Only Robosled's
own stops are rerun: a run the kernel's out-of-memory killer ends exits 137 and is not run again. In the
1.0 measurements it stopped nothing in any of the 20 sets of 16 and 19 agents: admission alone kept them
within memory.

### Does it work with Cursor, OpenCode, Gemini CLI or Copilot?

Yes, and with Antigravity and [others](#for-coding-agents-claude-code-codex-and-others): it is a command prefix
any agent can run, with the rule in its instructions ([a paragraph for its instructions file](/docs/agent-setup.md)
or [SKILL.md](/skills/robosled/SKILL.md)). The plugin's automatic hook works in Claude Code and Codex.

### Isn't a semaphore or `flock` enough?

It is when one slot count fits every command. A semaphore does not know what a command needs or how much
memory is free; Robosled admits each command by its learned need against the free memory.

### Does it work on Linux and in WSL2?

Yes: Linux x86_64 and arm64, and in WSL2. On 16 GiB Linux VMs (EC2 and GitHub-hosted runners), x86_64
and arm64, with and without swap, no check run under Robosled failed or was killed by the kernel, while
without it every set overloaded, on GitHub's runners as the kit's guard defines it
([the Linux burn-in](/docs/measured.md#the-linux-burn-in)). In WSL2 on a Windows PC, 19 agents failed 2 checks
of 190 under Robosled, neither from memory, against 55 without it, and the kernel's out-of-memory killer
struck 15 times without it and never with it ([WSL2](/docs/measured.md#nineteen-agents-in-wsl2-on-a-windows-pc)). Without swap,
admission is what protects you: in those runs a hog that grew far past its need met the kernel's
out-of-memory killer before the watchdog acted, and the kernel took a Robosled run started with
`--restart=yes` (`oom_score_adj` 500) every time. Such a run exits 137 and is not run again.
For jobs in systemd units or under a cgroup's memory limit, see
[what to do differently](#work-in-a-systemd-unit-or-under-a-memory-limit).

### Can it run my tests on another machine?

Yes, on your own machines over `ssh`, opted in per label: a waiting run goes to the first machine in
the order that has room, when that is quicker than waiting here; its output and exit status come back, with a
line on what it did not do there. Only a `--restart=yes` run whose machine is lost is run again
([Run on your other machines](#run-on-your-other-machines-a-peer-pool-over-ssh)).

### My agent's command timed out while it waited. What do I do?

Run it in the background or raise the tool's time limit. `--timeout D` bounds the wait, and
`--on-timeout run` then runs the command anyway.

### Does it fix flaky tests?

Not the flaky ones. It removes the failures that memory overload causes: in the 16-agent Mac run, every
check that failed without Robosled passed with it, except six Vue tests that assert wall-clock times,
which fail under CPU load either way. Flakiness of other kinds stays.

### Does it need a daemon or root, or send anything anywhere?

No.

- **No telemetry.** It opens no network connection itself and sends nothing unless you set up a pool.
  The optional `[telemetry]` record is off by default and is [files on this machine](/docs/telemetry.md).
- **No account, no server.** A [pool](#run-on-your-other-machines-a-peer-pool-over-ssh) copies the
  repository only to machines you name, over your own `ssh`.
- **No daemon.** Nothing runs between commands: each run with memory reserved for its command does the
  watchdog's work every 2 s. The state is a directory of files and `flock(2)` locks.
- **No root, no sudo.** Neither `install.sh` nor Homebrew needs `sudo`. It reads memory as any user
  can, and stops only commands it started.

### Is this coreslot?

Yes: coreslot was renamed Robosled at 1.0. Install `robosled`, move `config.toml`, `needs.toml` and
`claude-code-shapes.json` from `~/.config/coreslot/` to `~/.config/robosled/` if you set them (a pin you
do not move, `no_restart = true` included, no longer applies), run `robosled setup`, then remove
`coreslot`, its plugin and its menu bar app; each label learns its need again.
[The changelog](/CHANGELOG.md) lists every step and every renamed command, variable and path.

## When you do not need Robosled

- One agent, or work that never overlaps, on a machine with plenty of memory.
- Work that runs elsewhere (CI, a cloud sandbox) and never shares your laptop.
- A tool that already queues its own heavy work and is the only one that does.

## How Robosled compares

| Instead of Robosled | Good at | Where it stops |
|---|---|---|
| Tuning each tool (`make -jN`, `pytest -n`, `--maxWorkers`) | No new tool; the right fix when one command runs at a time | Each tool sizes itself without knowing the others, so four tuned commands still overlap, and a worker count is not a memory size. |
| `nice`, `taskset` | Keeping the desktop responsive under CPU load | They share CPU time, not memory: a lower priority does not make a test suite need less of it. |
| cgroup memory limits, and agent apps that run each agent in one on Linux | A hard cap the kernel enforces | A command over its cap is killed, not queued; Linux only. Pair one with Robosled: Robosled decides when to start, the cap bounds what one command may take. |
| The kernel's out-of-memory killer, or a userspace one | Keeping a machine alive when memory runs out | It acts after the slowdown, picks its victim anywhere on the machine, your editor included, and neither queues nor restarts; a userspace one is a daemon that runs all the time. With 19 agents in WSL2 the kernel's acted 15 times without Robosled and never with it. |
| A semaphore, a lock file or a queue with a slot count | Simple, and fine when one slot count fits every command | One fixed count for all commands: it does not know what a command needs or how much memory is free. |
| Agent apps' own limits (how many agents or worktrees, memory warnings, pausing idle agents) | Keeping the number of agents in hand | They manage the agents, not the heavy commands those agents start. |
| Remote test runners that send a suite to another host | Moving the whole load off the laptop | One run per host at a time, with no memory admission there. |
| Running agents in the cloud | Not sharing a laptop at all | Do it where you can; Robosled is for work that stays on your machine. |

Compared from each category's documentation, December 2026.

## Install

`install.sh` above puts the latest release in `~/.local/bin` (`--to DIR` for another) and checks the
archive against the release's checksums and, with a logged-in `gh` 2.102 or newer, its build provenance.
`uvx robosled` runs it without installing.

By hand, download the archive for your
system from the [releases page](https://github.com/robosled/robosled/releases):
`robosled_<version>_darwin_arm64.tar.gz` for macOS on Apple silicon,
`robosled_<version>_linux_amd64.tar.gz` or `robosled_<version>_linux_arm64.tar.gz` for Linux on x86_64
or arm64 (static musl binaries). Each holds the `robosled` binary, shell completions under
`completions/`, `LICENSE`, `README.md`, `PROTOCOL.md`, `CHANGELOG.md` and `THIRD_PARTY_LICENSES.md`.
Each archive is under 1,200 kB, and the macOS binary is 1,815,056 bytes.
Each release carries `checksums.txt` and a build-provenance attestation for every archive. Check both
before you extract it:

```sh
gh release download v<version> --repo robosled/robosled \
  -p robosled_<version>_darwin_arm64.tar.gz -p checksums.txt
shasum -a 256 -c checksums.txt --ignore-missing
gh attestation verify robosled_<version>_darwin_arm64.tar.gz --repo robosled/robosled \
  --signer-workflow robosled/robosled/.github/workflows/release.yml --source-ref refs/tags/v<version>
tar -xzf robosled_<version>_darwin_arm64.tar.gz
mkdir -p ~/.local/bin && mv robosled ~/.local/bin/
```

Or build it from a checkout with the Rust toolchain that `rust-toolchain.toml` names:
`cargo install --locked --path crates/robosled`.
The PyPI package `robosled` holds the release archives' binaries, and the crates.io crate `robosled`
builds the same source with `cargo install --locked robosled`. That build is not the archives' binary: it
uses cargo's default release profile, without their integer overflow checks and link-time optimization,
and on Linux it normally links the system's glibc instead of being static.

`brew install robosled/tap/robosled` installs the same archives, with completions. There is no build
for Intel Macs; Windows runs it in WSL2. The binaries are not signed
with an Apple Developer ID. `curl` and `cargo` do not quarantine what they write, but a browser does: if
macOS refuses to run a binary extracted from a downloaded archive, clear the attribute once with
`xattr -d com.apple.quarantine ./robosled`. `robosled version` prints the version and the protocol
format it implements (8).

**To uninstall:** `brew uninstall robosled` or remove `~/.local/bin/robosled`;
`claude plugin uninstall robosled@robosled` and `claude plugin marketplace remove robosled`;
`codex plugin remove robosled@robosled` and `codex plugin marketplace remove robosled`; then remove the
state directory ([Configuration](#configuration)), `~/.config/robosled/`, the hook's
`~/.local/state/robosled-claude-code/`, and on each pool peer the `pool/` directory in its state
directory.

## Usage

| Command | What it does |
|---|---|
| `robosled run --restart=yes -- pytest -n 8` | label `pytest@proj`, need learned from earlier runs |
| `robosled run --restart=yes --mem 3G -- make test` | say what it needs when it has no history |
| `robosled run --restart=yes --label gate:unit -- npm test` | a label of your own |
| `robosled run --restart=no -- ./migrate.sh` | never killed and run twice |
| `robosled status` | the watchdog's level, running commands, the queue; `--json` for scripts |
| `robosled status --docker` | also Docker Desktop's VM and each running container |
| `robosled stats` | per label, what its need is learned from |
| `robosled stats --fit` | how many of each of the five heaviest known commands [have room at once](#how-many-of-a-command-fit) |
| `robosled report` | the last 7 days: runs, waits, memory stops, heaviest labels |
| `robosled doctor` | state directory, filesystem, permissions, format, readings |
| `robosled cancel <ticket-id>` | withdraw a waiting request, or end a sent one; `--label L`: a waiting one |
| `robosled start <ticket-id>` | start a waiting job now, out of turn |
| `robosled move <ticket-id> --first` | let it go first; also `--last`, `--before <id>`, `--after <id>` |
| `robosled quiet <id>` | while this job runs, no other job starts; `--off` removes the mark |
| `robosled no-stop <id>` | the watchdog never stops this job; `--off` removes the mark |
| `robosled trim <hold-id>` | a running job reserves what it uses; `--to SIZE`: at least SIZE, and a later `--to` can raise it again, up to the need it asked for |
| `robosled stop <hold-id>` | SIGTERM to a running job's run; it is not restarted |

`robosled <command> --help` prints each command's usage, and [`PROTOCOL.md`](/PROTOCOL.md) sections 13
and 12.5 define `cancel`, `move`, `start` and `trim` exactly.

While it waits, a run prints why, and every 30 s again:

```text
robosled: waiting for mem 28.8 GiB: position 1 (0s); needs 28.8 GiB, 0 MiB free; holders: sleep pid 36022 mem 28.8 GiB (0s); if your tool has a time limit, run this in the background or raise the limit
```

An agent's tool call can time out before the wait ends, so run long waits in the background or raise
the tool's limit.

**`--restart=yes|no` is required** wherever Robosled could stop the command: when memory runs
short it kills the newest commands and runs them again from scratch. `--restart=yes` is for a
command that is safe to kill at any moment and run again (tests, builds, linters, type checks);
`--restart=no` for anything that changes the world outside its own output (databases,
migrations, deploys, pushes, sending messages, writing shared files), which is then never
stopped. When unsure, choose no. Without it such a run refuses with a usage error (exit 64) that
says so. A run in a terminal, a run nested inside another run, and a command named `docker`,
`docker-compose` or `podman` are never stopped and need no flag.

`--no-wait` refuses at once instead of queueing; `--timeout D` bounds all of the run's waiting,
restarts included, and `--on-timeout run` then runs the command outside the budget. To stop a run,
send `SIGTERM` to the `robosled run` process, which relays it to the command's process group, or use
`robosled stop <hold-id>`. Run a pipeline as one command with a label of its own:
`robosled run --restart=yes --label gate:pipe -- sh -c 'a | b'`.

### Labels are automatic

Without `--label`, the label is the command's shape (its program and up to two leading word-like
arguments: `go test`, `npm run test`) and the name of the git repository it runs in, such as
`go test@proj`. The worktrees of one repository share it, so what a label learns follows the
project. A launcher (`caffeinate`, `env`, `nice`, `nohup`, `stdbuf`, `time`, `timeout`) takes the
shape of the command it runs: `timeout 10m npx jest` is `npx jest@proj`.

Commands with the same shape share one learned need. The shape ends at the first argument that
starts with `-` or a digit or contains `/`, `=` or `.`, so `python -m pytest` and `python -m mypy`
both become `python@proj`, and every `sh -c '…'` is `sh@proj`: give such commands a `--label`. Two
repositories with the same directory name share their automatic labels too.

### Exit status

A run exits with its command's own status. Otherwise 75 means refused (`--no-wait`, a timeout,
cancellation, `--strict`, giving up after 3 stops), 69 a run that is not `--restart=yes` lost with the machine it was sent to
([Run on your other machines](#run-on-your-other-machines-a-peer-pool-over-ssh)), 64 a usage error, 130 `Ctrl-C` while waiting,
126 / 127 a command that is not executable / not found, and 70 an internal error. `status` exits 3
while runs fail open, and `doctor` 1 when it finds a problem
([`PROTOCOL.md` section 19](/PROTOCOL.md#19-exit-status)).

When the state directory cannot be used (a network filesystem, permissions open to group or others,
an invalid configuration), `run` fails open: it runs the command at once, says so on stderr and
exports `ROBOSLED_UNBUDGETED`. `--strict` refuses instead. `robosled doctor` names the fix.

## Run on your other machines (a peer pool over ssh)

Each machine runs its own Robosled, with its own queue and budget. A **pool** joins their queues
without a server: a run that waits on one machine also waits in the queue of each other machine it
may go to, at the place its own arrival gives it, and the first machine that admits it runs it
when that beats waiting here. What is compared is the wait here against the other machine's answer, its `prepare` when
that is due, and the difference in the command's usual time. Packing and sending the changed files is not counted; the
first run of a repository sends its whole history.
A run that finds room here starts here, and nobody is asked. Robosled runs `ssh` for this; nothing listens on a port.

**Opt in** on the machine that starts the runs: name the others in `config.toml` and let a label go
in `needs.toml`. `robosled run --where auto` lets one run go without an entry, and `--where local`
keeps one here.

```toml
# config.toml
[pool]
name = "examplemac"            # this machine; default its short host name
env_files_to = ["alpha"]       # machines that may get a label's .env files; default none
[pool.hosts]
alpha = "alpha"                # a name, and what ssh is given: a lower-case host or Host alias
beta = "beta.local"

# needs.toml
[needs."npm test@proj"]
where = "anywhere"             # or ["alpha"]; "local", the default, never sends
needs = ["node", "docker info"]  # programs, and commands that must succeed, on the machine that runs it
prepare = "npm ci"             # run there first when prepare_key's files change
prepare_key = ["package-lock.json"]
env = ["E2E_DEVICE"]           # variables that go with it
env_files = [".env.test"]      # .env files that go with it; [] says that it needs none
system = "any"                 # a machine of another system may take it; "same" is the default
```

**`.env` files.** With `env_files` the run goes only to the machines of `env_files_to`. The files are
read here when it leaves, sent over the same `ssh` and never in a commit, and put beside the code there
after `prepare`, readable by you alone. Such a run gets a workspace of its own, deleted when it ends, so
it prepares and builds from nothing each time. After a crash there, that happens at the next session with
that machine; until then the files lie on its disk.
While the run lasts, any program of your user there can read them. So name files with development and test
values, send them only to a machine of your own with disk encryption, and never production keys.
A `.env*` file that is staged, or that differs from
its commit, keeps the run here. Without the key,
a tree with a `.env*` file that is not committed as it is here, whether ignored, new or edited, keeps its
runs here, and the run says which. A directory that git ignores as a whole, a `node_modules`, is not searched
for them, and a file hidden with `git update-index --skip-worktree` goes as committed, unsaid. `system = "any"` accepts that tests which exist only on this system are skipped there.

One `config.toml` can serve every machine when it leaves `name` out, so that each machine takes
its own host name: a host named as the machine reading it is left out.

**What a run needs.** One word in `needs` is a program; anything longer is a command that must
succeed, such as `xcodebuild -version` or `xcrun simctl list runtimes | grep -q 'iOS 27'`. Each
machine checks for itself, this one too. When a check fails here, the run goes at once to a machine
that passes, the first in the machine order that has room, and waits there if it must. It never
starts here, and `status` shows it as asking. A machine that is slow to answer is asked again for a
minute. With none it is
refused (75), and the line says what is missing where:
`robosled: cannot run here: docker info failed; alpha: asleep, unreachable or without Robosled; beta: missing node`. A run that
may not leave, for a `.env*` file or a variable below, is refused so too. The commands
run in `/`, not in the repository, each for 10 s at most, before every run that may go to another
machine, so keep them quick. One that does not answer in time here is named and not counted as missing.

Each other machine needs Robosled, `git` and key login without a prompt. `needs` are checked with
its **login** `PATH` (`$SHELL -l`), so a `node` that nvm sets up in `~/.zshrc` must be set up in
`~/.zprofile` (or `~/.profile`) there. A run is offered only from the first 8 places of its queue,
from a git work tree with a commit (not shallow, no submodules or LFS) by git 2.25 or newer, and
never with `--no-wait`, after a memory stop, or for a command named `docker`, `docker-compose`
or `podman`.

**What travels:** the repository's objects, the whole history at its first send and only what
changed after; the working tree as it is, committed or not, as a commit on `HEAD`; the command
line, its label, `--mem`, what is left of `--timeout`, `needs`, `prepare` and the variables `env`
names. **What does not:**
ignored files, secret-looking files (`.npmrc`, `.netrc`, `*.pem`, `*.key`, `id_*`, `*.p12`) that are new
or edited, of which the last committed or staged version goes, and the rest of the environment: the
command runs with the other machine's login environment, in a workspace of its own there. Ignored
files the command makes there, a `node_modules`, stay in that workspace for the next run. A secret once
committed travels with the history.

A sent run says `robosled: sent to alpha (waited 2m00s here)`, with the names of the variables that
go with it, never their values, then passes on the command's output and exit status. Its last line on
stderr says what a caller may have counted on and did not get: the secret-looking files that stayed
here as they are now (ignored ones only when they are `.env*` files and the label has `env_files`), and the files the command changed there, ignored ones aside, which are not brought back:

```text
robosled: ran on alpha (macos); stayed here: .npmrc; changed there, not brought back: src/a.snap
```

`--needs-env A,B` says that the command depends on those variables: the run stays here unless its
label's `env` names them all. For a label that may leave, the [agent hook](/integrations/claude-code/README.md)
refuses once a command line that sets variables, one under `robosled run` too, and offers it with this option.

A pack over 50 MB adds its size to the `sent to` line, since an unignored build directory
travels too. `status` lists it here as `sent: npm test@proj to alpha (12s) <id>`, with the id that `robosled cancel` takes, and there as a job
`from examplemac`. If the other machine cannot take it, or the send fails before its last byte, the
run goes back into this queue at its place. After that, a lost machine or session, or a crash of
Robosled there, sends a `--restart=yes` run (without `no_restart` in its label's entry) back into this queue too, not to that machine again, once its
command there has ended: when the connection broke, that takes 40 s. Only a machine that slept meanwhile
may go on with it for some seconds after it wakes. Any other run
ends with **69** and a line that says which, and is never run twice. A failed `prepare` always ends
with 69. A `robosled run` here that is stopped, asleep, or blocked for 30 s because its caller
stopped reading its output loses its command there the same way. Each machine keeps the
repositories sent to it and their workspaces under `pool/` in its state directory, and removes a
workspace unused for 7 days and a repository unused for 30.

**Which machine.** Of several that would take the run, the first in the order set with `shuntman order` for
[shuntman](https://github.com/shuntman/shuntman)'s CI jobs gets it; without shuntman or an order, the first by name.

**By hand.** A label not opted in can run on another host over `ssh`, with `robosled run` in front
of it there. A non-interactive `ssh` shell has only the system directories on its `PATH`, so add
the places [Install](#install) uses, or call `robosled` by its full path:

```sh
ssh build-host 'export PATH="$PATH:/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin"
  cd ~/src/myproj && robosled run --restart=yes --strict -- make test'
```

It waits in that host's queue and learns its need there. `--strict` refuses (75) instead of running
unbudgeted when the host's state cannot be used, and `--timeout D` or `--no-wait` let a caller try
another host; the command's own status passes through, so a 75 or 127 can also be the command's.
`robosled status --json` over `ssh` shows a host's memory, jobs and queue
([`docs/status-json.md`](/docs/status-json.md)). Everything that logs in as one user shares that
host's budget ([`PROTOCOL.md` section 4.1](/PROTOCOL.md#41-location)).

**In the menu bar app.** [robosled/robosled-menubar](https://github.com/robosled/robosled-menubar)
lists `ssh` hosts in Settings, Machines. While the popover is open it reads each at most every 30 s with
`robosled status --json` over `ssh`, and a click shows that machine's memory bar, jobs, queue and
watchdog, with the same actions on its jobs: withdraw, reorder, start now, mark quiet or no-stop, set a
running job's reserve, stop. It also reads what is outside Robosled there with `ps`. Each host needs key
login and `robosled` on the non-interactive `PATH` or in `/opt/homebrew/bin` or `~/.local/bin`. The app
never starts a new command on another machine; its "start now" starts one already waiting in that host's
queue.
The pool was run between two machines while it was built (0.18.1 and 0.18.2 fix what that found);
no acceptance run measures what it gains.

## How it decides what starts and what it stops

**Admission.** A command's need is `--mem`, else its label's `mem` in `needs.toml`, else what its
label learned ([How it learns](#how-it-learns)), else 1 MiB for a command named `docker`,
`docker-compose` or `podman`, else the machine's cold-start default. The
room is the free memory (on macOS free, speculative, purgeable and file-backed pages; on Linux
`MemAvailable`), less the reserve kept free for your own work (none by default), less what each
running command may still grow into. A command starts when its need fits the room; otherwise it waits in one first-in, first-out
queue. A command that fits may start ahead of a head that does not when its earlier runs say it ends
before the head could start, or, one at a time, while macOS reports normal memory pressure; a
command with no earlier run never does. When no Robosled command runs, the head starts once the
reserve is free.
After a command's peak, a learned or default need shrinks to what it has used lately plus a margin
([`PROTOCOL.md` sections 10 and 12](/PROTOCOL.md#12-admission)).

**Container work.** A container's processes are not in the command's process tree. A command named
`docker`, `docker-compose` or `podman` with no pinned need passes the queue while another command
runs, waits only on the machine's real memory, and is never stopped. Robosled cannot see inside a
VM, so it does not prevent a container being killed there. `robosled status --docker` reads Docker
Desktop on Docker VMM; OrbStack and Colima are not supported.

**Inside a memory limit.** Inside a container or a systemd scope with a memory limit, Robosled budgets
to that limit: in the Linux burn-in, under `MemoryMax=8G` on four machines, its headroom never went
above the limit, a queue of up to 4 formed, and no check failed. That mix ran wholly inside the limit;
[with commands running outside it](#work-in-a-systemd-unit-or-under-a-memory-limit), start Robosled
outside too.

**When it kills.** Every running `robosled run` measures how much of its command's time goes to
memory work, beyond what that label normally spends, while the kernel is paging:

| Level | When | Effect |
|---|---|---|
| yellow | the commands lose noticeably more time to memory than their normal | nothing new starts |
| red | they lose a large share of it for tens of seconds | the newest commands are killed until enough memory is free |
| floor | swap is nearly out of room and still growing | the same, at once |

A stopped command is killed with `SIGKILL` and queued again at its first arrival, so it keeps its
place; after the third stop it gives up and prints `robosled: gave up after 3 memory stops`. Never
stopped: the oldest command still running unless an older one is starved, which is spared instead
(a run outside the budget never counts as the oldest), a `--restart=no` run, a label with
`no_restart = true`, a run marked `no-stop`, container work, and anything Robosled did not start. A process that left the
command's process group (`setsid`, a build daemon) survives a stop. A command is judged only after
a run of its label has completed and measured its normal; until then only the floor can stop it.
`[watch] mode = "observe"` does everything but the kill. The thresholds are fixed
([`PROTOCOL.md` sections 22 to 24](/PROTOCOL.md#23-the-watchdog)):
[the calibration notes](/calibration/README.md#what-the-defaults-rest-on) say which of them recorded
runs of two Macs support (Linux is not calibrated), and the 1 GiB stop floor and the 2 GiB floor of
swap room are round values, not calibrated. Uncalibrated on Linux, they still did their job in the Linux
burn-in: with swap, the watchdog stopped the youngest hog first in 15 of 15 trials on five machines, and
every hog finished.

### Work in a systemd unit or under a memory limit

**A service's memory is counted twice.** Robosled measures the command's process tree. A command under
`systemd-run --user --scope` stays in it and needs none of this. What `systemd-run --user --wait` starts
is a child of the user's systemd, outside the tree: its memory lowers the machine's free memory while the
run still reserves its whole need, and other commands wait though they would fit. Start with the full
need, and once the memory is in use, lower the reservation to what the service may still grow by:

```sh
robosled run --restart=no --mem 16G -- systemd-run --user --wait --pipe --same-dir ./job.sh
robosled trim <hold-id> --to 2G
```

The id is in `robosled status`.

Without `--same-dir` the job runs in your home directory, and without `--pipe` its output goes to the
journal. Pin the need: a learned one would be the waiting `systemd-run`'s own. Before a phase that needs
more, raise the reservation with another `--to`, up to the 16G. A stop, or a signal to `robosled run`,
ends that `systemd-run` and not the service: hence `--restart=no`, and end the service with
`systemctl --user stop`.

**Start `robosled run` outside a memory limit.** Inside a cgroup v2 with a memory limit, the free memory
is at most what is left under that limit, and what every running command may still grow into is taken off
it, commands outside the limit included. One that fits both the limit and the machine can then wait. Run
Robosled outside and the limited unit as its command: `systemd-run --user --scope -p MemoryMax=8G ...`.

## Configuration

Every key is optional. `~/.config/robosled/config.toml` (the home directory comes from the password
database, not `$HOME`):

```toml
[watch]
mode = "enforce"      # "observe": everything but the kill

[telemetry]
enabled = false       # true: keep a local record of what each run waited for
```

By default Robosled may use all of the machine's memory, and the 1.0 measurements ran on that
default: a reserve would only lower them, and no fixed reserve covers a sudden burst such as many new browser tabs.
`robosled memory 20%` keeps 20 % of this machine's memory free for your own work until set again
(`0%` goes back to the default); with no argument it prints the reserve and what everything outside
Robosled uses. The watchdog never reads the reserve, so raising it makes runs wait sooner but stops
none of them.

`needs.toml`, beside it, pins what a label needs or spares it from stop rounds. A label with a space
or an `@` is not a bare TOML key, so quote it:

```toml
[needs."go test@proj"]
mem = "3G"            # a pin: learning never replaces it

[needs."gate:docker"]
no_restart = true     # never stopped, so never run twice; wins over --restart=yes
```

The state lives in `~/Library/Application Support/robosled/` on macOS and `~/.local/state/robosled/`
on Linux, and must not be open to group or others. `ROBOSLED_STATE_DIR` overrides it, with the
configuration, for a separate budget. The local record ([its files](/docs/telemetry.md)) stays on
this machine, and [`docs/status-json.md`](/docs/status-json.md) describes `status --json`.

## Status and limits (what does not work)

1.0: the on-disk format and the CLI are frozen through 1.x, and a breaking change waits for 2.0; the
[changelog](/CHANGELOG.md) says what each release changed, and
[`docs/status-json.md`](/docs/status-json.md) says how `status --json` may grow. One maintainer.

- **Platforms.** macOS on Apple silicon and Linux on x86_64 and arm64; Windows in WSL2. No Intel Mac
  build.
  On Linux a run raises its own `oom_score_adj` to 500, so the kernel's
  out-of-memory killer takes a Robosled command before your desktop; a `--restart=no` run, a label
  with `no_restart = true` and a command named `docker`, `docker-compose` or `podman` keep theirs. A
  run the kernel kills exits 137 and is not run again, even with `--restart=yes`. Without swap the
  watchdog stopped nothing in the burn-in: admission kept the mixed checks within memory, but a run that
  outgrew its need was killed by the kernel in all 12 such trials
  ([the Linux burn-in](/docs/measured.md#the-linux-burn-in)).
- **Not enforcement.** Robosled is cooperative admission control. It caps nothing: a command may use
  more than its need, and work you run outside it is neither queued nor stopped. A hostile process of
  the same user can corrupt the state ([SECURITY.md](/SECURITY.md)).
- **Not a daemon, not multi-user.** Nothing runs between commands; one budget per user and host.
- **Nothing leaves the machine** unless you opt in to a pool, which runs `ssh` to the machines you name
  ([Run on your other machines](#run-on-your-other-machines-a-peer-pool-over-ssh)). Robosled opens no
  network connection itself; `status --docker` reads the local Docker socket when asked.

## Contributing

Issues and pull requests are welcome: [CONTRIBUTING.md](/CONTRIBUTING.md) says how to build and test,
how to pick a first issue, and what a pull request must say. The normative definition of the state
directory is [`PROTOCOL.md`](/PROTOCOL.md), format 8; a client written from it shares the same budget.
Security problems go through [SECURITY.md](/SECURITY.md).

If Robosled kept your laptop out of swap, a star helps others find it.

Related: [shuntman](https://github.com/shuntman/shuntman) runs self-hosted GitHub Actions runners on
your own machines; `robosled status --docker` shows which pool each container belongs to. On one machine
the two share its memory: [how they work together](https://robosled.dev/robosled-and-shuntman/).

[robosled.dev](https://robosled.dev) has the guides: [how many coding agents fit in 16, 24 or 32 GB](https://robosled.dev/how-many-coding-agents-fit-in-ram/) ·
[RAM for parallel coding agents](https://robosled.dev/ram-for-parallel-coding-agents/) ·
[WSL2 out of memory](https://robosled.dev/wsl2-out-of-memory-several-agents/) ·
[Vitest and Jest in several worktrees](https://robosled.dev/vitest-jest-several-worktrees/) ·
[exit code 137 on a laptop](https://robosled.dev/exit-code-137-on-a-laptop/) ·
[cargo builds with several agents](https://robosled.dev/cargo-build-out-of-memory-several-agents/)

MIT licensed ([LICENSE](/LICENSE)). [Changelog](/CHANGELOG.md) · [measured](/docs/measured.md) ·
[calibration](/calibration/README.md) · [code of conduct](/CODE_OF_CONDUCT.md) ·
[third-party licenses](/THIRD_PARTY_LICENSES.md)
