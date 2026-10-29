// Per-track benchmark data for the website's chart, from the bench's per-limiter results.
//
//   node tools/bench-tracks.mjs
//
// Reads assets/data/bench.json (written by `python -m mlbench.run --public`, free limiters only)
// and, for exactly those limiters, bench/results/limiters/<name>.json. Writes
// assets/data/bench-tracks.json. Track names are not published: tracks are numbered in the
// bench's order. Commercial limiters are never read, even when their results are on disk.
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SITE = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CACHE = resolve(SITE, "..", "bench", "results", "limiters");
const summary = JSON.parse(readFileSync(join(SITE, "assets", "data", "bench.json"), "utf8"));
// The bench's own constant (bench/mlbench/run.py).
const TP_TOLERANCE_DB = 0.02;

const results = Object.fromEntries(
  summary.limiters.map((name) => [name, JSON.parse(readFileSync(join(CACHE, `${name}.json`), "utf8"))]),
);
const versions = new Set(Object.values(results).map((r) => r.key.bench));
if (versions.size !== 1 || !versions.has(summary.bench_version)) {
  throw new Error(`bench version mismatch: summary ${summary.bench_version}, results ${[...versions]}`);
}

const first = results[summary.ours].results.program;
const music = [...new Set(Object.keys(first).map((k) => k.slice(0, k.lastIndexOf("@"))))].filter((k) => k !== "synthetic");
if (music.length !== summary.tracks) throw new Error(`expected ${summary.tracks} tracks, found ${music.length}`);

const round = (v, d = 2) => (typeof v === "number" ? Number(v.toFixed(d)) : v);
const targets = {};
for (const target of summary.targets_lufs) {
  const byLimiter = {};
  for (const name of summary.limiters) {
    const program = results[name].results.program;
    byLimiter[name] = music.map((track) => {
      const r = program[`${track}@${target}`];
      if (!r) throw new Error(`${name}: no result for ${track} at ${target} LUFS`);
      return {
        reached: r.reached,
        tp_over_db: round(r.true_peak_over_nominal, 3),
        drive_db: round(r.drive, 2),
      };
    });
  }
  targets[String(target)] = byLimiter;
}

const row = (section, metric) => summary.rows.find((r) => r.section.startsWith(section) && r.metric.startsWith(metric));
const out = {
  source: `bench/results/limiters, bench version ${summary.bench_version}, free limiters only`,
  ceiling_db: summary.ceiling_db,
  tp_tolerance_db: TP_TOLERANCE_DB,
  limiters: summary.limiters,
  ours: summary.ours,
  tracks: music.length,
  targets_lufs: summary.targets_lufs,
  targets,
  latency_ms: row("Performance", "reported latency")?.values,
  realtime_factor: row("Performance", "real-time factor")?.values,
};
writeFileSync(join(SITE, "assets", "data", "bench-tracks.json"), `${JSON.stringify(out)}\n`);
console.log(`bench-tracks.json: ${summary.limiters.length} limiters x ${music.length} tracks x ${summary.targets_lufs.length} targets`);
