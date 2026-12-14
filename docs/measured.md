# Measured: parallel agents on a 16 GiB Mac and on Linux

Every number here was measured on Robosled 1.0.0 with its default settings (no reserve; the Linux
burn-in and the watchdog demo also turned the local telemetry record on): the release candidate, whose binary inputs are those of the tagged release. The records, the
harness and the analysis of each run are in
[robosled/evidence, 1.0](https://github.com/robosled/evidence/tree/main/1.0). The 16-agent run's and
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
learned each check's need from three alone runs before the sets. Each claim needed 9 of 10 pairs.
The records: [robosled/evidence, 1.0/air-16](https://github.com/robosled/evidence/tree/main/1.0/air-16).

- **Without Robosled every set overloaded the Air** (10 of 10 pairs): swap grew by 2,239 to 4,686 MiB
  and macOS's memory pressure sat at warn or above for 256 to 525 s of each set.
- **Failed checks:** 30 of 160 without Robosled (2 to 4 a set, all non-zero exits: 19 of FastAPI's
  suites, 11 of Vue's), none of 160 with it, Vue's six wall-clock tests counted apart (below). Fewer
  failures held in 10 of 10 pairs (one-sided sign test, p = 0.001).
- **Time:** the mean time from an agent's arrival to its verdict was a median 0.33 of
  no Robosled's (0.22 to 0.44; within 1.04 times in 10 of 10 pairs), and the whole set finished in a
  median 0.46 of the time. Robosled's queue peaked at 5 to 12 waiting checks a set.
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

In WSL2 (Ubuntu 24.04) on a Windows PC, with 12 CPUs, {{K.mem}} GiB of memory and {{K.swap}} GiB of swap,
on {{K.date}}, Robosled 1.0.0 and no Robosled took turns on ten sets of 19 agents arriving 3 s apart, in
ten fixed orders. Each agent ran one real check of a public project at a pinned commit: eight kinds from
six projects (a VS Code type check, seven times; VS Code's oxlint three times; Vue's vitest three times;
Prometheus's `go test` twice; SQLAlchemy's and FastAPI's test suites, mypy on FastAPI and ripgrep's
`cargo test` once each). Their peaks alone add up to {{K.peaks_sum}} GiB. The 600 s limit and the
alternation are as on the Mac. {{K.verdicts: "Every claim held in 10 of 10 pairs" or per claim}}

- **Without Robosled {{K.M verdict}}:** swap grew by {{K.F.swap_min}} to {{K.F.swap_max}} MiB, available
  memory reached {{K.F.avail_min}}, and the kernel's out-of-memory killer acted {{K.F.oomkills}} times.
- **Failed checks:** {{K.F.failed}} of 190 without Robosled ({{K.F.per_set_min}} to {{K.F.per_set_max}} a
  set), {{K.K.failed}} of 190 with it; fewer failures held in {{K.P1.pairs}} of 10 pairs (p = {{K.P1.p}}).
  {{K.F.by_kind sentence}}. The harness's guard ends a set when available memory stays under 128 MiB for
  180 s, so the VM does not freeze, and its unfinished checks count as failed; {{K.guarded sentence}}.
- **With Robosled** swap {{K.K.swap sentence}}, memory stall time (PSI `some`) was {{K.K.psi}} against a
  median {{K.F.psi_median}} s without it ({{K.F.psi_min}} to {{K.F.psi_max}} s), the kernel killed
  {{K.K.oomkills}}, and the watchdog stopped {{K.K.stops}}. Its queue peaked at {{K.K.queue_min}} to
  {{K.K.queue_max}} waiting checks.
- **Time:** the whole set finished in a median {{K.K.makespan_median}} s against {{K.F.makespan_median}} s
  (P3: within 1.25 × in {{K.P3.pairs}} of 10).

**The limits of that run.** One VM on a Windows PC that a person also uses; one mix, tuned on the same
host for the earlier run. The VS Code type check leaves out the project's tests. Vue's per-test timeout
is 60 s instead of 5 s, and 137 of its 3,783 tests are left out: they failed in both arms from CPU load
alone. SQLAlchemy's `test/orm` and FastAPI's CLI test are left out so that each check passes alone at its
commit. The emergency guard is the harness's, not Robosled's. CPU contention is in both arms, and there
is no arm with a plain cap on concurrent jobs. Default settings. {{K deviations}}

## Native Linux

On 2026-12-14 Robosled 1.0.0 went through a burn-in on Linux: fixed steps and pass rules, not a
pre-registered claim, and one pass rule was amended before the counted runs (the watchdog, below). It
ran on two AWS EC2 instances, m7i.xlarge (x86_64) and m8g.xlarge (arm64) (4 vCPUs, 16 GiB, Ubuntu 24.04,
no swap of their own), and in ten jobs on GitHub-hosted runners, each on a VM of its own (4 CPUs, about
16 GiB, Ubuntu 24.04): the four x86_64 jobs for the smoke, learning, admission and the watchdog without
swap on AWS-backed VMs, the x86_64 watchdog with swap and all five arm64 jobs on Azure-backed ones.
Admission and the watchdog ran once without swap and once with a 4 GiB swapfile the kit added; the kit
turned the local telemetry record on and configured nothing else. The kit, its pass rules and every file
it collected: [robosled/evidence,
1.0/burnin](https://github.com/robosled/evidence/tree/main/1.0/burnin).

- **Smoke.** `version`, `doctor`, `status --json` and a run exited 0 on both EC2 instances and in both
  GitHub smoke jobs. A run with `--restart=yes` had `oom_score_adj` 500; one with `--restart=no` kept
  the shell's own.
- **Learning.** Eight checks from real projects (type checks and a lint on VS Code, Vue's tests, pytest
  on SQLAlchemy and FastAPI, mypy, a Go check on Prometheus, ripgrep's `cargo test`), each run alone
  from an empty state, exited 0, and all eight labels learned their normal, in every job that ran them.
- **Admission.** Six of those kinds (no lint, no `cargo test`), with more type checks added until their
  peaks alone came to about twice the machine's memory and swap, arrived 3 s apart; three pairs per
  machine and swap setting, with and without Robosled taking turns, 600 s limit. With Robosled, in all
  24 sets: no check failed or timed out, the kernel killed nothing, memory stall time (PSI `some`) was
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
- **Watchdog.** Three trials per machine and swap setting, each from a fresh state: a label learned a
  256 MiB normal, then three hogs of that label, each growing to 40 % of available memory plus free
  swap, started 1 s apart with `--restart=yes`. With swap, the watchdog stopped the youngest hog in
  every trial and ran it again, never hog 1, and every hog exited 0: in the GitHub x86_64 job (an
  Azure-backed VM) it stopped hogs 2 and 3, on EC2 and in the GitHub arm64 job hog 3 alone. The pass
  rule was amended on the morning of the run, before the counted runs started, from "hogs 2 and 3 both
  stopped" to the rule registered for the Mac (at least one stop, hog 1 never stopped), which is the
  documented behaviour: the youngest first, only as many as needed. Under the original wording this step
  passed in that GitHub x86_64 job only. Without swap the watchdog stopped nothing: in every trial the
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

On the same Air, 2026-12-14, N concurrent `robosled run --restart=yes --mem 64M -- sleep 120`, each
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
([the runs, their records and their limits](../evidence/air-v04/README.md)); admission has changed since,
so those numbers are not repeated here.
