"""Deterministic stereo test signals. All arrays are float32, shape (2, n)."""

from pathlib import Path

import numpy as np
from scipy import signal as sps

SR = 48000


def db2lin(db):
    return 10.0 ** (np.asarray(db) / 20.0)


def _stereo(x):
    return np.vstack([x, x]).astype(np.float32)


def sine(freq, dur, amp_db, sr=SR, phase=0.0):
    t = np.arange(int(dur * sr)) / sr
    return _stereo(db2lin(amp_db) * np.sin(2 * np.pi * freq * t + phase))


def smpte(dur, amp_db, sr=SR):
    """60 Hz + 7 kHz at 4:1 amplitude ratio; amp_db is the combined peak."""
    t = np.arange(int(dur * sr)) / sr
    x = 0.8 * np.sin(2 * np.pi * 60 * t) + 0.2 * np.sin(2 * np.pi * 7000 * t)
    return _stereo(db2lin(amp_db) * x)


def multitone_bins(n_fft=65536, count=31, sr=SR):
    """Log-spaced tone bins between 30 Hz and 16 kHz, each at least 8 bins apart."""
    df = sr / n_fft
    bins = []
    for f in np.geomspace(30, 16000, count):
        b = int(round(f / df))
        if not bins or b - bins[-1] >= 8:
            bins.append(b)
    return np.array(bins)


def multitone(dur, amp_db, n_fft=65536, sr=SR, seed=1):
    """Periodic multitone (period n_fft), normalized so the sample peak is amp_db."""
    rng = np.random.default_rng(seed)
    bins = multitone_bins(n_fft, sr=sr)
    t = np.arange(int(dur * sr))
    x = np.zeros(len(t))
    for b in bins:
        x += np.sin(2 * np.pi * b * t / n_fft + rng.uniform(0, 2 * np.pi))
    x /= np.max(np.abs(x[:n_fft]))
    return _stereo(db2lin(amp_db) * x)


def isp_sine(dur, amp_db, sr=SR):
    """fs/4 sine at 45 degrees: samples sit 3.01 dB below the true peak."""
    return sine(sr / 4, dur, amp_db, sr, phase=np.pi / 4)


def burst(freq, pre, burst_len, post, low_db, high_db, sr=SR):
    """Sine whose amplitude steps low -> high -> low. Returns (signal, envelope, burst end index)."""
    n0, n1, n2 = int(pre * sr), int(burst_len * sr), int(post * sr)
    env = np.concatenate([np.full(n0, db2lin(low_db)), np.full(n1, db2lin(high_db)), np.full(n2, db2lin(low_db))])
    t = np.arange(len(env)) / sr
    return _stereo(env * np.sin(2 * np.pi * freq * t)), env, n0 + n1


def noise(dur, amp_db, sr=SR, seed=7):
    rng = np.random.default_rng(seed)
    return (db2lin(amp_db) * rng.standard_normal((2, int(dur * sr)))).astype(np.float32)


def program(dur=30.0, sr=SR, seed=3):
    """Synthetic mix: kick, snare, hats, bass, pad. Peak-normalized to -6 dBFS."""
    rng = np.random.default_rng(seed)
    n = int(dur * sr)
    out = np.zeros((2, n))
    beat = int(sr * 60 / 120)

    k_len = int(0.35 * sr)
    kt = np.arange(k_len) / sr
    kick = np.sin(2 * np.pi * np.cumsum(50 + 90 * np.exp(-kt * 30)) / sr) * np.exp(-kt * 9)

    s_len = int(0.2 * sr)
    st = np.arange(s_len) / sr
    snare = (0.6 * rng.standard_normal(s_len) + 0.5 * np.sin(2 * np.pi * 190 * st)) * np.exp(-st * 22)

    h_len = int(0.05 * sr)
    hb, ha = sps.butter(2, 7000, "highpass", fs=sr)
    hat = sps.lfilter(hb, ha, rng.standard_normal(h_len)) * np.exp(-np.arange(h_len) / sr * 80)

    def place(sample, start, gain, pan):
        end = min(n, start + len(sample))
        if start < n:
            out[0, start:end] += gain * (1 - pan) * sample[: end - start]
            out[1, start:end] += gain * (1 + pan) * sample[: end - start]

    for i, pos in enumerate(range(0, n, beat)):
        place(kick, pos, 0.9, 0.0)
        if i % 2 == 1:
            place(snare, pos, 0.55, 0.05)
        place(hat, pos, 0.18, -0.3)
        place(hat, pos + beat // 2, 0.12, 0.3)

    t = np.arange(n) / sr
    notes = [41.2, 41.2, 55.0, 49.0]
    bar = 4 * beat
    f_bass = np.array([notes[(i // bar) % len(notes)] for i in range(n)])
    bass = sum(np.sin(2 * np.pi * k * np.cumsum(f_bass) / sr) / k for k in range(1, 6))
    out += 0.25 * bass

    for f, pan in [(220.0, -0.5), (277.2, 0.5), (329.6, -0.2), (440.0, 0.2)]:
        pad = np.sin(2 * np.pi * f * t + rng.uniform(0, 6.28)) * (0.6 + 0.4 * np.sin(2 * np.pi * 0.25 * t))
        out[0] += 0.05 * (1 - pan) * pad
        out[1] += 0.05 * (1 + pan) * pad

    out *= db2lin(-6.0) / np.max(np.abs(out))
    return out.astype(np.float32)


LOSSLESS = {".wav", ".flac", ".aif", ".aiff"}


def pick_tracks(root, count, seed=5, min_dur=60.0):
    """One lossless track per first-level folder (genre), chosen with a fixed seed.

    Lossy files are skipped: decoder overshoot would pollute true-peak results.
    Folders whose name starts with '#', '!' or '_' are treated as non-music and skipped.
    """
    import random

    import soundfile as sf

    rng = random.Random(seed)
    folders = sorted(p for p in Path(root).iterdir() if p.is_dir() and p.name[0] not in "#!_")
    rng.shuffle(folders)
    picks = []
    for folder in folders:
        files = sorted(f for f in folder.rglob("*") if f.suffix.lower() in LOSSLESS)
        rng.shuffle(files)
        for f in files[:5]:
            try:
                if sf.info(f).duration >= min_dur:
                    picks.append(f)
                    break
            except RuntimeError:
                continue
        if len(picks) == count:
            break
    return picks


def load_excerpt(path, dur=30.0, start_frac=0.4, target_lufs=-16.0, sr=SR):
    """dur seconds from start_frac of the track, stereo, resampled to sr, normalized to target_lufs."""
    import pyloudnorm
    import soundfile as sf

    info = sf.info(path)
    start = int(info.frames * start_frac)
    data, file_sr = sf.read(path, dtype="float64", always_2d=True, start=start,
                            frames=int(dur * info.samplerate))
    data = data.T[:2]
    if data.shape[0] == 1:
        data = np.vstack([data, data])
    if file_sr != sr:
        g = np.gcd(sr, file_sr)
        data = sps.resample_poly(data, sr // g, file_sr // g, axis=1)
    loudness = pyloudnorm.Meter(sr).integrated_loudness(data.T)
    return (data * db2lin(target_lufs - loudness)).astype(np.float32)
