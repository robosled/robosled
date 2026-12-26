# Contributing

Thanks for helping. Issues and pull requests are welcome; for anything larger than a fix, open an
issue first so the design can be settled before the code. Security problems go through
[SECURITY.md](SECURITY.md), not a public issue. Everyone follows the
[code of conduct](CODE_OF_CONDUCT.md).

robosled is MIT licensed ([LICENSE](LICENSE)), and contributions are taken under the same license:
by opening a pull request you agree that your change is licensed under the MIT license, as the rest
of the repository is. No contributor agreement or sign-off line is needed.

## Where to start

- **A question** goes in an issue with the `question` label.
- **A first issue** is one labelled `good first issue`: a small change with a test that shows it.
  Each names the file, the behavior it wants and the command that checks it. If none is open, or you
  want to work on something else, say so in an issue first.
- **A bug report** gives `robosled version`, the system and the smallest sequence of commands that
  shows it; the issue form asks for each.

## Ground rules

- **The protocol comes first.** [`PROTOCOL.md`](PROTOCOL.md) is normative. A change to on-disk
  behavior changes `PROTOCOL.md` in the same pull request, keeps its contract inventory (section 2)
  complete, and is called out in the description and in [`CHANGELOG.md`](CHANGELOG.md).
- **No new dependencies** beyond those `Cargo.toml` names without the maintainer's agreement. A
  dependency change updates `Cargo.lock`, passes `cargo deny check` ([`deny.toml`](deny.toml)) and
  regenerates [`THIRD_PARTY_LICENSES.md`](THIRD_PARTY_LICENSES.md) from `cargo metadata` with
  `python3 -I scripts/licenses.py > THIRD_PARTY_LICENSES.md`; CI fails when the two differ.
- **Nothing leaves the machine.** robosled sends nothing anywhere, opens no network connection
  itself and writes nothing outside the user's state directory. The one exception is the pool: with
  `[pool]` naming other machines and a run that opts in, robosled runs `ssh` to them, and a sent
  run's snapshot adds git objects to that run's own repository (README, "Several machines"); a
  change keeps it the only one. The optional local record is off by default. `status --docker` reads the local Docker socket when asked; robosled connects only to
  unix sockets on this machine, and a change must keep it so. Looking up the user's home directory
  goes through the system's name services, which may contact a directory service such as LDAP
  ([SECURITY.md](SECURITY.md)). The run log and the local record never hold the
  environment, nor the command line beyond a label, which an auto-label takes from the command's shape
  (README, "Labels are automatic").
- **The library crates stay quiet.** `robosled-core` and `robosled-sys` never print and never choose
  an exit status, and the engine never decides on its own to run unbudgeted; the `robosled` crate
  does all of it.
- **One crate holds `unsafe`.** `robosled-sys` wraps the system calls; every other crate keeps the
  workspace's `unsafe_code = "forbid"`. Each `unsafe` block carries a `SAFETY:` comment.
- **Every invariant-bearing test names the mutation that turns it red.** A mutation is one
  deliberate break of the code the test guards: invert a comparison, drop a check, skip an unlock.
  Make it, run the test, see it fail for that reason and no other, revert it, and paste both
  outputs in the pull request. An assertion nobody has seen fail is not coverage.
- English for all prose, comments and messages.

## Build

The toolchain is the one [`rust-toolchain.toml`](rust-toolchain.toml) names; `rustup` installs it.

```sh
cargo build --release --locked      # target/release/robosled
```

## Test

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs four kinds of job. `rust / <os>`, on
`macos-26` (named `macos-latest`), `ubuntu-24.04` and `ubuntu-24.04-arm`, runs in this order:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --locked --features testhooks -- -D warnings
cargo test --workspace --locked
cargo test --workspace --locked --features testhooks      # on Linux also --target <arch>-unknown-linux-musl
cargo build --release --locked      # on Linux also --target <arch>-unknown-linux-musl
cargo-deny check bans licenses sources
```

and between the build and `cargo-deny` checks that the release binary holds no test hook (and that
the same search finds them in a release build with the hooks), that the
packaged `robosled-sys` does not compile with `--features testhooks`, and that the binary runs its
`version`, `doctor` and `run --restart=yes --mem 64M -- true`. `cargo-deny` is pinned, with its
checksum, in the workflow. `conformance / <os>`, on the same three systems, runs
`go vet -tags robosled_testhooks ./conformance/...`, the suite against the hook build (below) and
the Claude Code hook's `python3 -m unittest` in `integrations/claude-code`. `repository checks`
runs `go vet -tags robosled_testhooks ./...`, `go test -count=1 ./internal/repocheck/` (no local path,
no Markdown name that resolves to nothing, the plugin's version is the crate's, the installer URLs name
the marketplace's tag) and compares `THIRD_PARTY_LICENSES.md` with `scripts/licenses.py`'s output.
The Go parts need a Go toolchain. On a pull request, a job named `changes` first skips the Rust and conformance jobs when only documents, records or issue templates
changed; every other event runs all of them.

- **Test hooks.** Pause points for deterministic traces, a clock offset, machine readings and the
  other substitutes of `crates/robosled-core/src/hooks.rs` compile only with the `testhooks`
  feature, read `ROBOSLED_TESTHOOK_*` variables and `[memory] reserve` (a size kept free in place of
  the percent) from the configuration, and are inert without it. A release build never
  enables it, and CI fails when a release binary contains the string `ROBOSLED_TESTHOOK`: a hook
  must not be reachable from an environment a repository or an agent supplies.
- **Conformance.** [`conformance/`](conformance) drives real processes through the queue traces,
  against temporary state directories whose paths contain a space, and reads those through a
  reader of its own that follows `PROTOCOL.md`, never through the binary. It runs a binary built
  with the hooks, named by `ROBOSLED_BIN`:

  ```sh
  cargo build --locked -p robosled --features testhooks
  ROBOSLED_BIN="$PWD/target/debug/robosled" go test -tags robosled_testhooks -short ./conformance/
  ```

  Without `-short` it runs at full length.
- **The Claude Code hook.** [`integrations/claude-code`](integrations/claude-code) is a plugin
  whose hook is one Python file (Python 3.9 or newer, standard library only), so that it runs on
  the `python3` macOS ships. It never decides anything about the budget: it only offers a command
  back with `robosled run` in front of it.

- **Fuzzing.** [`fuzz/`](fuzz) holds `cargo fuzz` targets for the parsers of what another process, an
  older client or a person writes. They need a nightly toolchain and cargo-fuzz, and
  [`weekly.yml`](.github/workflows/weekly.yml) runs them once a week, with the check for new
  advisories. To run one:

  ```sh
  mkdir -p fuzz/corpus/bodies
  cargo +nightly fuzz run bodies fuzz/corpus/bodies fuzz/seeds/bodies -- -max_total_time=60
  ```

  An input that fails becomes a case of a unit test beside the parser. An entry point into a private
  parser is a function under `#[cfg(fuzzing)]`, which only cargo-fuzz sets.

### State directories in tests

Never point a test at your real budget. `ROBOSLED_STATE_DIR` (an absolute path) gives a separate
budget and moves the configuration to `$ROBOSLED_STATE_DIR/config.toml` with it:

```sh
ROBOSLED_STATE_DIR="$(mktemp -d)/state" \
  ./target/release/robosled run --restart=yes --mem 512M -- sh -c 'echo $ROBOSLED_HOLD'
```

## Pull requests

Fill in the template: what changed and why, the commands you ran with what they printed, and the
mutation that reddens each new invariant test. Add an entry in the unreleased section of
[`CHANGELOG.md`](CHANGELOG.md) for anything a user or a client implementer would notice.

## Releases

Releases are cut by the maintainer by pushing a `v*` tag on a commit of `main` whose crate version
it names. The release workflow refuses a tag whose commit is not on `main` or that names another
version, reruns CI on it, builds each archive with
`cargo build --release --locked --target <target>` on a runner of its own (`aarch64-apple-darwin`
on `macos-26`, `x86_64-unknown-linux-musl` on `ubuntu-24.04`, `aarch64-unknown-linux-musl` on
`ubuntu-24.04-arm`), checks that the binary prints `robosled <version> (protocol formats: 8)`,
writes `checksums.txt`, attests the archives' build provenance in a job of
its own, verifies both, and only then publishes the GitHub release. Then, in the `release`
environment and for a tag without a pre-release part, it publishes one wheel per archive, holding
that archive's binary (`scripts/wheel.py`), to PyPI, and the three crates to crates.io, both with
trusted publishing. Links in `README.md` start with `/`: crates.io looks for any other relative link
below `crates/robosled/`. The crates pin each other's exact version, so a version bump changes
`Cargo.toml` in three places, `integrations/claude-code/.claude-plugin/plugin.json` in a fourth, and
two lock files: `Cargo.lock`, which any cargo build without `--locked` updates, and `fuzz/Cargo.lock`,
with `cargo update --manifest-path fuzz/Cargo.toml robosled-core robosled-sys`. CI fails when any of
them is left behind. A manual run of the workflow is a dry run: it does all of that but publish.

Before pushing a tag, check that the PyPI project and each of the three crates have a trusted publisher
for `release.yml` and the `release` environment: the workflow has no registry token to fall back on.
If a release stops partway, use **Re-run failed jobs**, never **Re-run all jobs**: the registry jobs skip
what is already published, but the job that creates the GitHub release fails when it exists.

The Claude Code plugin is served from the tag that `.claude-plugin/marketplace.json` names in its
entry's `ref`, not from `main`. Once the release is published, move that `ref` to the new tag in a
pull request of its own; not before, because until the tag exists the entry names nothing to
fetch and the plugin cannot be installed. Claude Code reads the plugin's `version` from
`plugin.json` at the tag the `ref` names and offers an update only when that string changes; as it
is the crate version, moving the `ref` offers the new release. Do not set `version` in the entry
as well: Claude Code ignores it when `plugin.json` has one. The same pull request moves the
installer URLs in `README.md`, `skills/robosled/SKILL.md`, `site/index.html` and the header of
`install.sh` to the new tag: CI fails while any of them names another tag than the `ref`. They name a
published tag, never `main`, so what an agent pipes to `sh` cannot change under a listing; and never
the tag a bump is about to create, which does not exist until the bump is merged.

So the documents at a tag pipe the previous release's `install.sh`, which installs the newest release.
A release that renames the archives, `checksums.txt` or `.github/workflows/release.yml` breaks that
older script: keep the old names working for one more release.

The Anthropic plugin directory reads neither the tag nor `main`: it follows the `directory`
branch, which holds a skill-only plugin (`.claude-plugin/plugin.json`, `.claude-plugin/icon.png`,
`skills/robosled/SKILL.md`, `README.md`, `LICENSE`), because the directory takes only Markdown,
text, JSON, YAML and images from an organization that is not Verified, and the full plugin's hook
is Python. The branch's skill differs from `main`'s on purpose: its step 2 and its description send
the user to the install instructions and run no installer. Once the release is published, bring over
what changed in the skill since the release the branch holds (vA.B.C, its `version`), keep the branch's
wording where the two conflict, and set `version` to the new one, since a directory install is offered
an update only when it changes:

```sh
git switch directory
git diff vA.B.C vX.Y.Z -- skills/robosled LICENSE | git apply --3way
git grep -n install.sh -- skills     # must find nothing
# set "version": "X.Y.Z" in .claude-plugin/plugin.json
claude plugin validate --profile directory --strict .
git commit -am "chore: skill-only plugin for the Anthropic directory, from vX.Y.Z"
git push origin directory
git switch main
```

The directory scans the new commit within about 6 hours, or at once with **Check for new
commits** on the plugin's page; if a passing version does not go live by itself, select
**Publish** there.

The formula in `robosled/homebrew-tap` names the archives and their checksums: it moves to the new
release once it is published.
