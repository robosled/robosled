# Measured: parallel agents on a 16 GiB Mac and on Linux

Every number here was measured on Robosled 1.0.0 with its default settings (no reserve; the Linux
burn-in and the watchdog demo also turned the local telemetry record on): the release candidate, whose binary inputs are those of the tagged release. The records, the
harness and the analysis of each run are in
[robosled/evidence, 1.0](https://github.com/robosled/evidence/tree/main/1.0). The 16- and 19-agent runs' and
the watchdog demo's claims were registered before they ran and judged by a script committed with them;
the Linux burn-in is a burn-in, not a pre-registered claim.

## Sixteen agents on a 16 GiB Mac

On a MacBook Air (Apple M4, 16 GiB) on 2026-12-14, Robosled 1.0.0 and no Robosled at all took turns on
ten sets of 16 agents arriving 2 s apart. Each agent ran one real check of a public project at a pinned
commit: ten commands of seven kinds (a VS Code type check, FastAPI's and SQLAlchemy's test suites, Vue's
vitest suite, Caddy's `go test`, Caddy's `go build` in a `golang` container in Docker Desktop's VM, mypy
and ruff), with a 600 s limit from the agent's arrival that includes its wait in Robosled's queue. 600 s
is the largest timeout an agent's tool call allows; a shorter one, such as the 120 s default, would also
fail some queued checks. The arm that went first alternated, a rest came before every set, and Robosled
learned each check's need from three alone runs before the sets. Each claim needed 9 of 10 pairs;
every one held in 10 of 10.
The records: [robosled/evidence, 1.0/air-16](https://github.com/robosled/evidence/tree/main/1.0/air-16).

- **Without Robosled every set overloaded the Air** (10 of 10 pairs): swap grew by 2,239 to 4,686 MiB
  and macOS's memory pressure sat at warn or above for 256 to 525 s of each set, reaching critical in 8
  of 10 sets, for up to 245 s.
- **Failed checks:** 30 of 160 without Robosled (2 to 4 a set, all non-zero exits: 19 of FastAPI's
  suites, 11 of Vue's), none of 160 with it, Vue's six wall-clock tests counted apart (below). Fewer
  failures held in 10 of 10 pairs (one-sided sign test, p = 0.001).
- **Time: at the median, more than twice as fast.** No check hit the 600 s limit in either arm, so every time is complete.
  The mean time from an agent's arrival to its verdict was a median 0.33 of no Robosled's (0.22 to 0.44:
  lower in 10 of 10 pairs, against a registered bound of 1.04 times), and the whole set finished in a
  median 0.46 of the time (0.33 to 0.54). Robosled's queue peaked at 5 to 12 waiting checks a set.
- **Swap and kills:** with Robosled swap did not grow in any set and memory pressure never reached warn;
  no check was killed or gave up, and the watchdog stopped nothing.

**The limits of that run.** The load is the one tuned for the earlier 0.15.1 run until no-Robosled sets
failed checks and Robosled's did not; it was not changed for this one. Six of Vue's tests assert
wall-clock times and fail under CPU contention in both arms; Robosled gates memory, not CPU. They were
set apart after the first smoke of the earlier 0.15.1 run, when they were Robosled's only failures. Counting
them, 14 of Robosled's 20 Vue runs failed against 18 of 20 without it, and
14 failed checks against 37 overall. Without Robosled the other failures
are timing under CPU and memory contention together (test timeouts, the 600 s limit), and the run has no
arm with a plain cap on concurrent jobs, so it does not say how much of the result a job limit alone
would give: Robosled's queue also cuts CPU concurrency. One machine, one mix, no Rust check, default
settings. Docker was 29.10.1 rather than the registered 29.9.3.

## Nineteen agents in WSL2 on a Windows PC

In WSL2 (Ubuntu 24.04, a VM with 12 CPUs, 31 GiB of memory (32,098 MiB) and 8 GiB of swap) on a
Windows PC, on 2026-12-14, Robosled 1.0.0 and no Robosled at all took turns on ten sets of 19 agents arriving
3 s apart, in a fixed order for each pair. Each agent ran one real check of a public project at a pinned
commit: eight kinds from six projects (a VS Code type check, seven times; VS Code's oxlint three times;
Vue's vitest three times; Prometheus's `go test` twice; SQLAlchemy's and FastAPI's test suites, mypy on
FastAPI and ripgrep's `cargo test` once each). Measured alone, their peaks add up to 76 GiB, the seven
type checks' to 49 GiB. The 600 s limit and the alternation are as on the Mac, and Robosled learned each
check's need from one alone run before the pairs. Five claims were registered: M, that the load
overloaded the machine without Robosled, and P1 to P4 below; each needed 9 of 10 pairs, P2 all 10. Every
one held in 10 of 10 pairs. The records:
[robosled/evidence, 1.0/wsl-19](https://github.com/robosled/evidence/tree/main/1.0/wsl-19).

- **Without Robosled every set overloaded the VM** (M): swap grew by 8,088 to 8,112 MiB of the 8 GiB,
  available memory reached 0 MiB in every set, and the kernel's out-of-memory killer acted 15 times.
- **Failed checks (P1):** 55 of 190 without Robosled (3 to 10 a set), 2 of 190 with it; fewer failures
  in 10 of 10 pairs (one-sided sign test, p = 0.001). Without Robosled, 31 checks were killed (exit
  137): 15 by the kernel's out-of-memory killer and 16 by the harness's guard, which ends a set when
  available memory stays under 128 MiB for 180 s, so the VM does not freeze, and counts its unfinished
  checks as failed; it ended 2 of the 10 sets. 9 more VS Code type checks reached the 600 s limit, and 15
  exited non-zero from their tests. Robosled's 2 failures were both in one set and neither was a memory event: a
  case of a SQLAlchemy concurrency test that also failed in 2 of the sets without Robosled (another case
  of the same test failed in 2 more), and one of Vue's timing assertions.
- **With Robosled (P2, P4)** swap in use did not grow in any set, and the kernel swapped out 2 and 7
  pages in two sets and none in the other eight; memory stall time (PSI `some`) was at most 0.11 s a set against a median 108 s without it (32 to 195 s), the kernel killed nothing, the
  watchdog stopped nothing, and the lowest available memory read in any of its sets was 2,547 MiB. Its queue peaked at 8 to 11 waiting checks a set.
- **Time (P3):** the whole set finished sooner with Robosled in 10 of 10 pairs, in a median 499.1 s
  against 537.6 s (0.78 to 0.99 of the time), well inside the registered bound of 1.25 times. The mean
  time from an agent's arrival to its verdict was lower in 10 of 10 pairs too, a median 223 s against
  278 s. Both understate the gap: without Robosled 31 checks were killed and 9 cut off at the limit, and
  an agent would have to run them again.

**The limits of that run.** One VM on a Windows PC that a person also uses; one mix, tuned on the same
host for the earlier 0.15.1 run until checks without Robosled met the kernel's out-of-memory killer, and
not changed for this one. Robosled learned from one alone run per check. The VS Code type check leaves
out the project's tests, narrowed after the earlier run's first smoke, where Robosled's last type check finished 28 s
short of the 600 s limit; VS Code's dependencies were installed without their install scripts. Vue's
per-test timeout is 60 s instead of 5 s, and a name filter leaves out 137 of its 3,783 tests (the whole
`Suspense` suite and a performance test), more than the three that had failed in both arms from CPU load
in the smokes: that performance test and two `Suspense` cases. SQLAlchemy's `test/orm` and FastAPI's CLI test are left out so that each check
passes alone at its commit. The guard is the harness's, not Robosled's. The sampler pages like any other
process, so the lowest available memory, the swap in use and the queue peaks, read once a second, may miss
a moment, which can only understate the swap growth without Robosled; the stall time and the kills are
counter differences and do not. CPU contention is in both arms, and there is no arm with a
plain cap on concurrent jobs. Default settings.

## The Linux burn-in

On 2026-12-14 Robosled 1.0.0 went through a burn-in on Linux: fixed steps and pass rules, not a
pre-registered claim, and one pass rule was amended before the counted runs (the watchdog, below). It
ran on two AWS EC2 instances, m7i.xlarge (x86_64) and m8g.xlarge (arm64) (4 vCPUs, 16 GiB, Ubuntu 24.04,
no swap of their own), and in ten jobs on GitHub-hosted runners, each on a VM of its own (4 CPUs, about
16 GiB, Ubuntu 24.04): the four x86_64 jobs for the smoke, learning, admission and the watchdog without
swap on AWS-backed VMs, the x86_64 watchdog with swap and all five arm64 jobs on Azure-backed ones.
It also ran on the WSL2 PC of the 19-agent run, with that machine's own 8 GiB swap only (no sudo there,
so no swapfile, no runs without swap and no cgroup step).
Admission and the watchdog ran once without swap and once with a 4 GiB swapfile the kit added; the kit
turned the local telemetry record on and configured nothing else. The kit, its pass rules and every file
it collected: [robosled/evidence,
1.0/burnin](https://github.com/robosled/evidence/tree/main/1.0/burnin).

- **Smoke.** `version`, `doctor`, `status --json` and a run exited 0 on both EC2 instances, in both
  GitHub smoke jobs and on the WSL2 PC. A run with `--restart=yes` had `oom_score_adj` 500; one with `--restart=no` kept
  the shell's own.
- **Learning.** Eight checks from real projects (type checks and a lint on VS Code, Vue's tests, pytest
  on SQLAlchemy and FastAPI, mypy, a Go check on Prometheus, ripgrep's `cargo test`), each run alone
  from an empty state, exited 0, and all eight labels learned their normal, in every job that ran them.
- **Admission.** Six of those kinds (no lint, no `cargo test`), with more type checks added until their
  peaks alone came to about twice the machine's memory and swap, arrived 3 s apart; three pairs per
  machine and swap setting, with and without Robosled taking turns, 600 s limit. With Robosled, in all
  27 sets on five machines (24 on native Linux, 3 in WSL2): no check failed or timed out, the kernel killed nothing, memory stall time (PSI `some`) was
  at most 2.5 s a set, and 4 to 7 checks waited at the queue's peak. Without Robosled every set
  overloaded, as the kit defines it. On EC2 without swap the kit's guard never fired: the kernel's
  out-of-memory killer killed 2 checks in each set, and 2 to 4 failed (those 2 and up to 2 that exited
  non-zero); with swap, swap grew by 4,030 to 4,095 MiB of the 4 GiB, stall time was 145 to 481 s a set,
  and 4 to 7 checks failed a set. The kit's guard (available memory under 128 MiB for 60 s) ended 4 of
  the 6 sets, and 4 to 6 of the failures in each of those were its own kills: of the 35 failures in the
  6 sets, 21 were the guard's kills, 7 the kernel's, 1 a timeout and 6 non-zero exits. A GitHub-hosted
  runner shuts down when the kernel kills a process for memory, so there the kit ended each set without
  Robosled once available memory stayed under 2 GiB for 5 s: it ended all 12 early (swap, where there
  was any, grew by 1 to 392 MiB; stall time was at most 2.4 s a set), and its 7 to 9 failures a set are
  all checks it killed or never started: no check failed on its own, and the kernel killed nothing.
  On the WSL2 PC the kit's 128 MiB guard ended all 3 sets without Robosled and killed the 13 checks
  still running in each; swap grew by 8,098 to 8,117 MiB in those sets and did not grow with Robosled.
- **Watchdog.** Three trials per machine and swap setting, each from a fresh state: a label learned a
  256 MiB normal, then three hogs of that label, each growing to 40 % of available memory plus free
  swap, started 1 s apart with `--restart=yes`. With swap, the watchdog stopped the youngest hog in
  every trial and ran it again, never hog 1, and every hog exited 0, in 15 of 15 trials on five machines (12 on native Linux, 3 in WSL2):
  in the GitHub x86_64 job (an Azure-backed VM) and on the WSL2 PC it stopped hogs 2 and 3, youngest
  first, on EC2 and in the GitHub arm64 job hog 3 alone. The pass
  rule was amended on the morning of the run, before the counted runs started, from "hogs 2 and 3 both
  stopped" to the rule registered for the Mac (at least one stop, hog 1 never stopped), which is the
  documented behaviour: the youngest first, only as many as needed. Under the original wording this step
  passed in that GitHub x86_64 job and on the WSL2 PC only. Without swap the watchdog stopped nothing: in every trial the
  kernel's out-of-memory killer took one hog (a `--restart=yes` run, score 500), which exited 137 and
  was not run again, and the other two exited 0. The kit lowered sshd's own score to −900 for these
  steps; on GitHub's runners it ran them in a systemd scope with `OOMPolicy=continue`, so the kill did
  not end the job.
- **Cgroup.** A smaller mix ran inside a systemd scope with `MemoryMax=8G`. Robosled took the scope's
  limit as its budget: its headroom never went above `memory.max`, a queue formed, no check failed, and
  the scope recorded no out-of-memory kill.

## The watchdog

Three memory hogs that each grow to 6 GiB start under a label that had learned 256 MiB, so all three are
admitted and the Air runs short. Each of 3 demos passed: the watchdog stopped hogs 2 and 3 once
each, never hog 1, and both ran again to exit 0; no hog gave up. macOS's memory pressure sat at warn or
above for 21 to 27 s of each demo, and swap grew by 2,778 to 3,263 MiB. The demos ran on 2026-12-14,
right after the 16-agent run, on Robosled 1.0.0 with its default settings and the local telemetry record on. The records:
[robosled/evidence, 1.0/demo](https://github.com/robosled/evidence/tree/main/1.0/demo).

## What Robosled itself costs

Robosled's own process takes under a quarter of one percent of one core per run. On the same Air, 2026-12-14, N concurrent `robosled run --restart=yes --mem 64M -- sleep 120`, each
`robosled` process's own CPU time over a window in which all N ran, as a share of one core (the
machine's one-minute load average was 2.10 before and 1.38 after):

| concurrent runs | CPU per run, share of one core |
|---|---|
| 1 | 0.219 % |
| 4 | 0.105 to 0.237 % |
| 8 | 0.097 to 0.193 % |

[`calibration/cost.py`](../calibration/cost.py) measures it; the records:
[robosled/evidence, 1.0/cost](https://github.com/robosled/evidence/tree/main/1.0/cost).

## Earlier measurements

Releases before 0.5.0 were measured against running the same work without the tool
([the runs, their records and their limits](https://github.com/robosled/evidence/tree/main/air-v04));
admission has changed since, so those numbers are not repeated here.
