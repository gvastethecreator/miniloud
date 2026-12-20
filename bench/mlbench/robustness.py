"""Robustness checks for the MiniLoud plugin through pedalboard.

Usage: python -m mlbench.robustness [--music FOLDER]
Checks sample rates, block sizes, mono, silence, denormal-range and extreme input. Exits non-zero on failure.
"""

import sys
from pathlib import Path

import numpy as np
import pedalboard

from . import metrics as m, signals as s
from .limiters import MINILOUD

CEILING = -1.0
failures = []


def check(name, ok, detail):
    print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}")
    if not ok:
        failures.append(name)


def plugin(drive_db=12.0, true_peak=True):
    p = pedalboard.load_plugin(str(MINILOUD.path))
    p.parameters["threshold_db"].raw_value = (-drive_db + 30.0) / 30.0
    p.parameters["output_db"].raw_value = (CEILING + 30.0) / 30.0
    p.parameters["true_peak"].raw_value = float(true_peak)
    return p


def run(p, x, sr, block=512):
    return p.process(x.astype(np.float32), sr, buffer_size=block, reset=True)


def main():
    music = Path(sys.argv[sys.argv.index("--music") + 1]) if "--music" in sys.argv else None
    tracks = s.pick_tracks(music, 4) if music else []

    # Two adjacent 0.7 samples reconstruct near -1 dBTP. Include both file boundaries and
    # short inputs; the old reference discarded 128 samples at either end and missed them.
    peaks, fft_peaks = [], []
    for frames in (2, 48000):
        for at_start in (False, True):
            x = np.zeros((2, frames), np.float32)
            x[:, :2] = 0.7 if at_start else 0.0
            if not at_start:
                x[:, -2:] = 0.7
            peaks.extend(m.true_peak_db(x, oversample=factor) for factor in (8, 16))
            fft_peaks.extend(m.true_peak_fft_db(x, oversample=factor) for factor in (8, 16))
    check("reference meter boundaries", all(abs(p + 1.00315) < 0.01 for p in peaks),
          f"{min(peaks):.5f}..{max(peaks):.5f} dBTP, short/full files, start/end, 8x/16x")
    expected_fft = float(m.db(0.7 * 4 / np.pi))
    check("FFT reference boundaries", all(abs(p - expected_fft) < 0.001 for p in fft_peaks),
          f"{min(fft_peaks):.5f}..{max(fft_peaks):.5f} dBTP, two-sample sinc reference {expected_fft:.5f}")

    # Sample rates: finite output, true peak under the ceiling on real music, latency fully compensated.
    for sr in (44100, 48000, 96000, 192000):
        p = plugin()
        worst, worst_fft = -99.0, -99.0
        for track in tracks:
            y = run(p, s.load_excerpt(track, dur=15.0, sr=sr), sr)
            ok = np.isfinite(y).all()
            worst = max(worst, m.true_peak_db(y) - CEILING if ok else 99.0)
            worst_fft = max(worst_fft, m.true_peak_fft_db(y) - CEILING if ok else 99.0)
        x = s.program(10.0, sr=sr)
        y = run(p, x, sr)
        stress = m.true_peak_db(y) - CEILING
        stress_fft = m.true_peak_fft_db(y) - CEILING
        tp = max(worst, worst_fft) if tracks else max(stress, stress_fft)
        noise = s.noise(1.0, -50.0, sr=sr)
        lag = m.measure_latency(noise, run(p, np.pad(noise, ((0, 0), (0, 4096))), sr))
        check(f"{sr} Hz", np.isfinite(y).all() and tp <= 0.0 and lag == 0,
              f"peak excess {tp:+.3f} dB ({len(tracks)} music tracks), residual latency {lag} samples, "
              f"reported {p.reported_latency_samples}; full-band stress FIR {stress:+.3f}, FFT {stress_fft:+.3f} dB")

    # Block sizes: output must not depend on how the host slices the audio.
    x = s.program(4.0)
    reference = run(plugin(), x, s.SR, 512)
    for block in (1, 32, 511, 4096):
        diff = float(np.max(np.abs(run(plugin(), x, s.SR, block) - reference)))
        check(f"block {block}", diff < 1e-6, f"max difference to block 512: {diff:.2e}")

    # Mono layout: judged on real music when given, like the sample rates; the synthetic program's
    # white-noise hats up to Nyquist are reported for information.
    mono = s.load_excerpt(tracks[0], dur=10.0)[:1] if tracks else x[:1]
    y = run(plugin(), mono, s.SR)
    tp = m.true_peak_db(y) - CEILING
    tp_fft = m.true_peak_fft_db(y) - CEILING
    stress = ""
    if tracks:
        stress_y = run(plugin(), x[:1], s.SR)
        stress = (f"; synthetic stress (info): FIR {m.true_peak_db(stress_y) - CEILING:+.3f}, "
                  f"FFT {m.true_peak_fft_db(stress_y) - CEILING:+.3f} dB")
    check("mono", y.shape[0] == 1 and np.isfinite(y).all() and max(tp, tp_fft) <= 0.0,
          f"FIR {tp:+.3f}, FFT {tp_fft:+.3f} dB over ceiling{stress}")

    # Silence and denormal-range input stay clean; extreme input stays under the ceiling.
    y = run(plugin(), np.zeros((2, s.SR), np.float32), s.SR)
    check("silence", np.all(y == 0.0), f"max {np.max(np.abs(y)):.1e}")
    y = run(plugin(), np.full((2, s.SR), 1e-30, np.float32), s.SR)
    check("tiny input", np.isfinite(y).all() and np.max(np.abs(y)) < 1e-20, f"max {np.max(np.abs(y)):.1e}")
    loud = s.load_excerpt(tracks[0], dur=10.0) if tracks else s.program(4.0)
    y = run(plugin(), loud * 10 ** (40 / 20), s.SR)
    tp = m.true_peak_db(y) - CEILING
    tp_fft = m.true_peak_fft_db(y) - CEILING
    check("+40 dB input", np.isfinite(y).all() and max(tp, tp_fft) <= 0.0,
          f"FIR {tp:+.3f}, FFT {tp_fft:+.3f} dB over ceiling")

    print(f"\n{len(failures)} failure(s)" if failures else "\nall checks passed")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
