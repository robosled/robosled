"""Tests of the agent hook: `python3 -m unittest` in integrations/claude-code.

Each invariant test names, in its docstring, the mutation of `robosled_hook.py` that turns it red.
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HOOK = Path(__file__).resolve().parents[1] / "hooks" / "robosled_hook.py"
_spec = importlib.util.spec_from_file_location("robosled_hook", HOOK)
hook = importlib.util.module_from_spec(_spec)
sys.modules["robosled_hook"] = hook
_spec.loader.exec_module(hook)

SHAPES = hook.load_shapes(hook.DEFAULT_SHAPES)


def payload(command: str, session: str = "s1", agent: str = "", tool: str = "Bash",
            codex: bool = False) -> str:
    """Stdin as Claude Code sends it or, with `codex`, as Codex 0.177 does: `transcript_path` null,
    `agent_id` only inside a subagent."""
    document = {
        "session_id": session,
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": {"command": command},
        "cwd": "/tmp",
    }
    if not codex:
        document["agent_id"] = agent
    else:
        document.update(turn_id="turn-1", transcript_path=None, model="gpt-5.5-codex",
                        permission_mode="default", tool_use_id="call-1")
        if agent:
            document.update(agent_id=agent, agent_type="worker")
    return json.dumps(document)


def other_payload(agent: str, command: str) -> str:
    """Stdin as the hook references of Gemini CLI (`BeforeTool`) and Copilot CLI (`PreToolUse`)
    document it on 2026-12-23. No live run of either has confirmed it."""
    gemini = agent == "gemini"
    return json.dumps({
        "session_id": "s1",
        "hook_event_name": "BeforeTool" if gemini else "PreToolUse",
        "tool_name": "run_shell_command" if gemini else "Bash",
        "tool_input": {"command": command, "description": "Run the tests"},
        "cwd": "/tmp",
        "timestamp": "2026-12-23T10:00:00.000Z",
    })


def documented_hook(agent: str) -> tuple[str, dict]:
    """The event and the hook group of `agent`'s configuration in docs/agent-setup.md."""
    page = (HOOK.parents[3] / "docs" / "agent-setup.md").read_text(encoding="utf-8")
    blocks = [b.split("```")[0] for b in page.split("```json\n")[1:]]
    (block,) = [b for b in blocks if f'robosled_hook.py\\" {agent}' in b]
    ((event, (group,)),) = json.loads(block)["hooks"].items()
    return event, group


def offered(command: str, *labels: str) -> str | None:
    return hook.offer(command, SHAPES, labels or None)


class Splitting(unittest.TestCase):
    def test_gives_up_on_what_it_cannot_split_with_certainty(self) -> None:
        """Mutation: treat `(` and `)` as ordinary bytes -> `(a)` and `a $(b)` split."""
        for command in ["a $(b)", "a `b`", "a <<EOF\nb\nEOF", "a <<< b", "(a)", "a; { b; }",
                        "a 'b", 'a "b', "a # c", "a \\", "a \\\n b", "a $'b'", "a <(b)",
                        "a && && b", "; a"]:
            with self.subTest(command=command):
                self.assertIsNone(hook.split_segments(command.encode("utf-8")))

    def test_splits_on_separators_outside_quotes_only(self) -> None:
        """Mutation: treat `'` as an ordinary byte -> `'x;y'` splits on its `;`."""
        cases = [
            ("a && b || c ; d | e |& f & g\nh", ["a", "b", "c", "d", "e", "f", "g", "h"]),
            ("a 2>&1 | b", ["a 2>&1", "b"]),
            ("a &> out ; b >| f", ["a &> out", "b >| f"]),
            ("a 'x;y' \"p|q\" k\\;l", ["a 'x;y' \"p|q\" k\\;l"]),
            ("a#b c", ["a#b c"]),
            ("a &", ["a"]),
            ("\na\n\nb\n", ["a", "b"]),
        ]
        for command, pieces in cases:
            raw = command.encode("utf-8")
            with self.subTest(command=command):
                segments = hook.split_segments(raw)
                self.assertIsNotNone(segments)
                self.assertEqual([raw[s.start:s.end].strip().decode() for s in segments], pieces)

    def test_gives_up_on_braces_and_double_brackets_even_quoted(self) -> None:
        """Mutation: drop the `{`, `}` and `[[` check -> each of these gets an offer that changes
        what the command does: a wrap inside a string, a `[[` split in two."""
        for command in ['echo "${x:-"a;go test ./...;b"}"', "[[ -n x && xcodebuild ]]",
                        "go test ./... -args '${x}'", "go test ./... \\{x\\}"]:
            with self.subTest(command=command):
                self.assertIsNone(offered(command))

    def test_offsets_are_utf8_bytes(self) -> None:
        """Offsets count UTF-8 bytes, so a multi-byte character before the segment keeps its place."""
        self.assertEqual(
            offered("echo 'é—ж' && X=1 go test ./..."),
            "echo 'é—ж' && X=1 robosled run --restart=yes -- go test ./...",
        )


class Offering(unittest.TestCase):
    def test_inserts_at_the_program_word_after_assignments(self) -> None:
        """Mutation: insert at the segment's start -> `robosled run ... -- GOFLAGS=-race go`."""
        self.assertEqual(
            offered("GOFLAGS=-race CGO_ENABLED=1 go test ./..."),
            "GOFLAGS=-race CGO_ENABLED=1 robosled run --restart=yes -- go test ./...",
        )

    def test_every_matching_segment_is_offered_and_every_other_byte_kept(self) -> None:
        """Mutation: stop after the first insert -> the cargo segment is left bare."""
        self.assertEqual(
            offered("cd 'my repo' &&  go test -race ./... ;cargo test  2>&1 | tail -5"),
            "cd 'my repo' &&  robosled run --restart=yes -- go test -race ./... ;"
            "robosled run --restart=yes -- cargo test  2>&1 | tail -5",
        )

    def test_a_run_that_may_leave_names_the_variables_the_line_sets(self) -> None:
        """Another machine of the pool would run it without them. `PATH` and robosled's own do not
        count. Mutations: drop the export branch -> `B` is not named; name `PATH` -> no run that
        sets it ever leaves."""
        cases = {
            "A=1 PATH=/x go test ./...":
                "A=1 PATH=/x robosled run --restart=yes --needs-env A -- go test ./...",
            "export B=2 PATH && C=3; cd x && A=1 B=1 cargo test 2>&1 | tail":
                "export B=2 PATH && C=3; cd x && "
                "A=1 B=1 robosled run --restart=yes --needs-env B,C,A -- cargo test 2>&1 | tail",
            "A=1 /opt/bin/robosled run --restart=no -- make":
                "A=1 /opt/bin/robosled run --needs-env A --restart=no -- make",
            "A=1 robosled run --where auto -- vitest --where local":
                "A=1 robosled run --needs-env A --where auto -- vitest --where local",
            "HOME=/x go test ./...":
                "HOME=/x robosled run --restart=yes --needs-env HOME -- go test ./...",
            "export PATH=/x; go test ./...":
                "export PATH=/x; robosled run --restart=yes -- go test ./...",
        }
        for command, want in cases.items():
            with self.subTest(command=command):
                self.assertEqual(offered(command, ""), want)
        for command in ["A=1 B=2 robosled run --restart=yes --needs-env B,A -- x", "A=1 robosled run --where=local x",
                        "ROBOSLED_X=1 robosled run -- x", "robosled run -- x; . ./y",
                        "cd x && robosled run -- x", "A=1 robosled status"]:
            with self.subTest(command=command):
                self.assertIsNone(offered(command, ""))

    def test_a_name_too_few_keeps_the_run_here(self) -> None:
        """An option of the command, or of another run on the line, is no answer either. Mutations:
        take any `--needs-env` for an answer -> `B` is not there; read past the run's own options ->
        the command's `--where local` is one."""
        run = "robosled run"
        for line in ["A=1 B=2 RUN --restart=yes --needs-env A -- npm test",
                     "export A=1 > \u043b\u043e\u0433; RUN -- npm test",
                     "A=$(x) RUN -- npm test --where local",
                     "A=$(x) RUN npm test --where local",
                     'A=$(x) "robosled" run -- npm test']:
            with self.subTest(line=line):
                at = line.replace("RUN", run)
                self.assertEqual(offered(at, "npm test@proj"),
                                 at.replace("run ", "run --where local ", 1))
        self.assertEqual(offered("A=1 robosled run npm test --where local", ""),
                         "A=1 robosled run --needs-env A npm test --where local")
        self.assertEqual(offered("A=$(x) robosled run --needs-env A -- a; robosled run -- a", ""),
                         "A=$(x) robosled run --needs-env A -- a; robosled run --where local -- a")
        self.assertIsNotNone(offered("A=1 robosled run -- $CMD", "npm test@proj"))

    def test_a_line_not_understood_keeps_its_run_here(self) -> None:
        """Mutations: pass a line that cannot be split -> `A=$(x)` leaves without `A`; count every
        program as understood -> `. ./vars` does."""
        run, kept = "robosled run -- npm test", "robosled run --where local -- npm test"
        for line in ["A=$(x) RUN", "A=`x` RUN", "A=${B:-1} RUN", "export A=$(x)\nRUN", "env A=1 RUN",
                     "(export A=1; RUN)", "if true; then A=1 RUN; fi", "declare -x A=1; RUN",
                     "set -a; . ./.env.test; set +a; RUN", "source ./vars.sh && RUN",
                     "export -n A; RUN", "A=1 RUN # note"]:
            with self.subTest(line=line):
                self.assertEqual(offered(line.replace("RUN", run), "npm test@proj"),
                                 line.replace("RUN", kept))
                self.assertIsNone(offered(line.replace("RUN", kept), "npm test@proj"))
                self.assertIsNone(offered(line.replace("RUN", run), "cargo test@proj"))
        self.assertEqual(offered("make x && cargo test", "cargo test@proj"),
                         "make x && robosled run --restart=yes --where local -- cargo test")

    def test_requires_one_of_its_words_or_a_word_starting_with_one(self) -> None:
        """Mutation: drop the `requires` check -> `go test ./internal/x` and serial pytest match."""
        self.assertEqual(offered("uv run pytest -n4"), "robosled run --restart=yes -- uv run pytest -n4")
        for command in ["go test ./internal/x", "pytest tests/unit"]:
            with self.subTest(command=command):
                self.assertIsNone(offered(command))

    def test_a_path_shaped_program_may_be_spelled_with_a_leading_dot_slash(self) -> None:
        """Mutation: compare program words with == only -> `./.venv/bin/pytest -n 4` passes."""
        self.assertEqual(
            offered("./.venv/bin/pytest -n 4"),
            "robosled run --restart=yes -- ./.venv/bin/pytest -n 4",
        )

    def test_no_default_shape_runs_a_command_that_may_not_be_safe_to_rerun(self) -> None:
        """The offer declares the command restartable, so the defaults hold only tests and builds.
        Mutation: put `make -j`, Gradle or `xcodebuild` back -> a deploy target is offered."""
        for command in ["make -j8 deploy", "./gradlew publish", "gradle flywayMigrate",
                        "xcodebuild -exportArchive -archivePath build/App.xcarchive"]:
            with self.subTest(command=command):
                self.assertIsNone(offered(command))

    def test_a_wrapped_or_unknown_command_is_not_offered(self) -> None:
        for command in ["robosled run --restart=yes -- go test ./...", "robosled run -- go test ./...", "ls -la",
                        "ssh host go test ./...", "A=1", "echo $(go test ./...)"]:
            with self.subTest(command=command):
                self.assertIsNone(offered(command))


class ShapeFile(unittest.TestCase):
    def write(self, document: object) -> Path:
        directory = Path(tempfile.mkdtemp())
        path = directory / "shapes.json"
        path.write_text(json.dumps(document), encoding="utf-8")
        return path

    def test_unknown_keys_and_empty_programs_are_refused(self) -> None:
        for document in [{"shape": []}, {"shapes": [{"programs": []}]},
                         {"shapes": [{"programs": [[]]}]},
                         {"shapes": [{"programs": [["go"]], "label": "go-test"}]},
                         {"shapes": [{"programs": [["go"]], "need": "mem=2"}]}]:
            with self.subTest(document=document):
                with self.assertRaises(ValueError):
                    hook.load_shapes(self.write(document))


class Responding(unittest.TestCase):
    def setUp(self) -> None:
        self.home = Path(tempfile.mkdtemp())

    def respond(self, stdin: str, has_robosled: bool = True) -> dict | None:
        out = hook.respond(stdin, self.home, has_robosled)
        return json.loads(out) if out else None

    def reason(self, command: str, **kwargs) -> str:
        return self.respond(payload(command, **kwargs))["hookSpecificOutput"]["permissionDecisionReason"]

    def test_reason_names_no_agent(self) -> None:
        """Claude Code and Codex read the same reason. Mutation: put "Claude" or the older-robosled
        sentence back in the reason -> red."""
        reason = self.reason("go test ./...")
        self.assertNotIn("Claude", reason)
        self.assertNotIn("-restart is an unknown flag", reason)

    def test_codex_payload_is_refused_once(self) -> None:
        """Mutation: pass when `transcript_path` is null -> Codex is never refused."""
        decision = self.respond(payload("cargo test", codex=True))["hookSpecificOutput"]
        self.assertEqual(decision["permissionDecision"], "deny")
        self.assertIn("\nrobosled run --restart=yes -- cargo test\n", decision["permissionDecisionReason"])
        self.assertIsNone(self.respond(payload("cargo test", codex=True)))

    def test_a_codex_review_of_a_recorded_call_is_no_refusal(self) -> None:
        """Codex marks a review of a recorded call, which runs nothing, with `review_only`. Mutation:
        ignore the field -> the review is refused and the real call after it passes unrefused."""
        real = payload("cargo test", codex=True)
        review = json.dumps({**json.loads(real), "review_only": True})
        self.assertIsNone(self.respond(review))
        self.assertIsNotNone(self.respond(real))

    def test_the_refusal_says_when_to_choose_no(self) -> None:
        """Mutation: drop the `--restart=no` advice from the reason -> red."""
        reason = self.reason("go test ./...")
        for want in ["Change it to `--restart=no`", "setup or teardown scripts", "shared database",
                     "external services", "shared files"]:
            self.assertIn(want, reason)

    def test_a_shape_outside_the_defaults_is_flagged(self) -> None:
        """Mutation: never warn -> `./ci.sh` from the user's file is offered with no warning."""
        user = self.home / hook.USER_SHAPES
        user.parent.mkdir(parents=True)
        user.write_text(json.dumps({"shapes": [{"programs": [["./ci.sh"]]},
                                               {"programs": [["cargo", "test"]]}]}))
        self.assertIn("your own shape file", self.reason("./ci.sh"))
        self.assertNotIn("your own shape file", self.reason("cargo test"))

    def test_a_refusal_denies_with_the_offer(self) -> None:
        decision = self.respond(payload("go test ./..."))["hookSpecificOutput"]
        self.assertEqual(decision["hookEventName"], "PreToolUse")
        self.assertEqual(decision["permissionDecision"], "deny")
        self.assertIn("\nrobosled run --restart=yes -- go test ./...\n",
                      decision["permissionDecisionReason"])

    def test_only_a_label_that_may_leave_is_asked_for_its_variables(self) -> None:
        """Mutations: ask with a pool alone -> the run of `make` is refused, which never leaves; skip
        an entry that is not read -> the inline one leaves unasked."""
        config = self.home / hook.CONFIG
        config.parent.mkdir(parents=True)
        needs = self.home / hook.NEEDS
        needs.write_text('[needs."npm test@p"]\nwhere = "anywhere"\n[needs.make]\nmem = "1G"\n'
                         '[needs."go vet@p"]\nwhere = "local"\n')
        self.assertIsNone(self.respond(payload("A=1 robosled run --restart=no -- npm test")))
        config.write_text("[pool.hosts]\nalpha = \"alpha\"\n")
        for command in ["A=1 robosled run --restart=no -- make", "A=1 robosled run -- go vet"]:
            self.assertIsNone(self.respond(payload(command)))
        reason = self.reason("A=1 robosled run --restart=no -- npm test")
        self.assertIn("\nA=1 robosled run --needs-env A --restart=no -- npm test\n", reason)
        self.assertNotIn("heavy", reason)
        self.assertIn("`--where local` keeps", self.reason("A=$(x) robosled run -- npm test"))
        needs.write_text('[needs.make]\nwhere = "anywhere"\n')
        self.assertIsNone(self.respond(payload("B=1 robosled run -- go vet")))
        needs.write_text('[needs]\n"go vet" = { where = ["alpha"] }\n')
        for n, pool in enumerate(['pool.hosts.alpha = "a"\n', 'pool = { hosts = { alpha = "a" } }\n']):
            config.write_text(pool)
            self.assertIsNotNone(self.respond(payload(f"A{n}=1 robosled run -- go vet")))

    def test_the_refusal_speaks_of_memory_and_a_time_limit(self) -> None:
        """Mutation: drop the memory wording or the time-limit advice from the refusal -> red."""
        reason = self.respond(payload("go test ./..."))["hookSpecificOutput"]["permissionDecisionReason"]
        self.assertIn("memory", reason)
        self.assertIn("if your tool has a time limit, run it in the background or raise the limit", reason)
        for gone in ["--label", "{n", "cores", "budget"]:
            self.assertNotIn(gone, reason.replace("robosled", ""))

    def test_an_identical_retry_passes_for_that_session_and_agent_only(self) -> None:
        """In Claude Code's payload and Codex's, each agent of a session is refused once. Mutations:
        make refused_before always return False -> the retry is refused again; key the record on the
        session alone -> the second agent passes unrefused."""
        for codex in (False, True):
            with self.subTest(codex=codex):
                self.home = Path(tempfile.mkdtemp())

                def sent(command: str = "go test ./...", **kwargs) -> dict | None:
                    return self.respond(payload(command, codex=codex, **kwargs))

                self.assertIsNotNone(sent())
                self.assertIsNone(sent())
                self.assertIsNotNone(sent(agent="a1"))
                self.assertIsNotNone(sent(agent="a2"))
                self.assertIsNone(sent(agent="a1"))
                self.assertIsNone(sent(agent="a2"))
                self.assertIsNotNone(sent(session="s2"))
                self.assertIsNotNone(sent("go test -race ./..."))

    def test_the_ledger_holds_digests_not_commands(self) -> None:
        self.respond(payload("go test -run SecretName ./..."))
        ledger = hook._ledger(self.home / hook.STATE, "s1", "")
        self.assertNotIn("SecretName", ledger.read_text())
        self.assertEqual(ledger.stat().st_mode & 0o777, 0o600)

    def test_passes_without_robosled_or_outside_bash(self) -> None:
        """Mutation: drop the `has_robosled` check -> a machine without robosled is refused."""
        self.assertIsNone(self.respond(payload("go test ./..."), has_robosled=False))
        self.assertIsNone(self.respond(payload("go test ./...", tool="Edit")))

    def test_the_user_shape_file_replaces_the_defaults(self) -> None:
        user = self.home / hook.USER_SHAPES
        user.parent.mkdir(parents=True)
        user.write_text(json.dumps({"shapes": [{"programs": [["./ci.sh"]]}]}))
        self.assertIsNone(self.respond(payload("go test ./...")))
        reason = self.respond(payload("./ci.sh"))["hookSpecificOutput"]["permissionDecisionReason"]
        self.assertIn("\nrobosled run --restart=yes -- ./ci.sh\n", reason)

    def test_its_own_failure_is_a_pass(self) -> None:
        """Mutation: re-raise in respond's handler -> a broken shape file blocks every command."""
        user = self.home / hook.USER_SHAPES
        user.parent.mkdir(parents=True)
        user.write_text("{not json")
        self.assertIsNone(self.respond(payload("go test ./...")))
        self.assertIsNone(self.respond("not json"))
        self.assertIsNone(self.respond(json.dumps({"tool_name": "Bash", "tool_input": {}})))


class OtherAgents(unittest.TestCase):
    """Gemini CLI and Copilot CLI, which name themselves in the hook's one argument."""

    def test_each_is_refused_once_in_its_own_reply_format(self) -> None:
        """Mutations: give either one Claude Code's nested reply; compare Gemini's tool name with
        `Bash` -> red."""
        for agent, verdict, why in [("gemini", "decision", "reason"),
                                    ("copilot", "permissionDecision", "permissionDecisionReason")]:
            with self.subTest(agent=agent):
                home = Path(tempfile.mkdtemp())
                reply = json.loads(hook.respond(other_payload(agent, "cargo test"), home, True, agent))
                self.assertEqual(set(reply), {verdict, why})
                self.assertEqual(reply[verdict], "deny")
                self.assertIn("\nrobosled run --restart=yes -- cargo test\n", reply[why])
                self.assertEqual(hook.respond(other_payload(agent, "cargo test"), home, True, agent), "")
                self.assertEqual(hook.respond(other_payload(agent, "ls"), home, True, agent), "")

    def test_the_documented_command_refuses_in_that_format(self) -> None:
        """The configuration of docs/agent-setup.md, its command's arguments given to main.
        Mutations: ignore the argument in main -> Gemini is never refused, Copilot gets the nested
        reply; give Gemini's timeout, in milliseconds, Copilot's value, in seconds -> red."""
        for agent, event, matcher, timeout, verdict in [
                ("gemini", "BeforeTool", "run_shell_command", 10_000, "decision"),
                ("copilot", "PreToolUse", "Bash", 10, "permissionDecision")]:
            with self.subTest(agent=agent):
                got, group = documented_hook(agent)
                self.assertEqual((got, group["matcher"]), (event, matcher))
                self.assertEqual(group["hooks"][0]["timeout"], timeout)
                argv = shlex.split(group["hooks"][0]["command"].split(" || ")[0])[1:]
                home = Path(tempfile.mkdtemp())
                out = io.StringIO()
                with mock.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(home))), \
                        mock.patch("shutil.which", return_value="/usr/local/bin/robosled"), \
                        mock.patch("sys.argv", argv), \
                        mock.patch("sys.stdin", io.StringIO(other_payload(agent, "cargo test"))), \
                        contextlib.redirect_stdout(out):
                    self.assertEqual(hook.main(), 0)
                self.assertEqual(json.loads(out.getvalue())[verdict], "deny")

    def test_the_documented_command_passes_when_the_hook_cannot_run(self) -> None:
        """Both agents deny the call when a hook's command fails. Mutation: drop `|| true` from the
        page -> with no python3, or no script at the path, every shell command is denied."""
        empty = tempfile.mkdtemp()
        for agent in ("gemini", "copilot"):
            command = documented_hook(agent)[1]["hooks"][0]["command"]
            for path in (empty, os.environ.get("PATH", "")):
                with self.subTest(agent=agent, path=path):
                    result = subprocess.run(["/bin/sh", "-c", command], input="{}", text=True,
                                            env={"PATH": path}, capture_output=True, check=False)
                    self.assertEqual((result.returncode, result.stdout), (0, ""))


class Process(unittest.TestCase):
    def test_main_refuses_only_when_robosled_is_on_path(self) -> None:
        """Mutation: invert main's `shutil.which(...) is not None` -> neither case holds."""
        home = Path(tempfile.mkdtemp())
        for found, refused in [("/usr/local/bin/robosled", True), (None, False)]:
            with self.subTest(found=found):
                out = io.StringIO()
                with mock.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(home))), \
                        mock.patch("shutil.which", return_value=found), \
                        mock.patch("sys.stdin", io.StringIO(payload("go test ./...", session=str(found)))), \
                        contextlib.redirect_stdout(out):
                    self.assertEqual(hook.main(), 0)
                self.assertEqual("robosled run --restart=yes -- go test ./..." in out.getvalue(), refused)

    def test_the_hook_starts_no_process(self) -> None:
        """The `robosled` on PATH may be a repository's own, so the hook runs nothing, not even it.
        Mutation: run `robosled run --help` from main -> a process is started."""
        home = Path(tempfile.mkdtemp())
        started = []
        def spawn(*args, **kwargs):
            started.append(args)
            raise AssertionError("the hook started a process")
        out = io.StringIO()
        with mock.patch("pwd.getpwuid", return_value=SimpleNamespace(pw_dir=str(home))), \
                mock.patch("shutil.which", return_value="/repo/bin/robosled"), \
                mock.patch("subprocess.Popen", side_effect=spawn), \
                mock.patch("os.posix_spawn", side_effect=spawn), \
                mock.patch("os.fork", side_effect=spawn), \
                mock.patch("os.system", side_effect=spawn), \
                mock.patch("sys.stdin", io.StringIO(payload("go test ./..."))), \
                contextlib.redirect_stdout(out):
            self.assertEqual(hook.main(), 0)
        self.assertEqual(started, [])
        self.assertIn("robosled run --restart=yes -- go test ./...", out.getvalue())

    def test_the_script_exits_0_and_prints_only_a_refusal(self) -> None:
        bin_dir = Path(tempfile.mkdtemp())
        fake = bin_dir / "robosled"
        fake.write_text("#!/bin/sh\nexit 0\n")
        fake.chmod(0o755)
        env = {**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}"}
        for stdin, prints in [("garbage", False), (payload("ls"), False)]:
            with self.subTest(stdin=stdin):
                result = subprocess.run([sys.executable, str(HOOK)], input=stdin, env=env,
                                        capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, 0)
                self.assertEqual(bool(result.stdout), prints)
                self.assertEqual(result.stderr, "")


if __name__ == "__main__":
    unittest.main()
