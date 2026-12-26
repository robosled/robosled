// Builds the replay of the measured 16-agent run on a 16 GiB Mac from its public records, and nothing else.
//
//   node docs/replay/build.mjs data OUTDIR          OUTDIR/numbers.json, what the drawing is given (no browser, no ffmpeg)
//   node docs/replay/build.mjs loop [OUTDIR]        the README loop, light and dark GIFs (default: docs/replay)
//   node docs/replay/build.mjs film OUTDIR          the 60 s MP4
//   node docs/replay/build.mjs stills OUTDIR        a few PNG frames of both cuts
//
// Rendering needs playwright-core (PLAYWRIGHT_CORE: its path, if not installed beside this file; CHROMIUM: a
// Chromium binary, if Playwright's own is not installed) and ffmpeg on the PATH.
//
// Inputs: robosled/evidence at the commit below, 1.0/air-16/record/sets.jsonl (each set's agents and its
// once-a-second samples) and 1.0/air-16/record/state/log/runs.jsonl (Robosled's own run log: each run's
// wait). Both are fetched and checked against their SHA-256, or read from EVIDENCE_DIR (a checkout of
// robosled/evidence at that commit). Every number drawn comes from them; see README.md beside this file.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const EVIDENCE = '8a50ec460d66a94d2c61936acdf8d7d9f3ad6df9';
const INPUTS = {
  sets: ['1.0/air-16/record/sets.jsonl', '6c0a5b6821d26ecee23eafc9ea3981f952c02ec07fe813a02a2525db32a0c4f0'],
  runs: ['1.0/air-16/record/state/log/runs.jsonl', '29dc20154b6c388f15e035b9e407c9dcec2f38d8d42bdb8873281df47e606be9'],
};

async function input(name) {
  const [path, sha] = INPUTS[name];
  const text = process.env.EVIDENCE_DIR
    ? readFileSync(join(process.env.EVIDENCE_DIR, path), 'utf8')
    : await (await fetch(`https://raw.githubusercontent.com/robosled/evidence/${EVIDENCE}/${path}`)).text();
  const got = createHash('sha256').update(text).digest('hex');
  if (got !== sha) throw new Error(`${path}: sha256 ${got}, expected ${sha}`);
  return text.trim().split('\n').map(l => JSON.parse(l));
}

const median = xs => { const s = [...xs].sort((a, b) => a - b), n = s.length; return n % 2 ? s[(n - 1) / 2] : (s[n / 2 - 1] + s[n / 2]) / 2; };

async function numbers() {
  const sets = await input('sets'), runs = await input('runs');
  const pairs = {};
  for (const s of sets) (pairs[s.tag] ??= {})[s.arm] = s; // F: no Robosled, K: Robosled
  const tags = Object.keys(pairs).sort((a, b) => +a.split('-')[1] - +b.split('-')[1]);
  if (tags.length !== 10 || tags.some(t => !pairs[t].F || !pairs[t].K)) throw new Error('expected ten complete pairs');

  // The median pair: the pairs ranked by the claim's own measure, K's mean time from arrival to verdict over
  // F's. With ten pairs the median falls between the 5th and 6th; the 6th is taken, the one less favourable
  // to Robosled.
  const ratio = t => pairs[t].K.mean_verdict_s / pairs[t].F.mean_verdict_s;
  const ranked = [...tags].sort((a, b) => ratio(a) - ratio(b));
  const tag = ranked[5], { F, K } = pairs[tag];

  // Each Robosled run's wait, from Robosled's own log: the run of the same check that started nearest the
  // agent's arrival on the set's clock.
  const waits = K.agents.map(a => {
    const c = runs.filter(r => r.label === `check:${a.check}`)
      .map(r => ({ r, d: r.time_ns / 1e9 - K.started - a.arrival_s })).filter(x => x.d > -1 && x.d < 2);
    if (c.length !== 1) throw new Error(`${a.check} at ${a.arrival_s}: ${c.length} runs in the log`);
    const { r } = c[0];
    if (Math.abs(r.waited_s + r.ran_s - a.verdict_s) > 1.5) throw new Error(`${a.check}: log and record disagree`);
    return r.waited_s;
  });
  const fate = a => a.failed ? 'failed' : a.failed_any ? 'timing' : 'passed'; // timing: only Vue's six wall-clock tests
  const arm = (s, w) => ({
    agents: s.agents.map((a, i) => ({ check: a.check, arrival: a.arrival_s, start: a.arrival_s + (w ? w[i] : 0), end: a.end_s, rc: a.rc, fate: fate(a) })),
    samples: s.samples.map(x => [x.t, x.level, x.swap_mib, x.queue]),
    makespan: s.makespan_s, failed: s.failures, failed_any: s.failures_any, swap_start: s.swap_start_mib, swap_max: s.swap_max_mib,
    swap_growth: s.swap_growth_mib, warn_s: s.warn_s, critical_s: s.critical_s, queue_peak: s.queue_peak, mean_verdict: s.mean_verdict_s,
  });
  const all = arm => tags.map(t => pairs[t][arm]);
  const sum = (arm, k) => all(arm).reduce((n, s) => n + s[k], 0);
  return {
    source: { repo: 'robosled/evidence', commit: EVIDENCE, path: '1.0/air-16', inputs: Object.fromEntries(Object.entries(INPUTS).map(([k, v]) => [k, { path: v[0], sha256: v[1] }])) },
    machine: '16 GiB Mac', robosled: '1.0.0', agents: F.agents.length, stagger_s: F.stagger_s, limit_s: F.limit_s,
    median_rule: 'pairs ranked by mean time to verdict with Robosled over without; the 6th of 10, the one less favourable to Robosled of the two middle ones',
    ranking: ranked.map(t => ({ pair: t, ratio: +ratio(t).toFixed(4) })),
    pair: tag, F: arm(F), K: arm(K, waits),
    ten: {
      checks: tags.length * F.agents.length, // per arm
      failed_F: sum('F', 'failures'), failed_K: sum('K', 'failures'),
      failed_any_F: sum('F', 'failures_any'), failed_any_K: sum('K', 'failures_any'),
      swap_growth_F: [Math.min(...all('F').map(s => s.swap_growth_mib)), Math.max(...all('F').map(s => s.swap_growth_mib))],
      swap_growth_K_max: Math.max(...all('K').map(s => s.swap_growth_mib)),
      warn_K_max_s: Math.max(...all('K').map(s => s.warn_s)), critical_F_sets: all('F').filter(s => s.critical_s > 0).length,
      ratio_median: median(tags.map(ratio)), makespan_ratio_median: median(tags.map(t => pairs[t].K.makespan_s / pairs[t].F.makespan_s)),
      failed_F_median: median(all('F').map(s => s.failures)),
    },
  };
}

// Draws one cut at the given times (default: every frame at fps) into numbered PNGs.
async function render(cut, theme, data, out, fps, times) {
  const { chromium } = createRequire(import.meta.url)(process.env.PLAYWRIGHT_CORE ?? 'playwright-core');
  const browser = await chromium.launch({ headless: true, executablePath: process.env.CHROMIUM || undefined });
  const page = await browser.newPage({ deviceScaleFactor: 1 });
  await page.goto('file://' + join(HERE, 'page.html'));
  const size = await page.evaluate(([d, c, th]) => setup(d, c, th), [data, cut, theme]);
  await page.setViewportSize(size.viewport);
  times ??= Array.from({ length: Math.round(size.duration * fps) }, (_, i) => i / fps);
  rmSync(out, { recursive: true, force: true }); mkdirSync(out, { recursive: true });
  for (const [i, t] of times.entries()) {
    await page.evaluate(t => draw(t), t);
    await page.screenshot({ path: join(out, `f${String(i).padStart(5, '0')}.png`), clip: { x: 0, y: 0, ...size.viewport } });
  }
  await browser.close();
  return size;
}

const [cmd, dest] = process.argv.slice(2);
const data = await numbers();
const ff = (...a) => execFileSync('ffmpeg', ['-loglevel', 'error', '-y', ...a], { stdio: 'inherit' });
if (cmd === 'loop') {
  const outdir = resolve(dest ?? HERE);
  for (const theme of ['light', 'dark']) {
    const tmp = join(outdir, `.frames-${theme}`);
    await render('loop', theme, data, tmp, 15);
    ff('-framerate', '15', '-i', join(tmp, 'f%05d.png'), '-vf',
      'split[a][b];[a]palettegen=max_colors=48:stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle',
      '-loop', '0', join(outdir, `replay-16gb-mac-${theme}.gif`));
    rmSync(tmp, { recursive: true, force: true });
  }
} else if (cmd === 'film') {
  if (!dest) throw new Error('film needs an output directory');
  const outdir = resolve(dest), tmp = join(outdir, '.frames-film');
  await render('film', 'light', data, tmp, 30);
  ff('-framerate', '30', '-i', join(tmp, 'f%05d.png'), '-c:v', 'libx264', '-preset', 'slow', '-crf', '18', '-pix_fmt', 'yuv420p',
    '-movflags', '+faststart', join(outdir, 'replay-16gb-mac-60s.mp4'));
  rmSync(tmp, { recursive: true, force: true });
} else if (cmd === 'stills') {
  if (!dest) throw new Error('stills needs an output directory');
  const outdir = resolve(dest), films = [2, 20, 33, 52, 57], loops = [1.5, 7, 11, 18];
  await render('film', 'light', data, join(outdir, 'film'), 1, films);
  for (const theme of ['light', 'dark']) await render('loop', theme, data, join(outdir, `loop-${theme}`), 1, loops);
} else if (cmd === 'data') {
  if (!dest) throw new Error('data needs an output directory');
  mkdirSync(resolve(dest), { recursive: true });
  writeFileSync(join(resolve(dest), 'numbers.json'), JSON.stringify(data, null, 1) + '\n');
} else throw new Error(`unknown command ${cmd}`);
console.log(`pair ${data.pair}: ratio ${data.ranking.find(r => r.pair === data.pair).ratio} (median ${data.ten.ratio_median.toFixed(4)}); ` +
  `F ${data.F.makespan} s, ${data.F.failed} failed; K ${data.K.makespan} s, ${data.K.failed} failed`);
