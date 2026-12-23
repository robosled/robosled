---
name: robosled
description: Use when several coding agents share one machine and their test suites, builds or type checks overload it — swap fills up, the Mac or Linux box freezes, the kernel OOM-kills a test run (exit 137, signal 9), tests time out only when agents run in parallel, or everything gets slower in parallel than one at a time. Robosled is a memory-aware queue for those heavy commands. Each command starts when the machine has the memory that command needed on its earlier runs, and under real memory danger it stops the newest restartable command and runs it again. This skill checks whether it fits, sends the user to its install instructions when the robosled command is missing, wraps the heavy commands the agent runs, and verifies one wrapped run. macOS (Apple silicon) and Linux; WSL2 on Windows.
---

# Robosled

Robosled queues the heavy commands coding agents run (test suites, builds, type checks) so that,
together, they fit in the machine's memory. It learns what each command needs from its earlier runs.
It manages the commands, not the agents: it does not shrink the memory of the agent apps themselves.

## 1. Check that it fits

It helps when all of these hold:

- two or more agents (or an agent and the user) run heavy commands on the same machine at once;
- those commands use a lot of memory: test suites with many workers, compilers, bundlers, type checkers;
- the machine is macOS on Apple silicon, or Linux (WSL2 counts as Linux).

If the user asks whether it is worth it: on a 16 GiB Mac, 16 agents' real checks failed 30 times in
ten sets without Robosled and never with it (six wall-clock Vue tests counted apart), and in WSL2 on a
Windows PC 19 agents' 15 kernel out-of-memory kills fell to none
([measured](https://github.com/robosled/robosled/blob/main/docs/measured.md)).

If the user runs one agent, or the commands are small, say so and stop: Robosled adds a queue they do
not need. If `robosled version` already prints a version, skip the install in step 2 and start at its
`robosled setup`.

## 2. Install

Do not install Robosled yourself. If the `robosled` command is missing, tell the user to install it
by following the install instructions at <https://robosled.dev> or in the project's
[README](https://github.com/robosled/robosled#readme), and stop until `robosled version` prints a
version.

Never use `sudo`, never clear a file's quarantine attribute (`xattr`), and never edit the user's shell
profile or agent settings. If the user installed it and `robosled` is still not found, its directory
is not on `PATH`: tell the user so and let them add it.

Then run `robosled setup`. It changes nothing: it prints the commands that install the hook for Claude
Code or Codex, if either is on `PATH`, and the paragraph other agents add to their instructions file.
Show the user what it printed. Then run `robosled doctor`: if it says the plugin is installed for each
agent `setup` named, skip `--apply`. Otherwise run `robosled setup --apply`, only after the user agrees
to the plugin commands it lists.
In Codex the hook runs only once the user trusts it in `/hooks`, and again after each update of the
plugin; tell them so.

## 3. Wrap the heavy commands you run

Put `robosled run` in front of each heavy command you run on this machine:
`robosled run --restart=yes -- npm test`, `robosled run --restart=yes -- go test ./...`.
To keep doing so in later sessions, add the paragraph `robosled setup` printed to your own
instructions file, with the user's yes.

Never change the project's shared scripts or CI files (`package.json`, a `Makefile`, workflows) to
require robosled: CI and other contributors may not have it, and the command then fails. If a team
wants it there, that is their own change.

Choose `--restart` per command:

- `--restart=yes` for a command that only reads the code and writes its own output (tests, builds,
  type checks, linters). Robosled may stop it under memory danger and run it again by itself.
- `--restart=no` for a command that changes anything outside its own output: migrations, deploys,
  pushes, anything that sends a message. It is never stopped and never run twice.

Do not wrap commands that are quick and small.

## 4. Verify

```sh
robosled doctor
robosled run --restart=yes -- <one wrapped command of this project>
robosled status
```

`doctor` exits 0 when the machine and the state directory are fine, and names what to fix when not.
The wrapped run should pass or fail exactly as it does without Robosled. Its first run reserves a
default amount; later runs reserve what earlier runs of the same command needed.

## When Robosled says something

- `robosled: memory stop …` means Robosled stopped the command to protect the machine and runs it again
  itself. It is not a failure of the code: do not run the command again and do not change code for it.
- A waiting line means the command is queued until the memory it needs is free. Let it wait.
