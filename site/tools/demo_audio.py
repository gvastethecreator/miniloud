"""Demo audio for the website: excerpts of GVASTE tracks, before and after MINILOUD.

For each track in TRACKS: cut the excerpt from the catalog MP3 (decoded to 48 kHz FLAC, short
fades), run `miniloud-cli process --drive <dB>` on it (9, 10 and 12 dB) (Balanced preset, ceiling -1 dBTP),
encode both versions for the web (MP3, same settings) and measure, per frame, what the plugin
window shows: input and output peaks, gain reduction, true peak and loudness. Also records the
CLI's own output for the terminal on the page.

Writes, under site/assets/demo/:
  <slug>-original.mp3, <slug>-miniloud.mp3   the two versions
  <slug>.json                                 per-frame meters (tenths of dB, FPS frames per second)
  demo.json                                   the track list with the CLI's measurements
  cli.json                                    commands and their real output (plain and ANSI)

Run with the bench environment (numpy, scipy, soundfile, pyloudnorm) and ffmpeg on PATH:
  bench\\.venv\\Scripts\\python.exe site\\tools\\demo_audio.py
Set MINILOUD_DEMO_CATALOG to the folder with the source tracks (see CATALOG below); the CLI is the
bundled build in target/bundled/.
"""
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import numpy as np
import pyloudnorm as pyln
import soundfile as sf
from scipy import signal as sps

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "site" / "assets" / "demo"
WORK = Path(os.environ.get("MINILOUD_DEMO_WORK", Path(os.environ.get("TEMP", ".")) / "miniloud-demo"))
CATALOG = Path(os.environ.get("MINILOUD_DEMO_CATALOG", "catalog"))
CLI = ROOT / "target" / "bundled" / "miniloud-cli.exe"

CEILING = -1.0
SR = 48000
FPS = 48
EXCERPT_S = 24.0
FADE_IN_S = 0.01
FADE_OUT_S = 0.6
MP3_BITRATE = "160k"
# The catalog masters are already loud; the excerpts are turned down first, so the original plays
# with more headroom and MINILOUD gets that same quieter file.
ORIGINAL_GAIN_DB = -4.0

# (slug, title, catalog file, excerpt start in seconds or None for the loudest stretch, drive dB)
TRACKS = [
    ("memphis-black", "Memphis Black", "Memphis Black_04fd9d52.mp3", None, 9),
    ("night-drive", "Night Drive", "Night Drive_9b4bb0b0.mp3", None, 10),
    ("koto-accent", "Koto Accent", "Koto Accent_63cec5d8.mp3", None, 12),
]


def decode(path, start=0.0, length=None):
    cmd = ["ffmpeg", "-v", "error", "-ss", f"{start:.3f}", "-i", str(path)]
    if length:
        cmd += ["-t", f"{length:.3f}"]
    cmd += ["-ac", "2", "-ar", str(SR), "-f", "f32le", "-"]
    raw = subprocess.run(cmd, capture_output=True, check=True).stdout
    return np.frombuffer(raw, np.float32).reshape(-1, 2).astype(np.float64)


def loudest_start(x):
    """Start of the loudest EXCERPT_S stretch (K-weighted, 100 ms steps), snapped to a strong onset."""
    meter = pyln.Meter(SR)
    k = x.copy()
    for f in meter._filters.values():
        k = f.apply_filter(k.T).T  # along time, per channel
    hop = SR // 10
    energy = (k[: len(k) // hop * hop] ** 2).mean(1).reshape(-1, hop).mean(1)
    win = int(EXCERPT_S * 10)
    sums = np.convolve(energy, np.ones(win), "valid")
    # Leave the intro and the last seconds out: the excerpt should be the body of the track.
    lo, hi = 50, max(51, len(sums) - 30)
    best = lo + int(np.argmax(sums[lo:hi]))
    start = best / 10
    # Snap to the strongest onset within 0.6 s, so the excerpt starts on a hit.
    mono = x.mean(1)
    a, b = int((start - 0.6) * SR), int((start + 0.6) * SR)
    env = np.abs(sps.hilbert(mono[a:b]))
    env = sps.oaconvolve(env, np.ones(240) / 240, "same")
    flux = np.maximum(np.diff(env), 0)
    return (a + int(np.argmax(flux)) - int(0.02 * SR)) / SR


def fade(x):
    n_in, n_out = int(FADE_IN_S * SR), int(FADE_OUT_S * SR)
    x = x.copy()
    x[:n_in] *= np.linspace(0, 1, n_in)[:, None]
    x[-n_out:] *= (np.cos(np.linspace(0, np.pi, n_out)) * 0.5 + 0.5)[:, None]
    return x


def cli(args):
    """Runs the CLI in WORK with colors on; returns (plain, ansi) output."""
    env = {k: v for k, v in os.environ.items() if k != "NO_COLOR"}
    out = subprocess.run([str(CLI), *args, "--color", "always"], cwd=WORK, capture_output=True, text=True, encoding="utf-8", env=env)
    ansi = (out.stdout + out.stderr).rstrip()
    return re.sub(r"\x1b\[[0-9;]*m", "", ansi), ansi


def db(v, floor=-120.0):
    return np.maximum(20 * np.log10(np.maximum(v, 1e-12)), floor)


def true_peak_frames(y, hop):
    """Per-frame true peak (4x oversampled), both channels."""
    up = sps.resample_poly(y, 4, 1, axis=0)
    frames = len(y) // hop
    return np.abs(up[: frames * hop * 4]).max(1).reshape(frames, hop * 4).max(1)


def loudness_frames(x, hop):
    """Momentary (400 ms), short-term (3 s) and running integrated loudness at each frame end."""
    meter = pyln.Meter(SR)
    k = x.copy()
    for f in meter._filters.values():
        k = f.apply_filter(k.T).T  # along time, per channel
    power = (k ** 2).sum(1)  # channel weights are 1 for L and R
    csum = np.concatenate([[0.0], np.cumsum(power)])
    frames = len(x) // hop
    ends = (np.arange(frames) + 1) * hop

    def window(n):
        starts = np.maximum(ends - n, 0)
        return -0.691 + 10 * np.log10(np.maximum((csum[ends] - csum[starts]) / n, 1e-12))

    mom, st = window(int(0.4 * SR)), window(3 * SR)
    # Integrated: 400 ms blocks every 100 ms, absolute gate -70 LUFS, relative gate -10 LU.
    block, step = int(0.4 * SR), SR // 10
    starts = np.arange(0, len(x) - block + 1, step)
    blocks = -0.691 + 10 * np.log10(np.maximum((csum[starts + block] - csum[starts]) / block, 1e-12))
    integ = np.full(frames, -70.0)
    for i, end in enumerate(ends):
        z = blocks[starts + block <= end]
        z = z[z > -70]
        if len(z) == 0:
            continue
        rel = 10 * np.log10(np.mean(10 ** (z / 10))) - 10
        z = z[z > rel]
        integ[i] = 10 * np.log10(np.mean(10 ** (z / 10)))
    return mom, st, integ


def gain_reduction(x, y, drive_db, hop):
    """Largest gain reduction per frame (dB). MINILOUD applies a gain per channel and the CLI
    output is aligned with its input, so output / driven input is that gain, exactly, wherever
    the driven input is not near a zero crossing; the ceiling's output gain is not reduction."""
    xd = x * 10 ** (drive_db / 20)
    usable = np.abs(xd) > 0.02
    ratio = np.where(usable, y / np.where(usable, xd, 1.0), 1.0)
    gr = np.clip(-20 * np.log10(np.clip(ratio, 1e-4, None)) + CEILING, 0, None) * usable
    gr = gr.max(1)
    frames = len(gr) // hop
    return gr[: frames * hop].reshape(frames, hop).max(1)


def lag_of(x, y):
    """Samples by which y trails x (should be 0: the CLI compensates the look-ahead)."""
    a, b = x[: SR * 4].mean(1), y[: SR * 4].mean(1)
    c = sps.correlate(b, a, mode="full", method="fft")
    return int(np.argmax(c)) - (len(a) - 1)


def tenths(v):
    return [int(round(float(t) * 10)) for t in v]


def main():
    if WORK.exists():
        shutil.rmtree(WORK)
    (WORK / "demo").mkdir(parents=True)
    OUT.mkdir(parents=True, exist_ok=True)
    for old in OUT.glob("*"):
        if old.name != "batch.json":  # written by tools/batch-mock.mjs
            old.unlink()

    starts = {}
    for slug, title, name, start, _ in TRACKS:
        src = CATALOG / name
        if start is None:
            start = loudest_start(decode(src))
        starts[slug] = round(start, 3)
        x = fade(decode(src, start, EXCERPT_S)) * 10 ** (ORIGINAL_GAIN_DB / 20)
        sf.write(WORK / "demo" / f"{slug}.flac", x.astype(np.float32), SR, subtype="PCM_24")
        print(f"{slug}: excerpt at {start:.2f} s", flush=True)

    transcript = []
    runs = [["analyze", "demo"]]
    runs += [["process", f"demo\\{slug}.flac", "--drive", f"{drive:g}", "--out", "loud"] for slug, _, _, _, drive in TRACKS]
    runs += [["analyze", "loud"]]
    for args in runs:
        plain, ansi = cli(args)
        transcript.append({"command": "miniloud-cli " + " ".join(args), "output": plain, "ansi": ansi})
        print(plain, flush=True)

    measured = {}
    for kind, folder in (("before", "demo"), ("after", "loud")):
        out = subprocess.run([str(CLI), "analyze", folder, "--json"], cwd=WORK, capture_output=True, text=True, check=True).stdout
        for line in out.splitlines():
            row = json.loads(line)
            measured.setdefault(Path(row["input"]).stem, {})[kind] = row
    shutil.rmtree(WORK / "loud-json", ignore_errors=True)
    for slug, _, _, _, drive in TRACKS:
        out = subprocess.run([str(CLI), "process", f"demo\\{slug}.flac", "--drive", f"{drive:g}", "--out", "loud-json", "--json"], cwd=WORK, capture_output=True, text=True).stdout
        for line in out.splitlines():
            row = json.loads(line)
            measured[Path(row["input"]).stem]["process"] = row

    tracks = []
    for slug, title, name, _, _ in TRACKS:
        x, sr = sf.read(WORK / "demo" / f"{slug}.flac", dtype="float64")
        y, sr2 = sf.read(WORK / "loud" / f"{slug}.flac", dtype="float64")
        assert sr == sr2 == SR and x.shape == y.shape, (slug, x.shape, y.shape)
        lag = lag_of(x, y)
        assert lag == 0, f"{slug}: output trails input by {lag} samples"
        m = measured[slug]
        drive = m["process"]["drive_db"]
        hop = SR // FPS
        frames = len(x) // hop

        def peaks(z, ch):
            return db(np.abs(z[: frames * hop, ch]).reshape(frames, hop).max(1))

        mom_on, st_on, int_on = loudness_frames(y, hop)
        mom_off, st_off, int_off = loudness_frames(x, hop)
        data = {
            "fps": FPS,
            "frames": frames,
            "in": [tenths(peaks(x, 0)), tenths(peaks(x, 1))],
            "out": [tenths(peaks(y, 0)), tenths(peaks(y, 1))],
            "gr": tenths(gain_reduction(x, y, drive, hop)),
            "tp": {"on": tenths(db(true_peak_frames(y, hop))), "off": tenths(db(true_peak_frames(x, hop)))},
            "mom": {"on": tenths(np.maximum(mom_on, -70)), "off": tenths(np.maximum(mom_off, -70))},
            "st": {"on": tenths(np.maximum(st_on, -70)), "off": tenths(np.maximum(st_off, -70))},
            "int": {"on": tenths(int_on), "off": tenths(int_off)},
        }
        (OUT / f"{slug}.json").write_text(json.dumps(data, separators=(",", ":")), encoding="utf-8")

        for kind, path in (("original", WORK / "demo" / f"{slug}.flac"), ("miniloud", WORK / "loud" / f"{slug}.flac")):
            subprocess.run(["ffmpeg", "-v", "error", "-y", "-i", str(path), "-map_metadata", "-1", "-c:a", "libmp3lame", "-b:a", MP3_BITRATE,
                            "-metadata", f"title={title} ({'original' if kind == 'original' else 'MINILOUD'})", "-metadata", "artist=GVASTE",
                            str(OUT / f"{slug}-{kind}.mp3")], check=True)

        before, after = m["before"], m["after"]
        gr = np.array(data["gr"]) / 10
        tracks.append({
            "slug": slug,
            "title": title,
            "artist": "GVASTE",
            "source": f"{name}, {starts[slug]:.1f} s to {starts[slug] + EXCERPT_S:.1f} s",
            "duration_s": round(len(x) / SR, 3),
            "original": f"assets/demo/{slug}-original.mp3",
            "miniloud": f"assets/demo/{slug}-miniloud.mp3",
            "meters": f"assets/demo/{slug}.json",
            "drive_db": drive,
            "before": {"lufs": before["integrated_lufs"], "true_peak_dbtp": before["true_peak_dbtp"], "plr_lu": before["plr_lu"]},
            "after": {"lufs": after["integrated_lufs"], "true_peak_dbtp": after["true_peak_dbtp"], "plr_lu": after["plr_lu"]},
            "reduction_db": {"max": round(float(gr.max()), 1), "median_while_limiting": round(float(np.median(gr[gr > 0.05])) if (gr > 0.05).any() else 0.0, 1)},
        })
        print(slug, tracks[-1]["before"], tracks[-1]["after"], "drive", drive, tracks[-1]["reduction_db"], flush=True)

    meta = {
        "drives_db": {slug: drive for slug, _, _, _, drive in TRACKS},
        "ceiling_dbtp": CEILING,
        "preset": "Balanced",
        "encoding": f"MP3 {MP3_BITRATE}bps, both versions",
        "original_gain_db": ORIGINAL_GAIN_DB,
        "tracks": tracks,
    }
    (OUT / "demo.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
    (OUT / "cli.json").write_text(json.dumps({"steps": transcript}, indent=1), encoding="utf-8")
    total = sum(p.stat().st_size for p in OUT.glob("*.mp3"))
    print(f"audio {total / 1e6:.2f} MB in {OUT}")


if __name__ == "__main__":
    sys.exit(main())
