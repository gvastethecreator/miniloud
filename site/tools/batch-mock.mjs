// Numbers for the "Process files" window in the Formats section: one track per title of the
// demo catalog, processed by the real CLI at +9 dB drive (Balanced, -1 dBTP), so every
// "before -> after" in the mock is measured. Each file's waveform overview (min/max per column,
// as the app draws it) and length are read from the same file with FFmpeg. Nothing else is kept.
//
//   node tools/batch-mock.mjs
//
// Reads the folder named by MINILOUD_DEMO_CATALOG (read only) and target\bundled\miniloud-cli.exe; writes
// assets/demo/batch.json. The processed files go to a temporary folder and are deleted.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SITE = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CLI = resolve(SITE, "..", "target", "bundled", "miniloud-cli.exe");
const CATALOG = process.env.MINILOUD_DEMO_CATALOG ?? "catalog";
const DRIVE = 9;
// Waveform columns per file and the decode rate for them (peaks only, so a low rate is enough).
const COLUMNS = 160;
const WAVE_RATE = 11025;

const firstOfEach = new Map();
for (const name of readdirSync(CATALOG).sort()) {
  const title = name.replace(/_[0-9a-f]{8}\.mp3$/i, "");
  // "Shakaguschis" reads like a typo of "Shakaguschi" next to it; skip it.
  if (/^[A-Za-z]/.test(title) && !["Untitled", "Shakaguschis"].includes(title) && !firstOfEach.has(title)) firstOfEach.set(title, name);
}
const files = [...firstOfEach.values()].slice(0, 12).map((n) => join(CATALOG, n));

/** Min and max of both channels per column, scaled to -100..100 of the file's largest peak. */
function waveform(file) {
  const raw = execFileSync("ffmpeg", ["-v", "error", "-i", file, "-ac", "2", "-ar", String(WAVE_RATE), "-f", "f32le", "-"], { maxBuffer: 1 << 28 });
  const samples = new Float32Array(raw.buffer, raw.byteOffset, raw.length / 4);
  const frames = samples.length / 2;
  const peaks = [];
  let top = 1e-9;
  for (let c = 0; c < COLUMNS; c++) {
    let lo = 0;
    let hi = 0;
    for (let i = Math.floor((c * frames) / COLUMNS) * 2; i < Math.floor(((c + 1) * frames) / COLUMNS) * 2; i++) {
      lo = Math.min(lo, samples[i]);
      hi = Math.max(hi, samples[i]);
    }
    peaks.push([lo, hi]);
    top = Math.max(top, -lo, hi);
  }
  return { seconds: Math.round(frames / WAVE_RATE), wave: peaks.map(([lo, hi]) => [Math.round((100 * lo) / top), Math.round((100 * hi) / top)]) };
}

const out = mkdtempSync(join(tmpdir(), "ml-batch-"));
try {
  const json = execFileSync(CLI, ["process", ...files, "--drive", String(DRIVE), "--out", out, "--json"], { encoding: "utf8" });
  const rows = json.trim().split("\n").map((l) => JSON.parse(l));
  const byInput = new Map(rows.map((r) => [basename(r.input), r]));
  const list = files.map((f) => {
    const r = byInput.get(basename(f));
    return {
      name: `${basename(f).replace(/_[0-9a-f]{8}\.mp3$/i, "")}.mp3`,
      status: r.status,
      before: r.loudness_before_lufs,
      after: r.loudness_after_lufs,
      ...waveform(f),
    };
  });
  const data = { folder: "D:\\Music\\January 2026", drive_db: DRIVE, ceiling_dbtp: -1, format: "FLAC", files: list };
  writeFileSync(join(SITE, "assets", "demo", "batch.json"), `${JSON.stringify(data)}\n`);
  console.log(list.map((f) => `${f.name}  ${f.status}  ${f.before} -> ${f.after}  ${f.seconds}s`).join("\n"));
} finally {
  rmSync(out, { recursive: true, force: true });
}
