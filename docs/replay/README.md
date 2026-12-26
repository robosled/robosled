# Replay of the 16-agent run on a 16 GiB Mac

A replay of recorded data, not a screen recording. It draws one pair of the measured run in
[`docs/measured.md`](../measured.md) from that run's public records: the same 16 checks (test suites, type checks,
a linter and builds) arriving 2 s apart, once without Robosled and once with Robosled 1.0.0, each shown from its
own first arrival on one clock.

- `replay-16gb-mac-light.gif`, `replay-16gb-mac-dark.gif`: the README loop. It lasts about 18 s and is silent. It
  shows the result, then the run at 30×, then the result again.
- The 60 s film, at 8×: a result card, the two runs side by side, then all ten pairs. It is not kept here:
  `node docs/replay/build.mjs film <dir>` writes `replay-16gb-mac-60s.mp4`.

## What the colours mean

Each bar is one agent's check, on one time axis for both sides:

- grey: waiting for memory (with Robosled only);
- blue: running;
- green: passed;
- red: failed;
- amber: failed only among Vue's six timing tests (below).

A count turns green only once its run has ended, and turns red as soon as a check fails or swap grows. The memory
pressure word is coloured as macOS reported it at that second: normal green, warn amber, critical red.

## Where every number comes from

[`build.mjs`](build.mjs) reads two files of
[robosled/evidence](https://github.com/robosled/evidence/tree/main/1.0/air-16) at a pinned commit, and refuses
them unless their SHA-256 matches:

- `record/sets.jsonl` holds each set's agents (check, arrival, end, exit code, failed or not), its once-a-second
  readings of macOS's memory pressure level and swap used, and its totals (failures, warn and critical time, swap
  growth).
- `record/state/log/runs.jsonl` is Robosled's own run log. Each run's `waited_s` places the grey "waiting for
  memory" part of a bar on the side with Robosled. The script matches each agent to its run by check and start
  time, and stops if the log and the set's record disagree by more than 1.5 s.

It hands what it derived to [`page.html`](page.html), which draws every count, time and size from that. The one
number in the page's own wording is Vue's six timing tests, as `docs/measured.md` names them.
`build.mjs data <dir>` writes what the page is given to `<dir>/numbers.json`. Memory used is not drawn: the run
did not record it, only the pressure level and swap.

## Which pair, and why

Pair 5 is the median by one measure, the claim's own: each pair's mean time from an agent's arrival to its verdict
with Robosled, over the same without it. Ranked, the ten ratios are 0.22, 0.26, 0.29, 0.29, 0.31, **0.34
(pair 5)**, 0.35, 0.39, 0.43 and 0.43. With an even count the median falls between the 5th and the 6th. The script
takes the 6th, the one less favourable to Robosled.

Its other figures are this pair's, not the medians of the ten. Without Robosled:

| | Pair 5 | Median of the ten |
|---|---|---|
| All 16 done | 6:25 (385.9 s) | 6:47 (407.9 s) |
| Failed checks | 3 | 3 |
| Memory pressure at warn or worse | 5:32 (332.6 s) | 5:54 (354.1 s) |
| Swap growth | 4,352 MiB, the third highest | 3,704.5 MiB |

With Robosled, the whole set took 0.47 of the time without it, against a median of 0.46.

## Vue's timing tests

Six of Vue's tests assert wall-clock times and fail under CPU load with or without Robosled; Robosled gates memory,
not CPU. As in `docs/measured.md` they are counted apart and shown, never dropped. A Vue run whose only failures
are among those six is drawn in amber as "failed only Vue's timing tests". In pair 5 that is one run on each
side. Across the ten pairs, counting them, 14 checks failed with Robosled and 37 without.

## Regenerate

Node 20 or later, ffmpeg, and Playwright's `playwright-core` with its Chromium (`PLAYWRIGHT_CORE` and `CHROMIUM`
point at them if they are not installed beside this file):

```sh
node docs/replay/build.mjs data <dir>    # <dir>/numbers.json only
node docs/replay/build.mjs loop          # the two GIFs, here
node docs/replay/build.mjs film <dir>    # the 60 s MP4
node docs/replay/build.mjs stills <dir>  # a few PNG frames of both cuts
```

`EVIDENCE_DIR=<checkout of robosled/evidence>` reads the records from a checkout instead of GitHub.
