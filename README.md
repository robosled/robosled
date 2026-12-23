# Robosled skill

Robosled is a memory-aware queue for the heavy commands that coding agents run in parallel on one
machine: test suites, builds, type checks. Put `robosled run` in front of such a command and it
starts when the machine has the memory that command needed on its earlier runs; under real memory
danger Robosled stops the newest restartable command and runs it again. macOS (Apple silicon) and
Linux, WSL2 included. The project lives at
[robosled/robosled](https://github.com/robosled/robosled).

This plugin holds one Agent Skill,
[`skills/robosled/SKILL.md`](skills/robosled/SKILL.md). It has your agent check whether Robosled
fits your machine, send you to the install instructions when the CLI is missing, wrap the heavy commands it runs in
`robosled run`, and verify one wrapped run.

## It needs the robosled CLI

The skill drives the `robosled` command-line tool. The skill does not install it: you install it
yourself by following the instructions at <https://robosled.dev> or in the project's
[README](https://github.com/robosled/robosled#readme). No `sudo` is needed.

## Privacy

The skill is a set of instructions and holds no code, hooks or MCP servers. The `robosled` CLI
opens no network connection itself and sends nothing anywhere unless you set up a peer pool over
your own `ssh`; its optional local telemetry record is off by default and stays on your machine.

## License

[MIT](LICENSE)
