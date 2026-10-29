"""Objective measurements for limiter output."""

from functools import lru_cache

import numpy as np
import pyloudnorm
from scipy import signal as sps

from .signals import SR, multitone_bins

EPS = 1e-20


def db(x):
    return 20.0 * np.log10(np.maximum(np.abs(x), EPS))


def sample_peak_db(y):
    return float(db(np.max(np.abs(y))))


@lru_cache(maxsize=4)
def _true_peak_filter(oversample):
    # Flat to 20 kHz at 48 kHz. The scipy default over-reads by 0.4 dB at 15 kHz.
    return sps.firwin(oversample * 128 + 1, 0.995 / oversample, window=("kaiser", 12))


def _parabolic_peak(magnitude):
    """Refine every local magnitude maximum, retaining the grid and its boundaries."""
    peak = float(np.max(magnitude))
    if magnitude.shape[-1] < 3:
        return peak
    a, b, c = magnitude[..., :-2], magnitude[..., 1:-1], magnitude[..., 2:]
    local = (b >= a) & (b >= c) & ((b > a) | (b > c))
    if np.any(local):
        # A lower grid maximum can have the higher fitted vertex. Select local
        # maxima before allocating floating-point work arrays for long inputs.
        left = b[local] - a[local]
        right = b[local] - c[local]
        fitted = b[local] + (left - right) ** 2 / (8 * (left + right))
        peak = max(peak, float(np.max(fitted)))
    return peak


def true_peak_db(y, oversample=8):
    """Reference true peak: long FIR (8x by default), with every local peak refined.

    Measure the complete file, including its zero-extended boundaries. Removing the edges hides
    real inter-sample peaks on attacks and endings. Padding also includes the filter's tail.
    """
    if not isinstance(oversample, int) or oversample < 2:
        raise ValueError("oversample must be an integer of at least 2")
    if y.shape[-1] == 0:
        return float(db(0.0))
    padded = np.pad(y.astype(np.float64), ((0, 0), (128, 128)))
    up = np.abs(sps.resample_poly(padded, oversample, 1, axis=-1, window=_true_peak_filter(oversample)))
    return float(db(max(_parabolic_peak(up), np.max(np.abs(y)))))


def true_peak_fft_db(y, oversample=16):
    """Full-band stress reference: FFT interpolation of the complete, zero-padded output.

    This complements the finite FIR meter near Nyquist. It is a numerical reconstruction,
    not an ITU meter certification or a prediction of peaks after another filter or converter.
    Padding separates the ends of the periodic FFT reconstruction; no output samples are cut.
    Every local magnitude maximum is refined with a parabolic fit.
    """
    if not isinstance(oversample, int) or oversample < 2:
        raise ValueError("oversample must be an integer of at least 2")
    if y.shape[-1] == 0:
        return float(db(0.0))
    peak = float(np.max(np.abs(y)))
    # Process channels separately to bound scratch memory on high-rate, long inputs.
    for channel in y:
        padded = np.pad(channel.astype(np.float64), (2048, 2048))
        up = np.abs(sps.resample(padded, oversample * len(padded)))
        peak = max(peak, _parabolic_peak(up))
    return float(db(peak))


def lufs(y, sr=SR):
    return float(pyloudnorm.Meter(sr).integrated_loudness(y.T.astype(np.float64)))


def _spectrum(x, sr=SR):
    w = sps.windows.blackmanharris(len(x))
    spec = np.abs(np.fft.rfft(x * w)) ** 2
    freqs = np.fft.rfftfreq(len(x), 1 / sr)
    return freqs, spec


def _band_power(freqs, spec, f, half_width_bins=6):
    i = int(round(f / (freqs[1] - freqs[0])))
    lo, hi = max(i - half_width_bins, 0), i + half_width_bins + 1
    return spec[lo:hi].sum(), (lo, hi)


def thd_n_db(y, f0, sr=SR, skip=0.5, length=1.0):
    """THD+N in dB (noise + distortion power relative to the fundamental), 20 Hz..20 kHz."""
    x = y[0, int(skip * sr): int((skip + length) * sr)].astype(np.float64)
    freqs, spec = _spectrum(x, sr)
    fund, (lo, hi) = _band_power(freqs, spec, f0)
    band = (freqs >= 20) & (freqs <= 20000)
    band[lo:hi] = False
    return float(10 * np.log10((spec[band].sum() + EPS) / (fund + EPS)))


def smpte_imd_db(y, sr=SR, skip=0.5, length=1.0):
    """SMPTE IMD: sidebands at 7 kHz +/- n*60 Hz (n=1..4) relative to the 7 kHz tone."""
    x = y[0, int(skip * sr): int((skip + length) * sr)].astype(np.float64)
    freqs, spec = _spectrum(x, sr)
    carrier, _ = _band_power(freqs, spec, 7000, 4)
    side = sum(_band_power(freqs, spec, 7000 + s * n * 60, 4)[0] for n in range(1, 5) for s in (-1, 1))
    return float(10 * np.log10((side + EPS) / (carrier + EPS)))


def multitone_tdn_db(y, n_fft=65536, sr=SR, skip=1.0):
    """Power between the test tones relative to tone power, 20 Hz..20 kHz."""
    start = int(skip * sr)
    x = y[0, start: start + n_fft].astype(np.float64)
    spec = np.abs(np.fft.rfft(x * sps.windows.hann(n_fft, sym=False))) ** 2
    freqs = np.fft.rfftfreq(n_fft, 1 / sr)
    tone_mask = np.zeros(len(spec), bool)
    for b in multitone_bins(n_fft, sr=sr):
        tone_mask[b - 1: b + 2] = True
    band = (freqs >= 20) & (freqs <= 20000)
    tones = spec[band & tone_mask].sum()
    rest = spec[band & ~tone_mask].sum()
    return float(10 * np.log10((rest + EPS) / (tones + EPS)))


def _residual(x, y, sr=SR, cutoff=20.0, trim_s=0.5):
    """What is left of the aligned output after removing a slow (< cutoff Hz) gain, and the output,
    both without the first and last trim_s seconds."""
    x = x.astype(np.float64)
    y = y.astype(np.float64)
    # Local least-squares gain with a positive window (a Butterworth smoother rings negative in
    # near-silence and makes the ratio explode). The floor keeps silent passages from dominating.
    w = sps.windows.hann(int(2 * sr / cutoff) | 1)[None, :]
    num = sps.oaconvolve(x * y, w, mode="same", axes=-1)
    den = sps.oaconvolve(x * x, w, mode="same", axes=-1)
    g = num / np.maximum(den, 1e-6 * np.mean(x * x) * w.sum())
    trim = int(trim_s * sr)
    return (y - g * x)[:, trim:-trim], y[:, trim:-trim]


def modulation_distortion_db(x, y, sr=SR, cutoff=20.0):
    """Residual after removing a slow (< cutoff Hz) gain from the aligned output, relative to output.

    A limiter is ideally y = g(t) * x(t). Slow gain changes are dynamics (pumping), not distortion;
    fast gain changes and any non-multiplicative processing spread the spectrum. This measures the
    latter on real music, where no clean reference spectrum exists. It counts all of it the same,
    audible or not, so a hard clipper scores well; `audible_distortion_db` weighs it by masking.
    """
    residual, y = _residual(x, y, sr, cutoff)
    return float(10 * np.log10((np.sum(residual ** 2) + EPS) / (np.sum(y ** 2) + EPS)))


def level_changes_db(x, y, sr=SR, window_ms=50.0):
    """Changes that the fitted modulation residual can hide, in non-overlapping RMS windows.

    Envelope span is the 95th minus 5th percentile of output/input level change. Stereo balance
    error is the RMS change in the left/right level difference. Both ignore a constant common
    gain. These describe dynamics and spatial costs, not audibility or a quality ranking.
    Ignore reference windows more than 60 dB below the loudest reference channel/window. Balance
    needs both reference channels active; mono and silent references return None for that value.
    """
    if x.shape != y.shape or x.ndim != 2:
        raise ValueError("input and output must have the same channels-by-frames shape")
    if sr <= 0 or window_ms <= 0:
        raise ValueError("sample rate and window length must be positive")
    size = max(1, round(window_ms * sr / 1000))
    count = x.shape[1] // size
    result = {"envelope_span_db": None, "stereo_balance_rms_db": None}
    if count < 2:
        return result
    power = lambda a: np.mean(a[:, :count * size].astype(np.float64).reshape(a.shape[0], count, size) ** 2, axis=-1)
    px, py = power(x), power(y)
    floor = max(float(np.max(px)) * 1e-6, EPS)
    active = px.sum(axis=0) > floor
    log_power = lambda a: 10 * np.log10(np.maximum(a, EPS))
    if np.count_nonzero(active) >= 2:
        gain = log_power(py.sum(axis=0)[active]) - log_power(px.sum(axis=0)[active])
        result["envelope_span_db"] = float(np.diff(np.percentile(gain, [5, 95]))[0])
    if x.shape[0] == 2:
        active = np.all(px > floor, axis=0)
        if np.any(active):
            balance = np.diff(log_power(py[:, active]) - log_power(px[:, active]), axis=0)[0]
            result["stereo_balance_rms_db"] = float(np.sqrt(np.mean(balance ** 2)))
    return result


def _bark(f):
    return 13.0 * np.arctan(0.00076 * f) + 3.5 * np.arctan((f / 7500.0) ** 2)


def _ear_db(f):
    """Outer and middle ear transfer (dB), as in PEAQ (ITU-R BS.1387)."""
    k = np.maximum(f, 1.0) / 1000.0
    return -0.6 * 3.64 * k ** -0.8 + 6.5 * np.exp(-0.6 * (k - 3.3) ** 2) - 1e-3 * k ** 3.6


class _Masker:
    """Masking threshold of a signal per frame (2048 Hann, hop 1024) and critical band (1 Bark),
    with PEAQ's basic elements: ear weighting, Schroeder spreading across bands, a masking offset of
    max(3, z) dB, the threshold in quiet (a 0 dBFS sine taken as 92 dB SPL) and forward masking."""

    def __init__(self, sr=SR, frame=2048, hop=1024, full_scale_spl=92.0):
        self.sr, self.frame, self.hop = sr, frame, hop
        self.window = sps.windows.hann(frame, sym=False)
        f = np.fft.rfftfreq(frame, 1 / sr)
        z = _bark(f)
        bands = np.array([(z >= b) & (z < b + 1) & (f >= 20) for b in range(25)], dtype=float)
        keep = bands.sum(1) > 0
        self.bands = bands[keep]
        centers = np.arange(25)[keep] + 0.5
        fc = np.array([f[row > 0].mean() for row in self.bands])
        self.ear = 10 ** (_ear_db(f) / 10)
        dz = centers[None, :] - centers[:, None]  # [maskee, masker]
        spread = 10 ** ((15.81 + 7.5 * (dz + 0.474) - 17.5 * np.sqrt(1 + (dz + 0.474) ** 2)) / 10)
        self.spread = spread / spread.sum(1, keepdims=True)
        self.offset = 10 ** (-np.maximum(3.0, centers) / 10)
        k = fc / 1000.0
        quiet_spl = 3.64 * k ** -0.8 - 6.5 * np.exp(-0.6 * (k - 3.3) ** 2) + 1e-3 * k ** 4
        self.quiet = (self.window.sum() ** 2 / 4) * 10 ** ((quiet_spl + _ear_db(fc) - full_scale_spl) / 10)
        tau = 0.008 + (100.0 / fc) * (0.030 - 0.008)
        self.decay = np.exp(-(hop / sr) / tau)

    def energy(self, s):
        """Ear-weighted band energy per frame, [frames, bands]."""
        _, _, z = sps.stft(s, self.sr, window=self.window, nperseg=self.frame, noverlap=self.frame - self.hop,
                           padded=True, boundary=None)
        power = (np.abs(z) ** 2).T * self.window.sum() ** 2
        return (power * self.ear[None, :]) @ self.bands.T

    def threshold(self, e):
        m = e @ self.spread.T * self.offset[None, :] + self.quiet[None, :]
        out = np.empty_like(m)
        held = np.zeros(m.shape[1])
        for i in range(m.shape[0]):
            held = np.maximum(m[i], held * self.decay)
            out[i] = held
        return out


_MASKERS = {}


def audible_distortion_db(x, y, sr=SR):
    """Noise-to-mask ratio of the modulation-distortion residual, masked by the output itself
    (10 log10 of the mean ratio over frames, bands and channels). The masker uses elements
    inspired by PEAQ; this is not a PEAQ implementation or a validated audibility threshold.
    Use listening and independent residual, stereo and peak checks alongside this metric."""
    masker = _MASKERS.get(sr)
    if masker is None:
        masker = _MASKERS[sr] = _Masker(sr)
    residual, y = _residual(x, y, sr)
    ratios = [masker.energy(r) / masker.threshold(masker.energy(o)) for r, o in zip(residual, y)]
    return float(10 * np.log10(np.mean(np.concatenate(ratios)) + EPS))


def gain_envelope_db(x, y):
    """Instantaneous gain from the analytic envelopes of aligned input and output."""
    ex = np.abs(sps.hilbert(x[0].astype(np.float64)))
    ey = np.abs(sps.hilbert(y[0].astype(np.float64)))
    return db(ey / np.maximum(ex, 1e-9))


def release_time_ms(gain_db, burst_end, within_db=1.0, sr=SR):
    """Time after burst_end until the gain stays within `within_db` of its final value."""
    tail = gain_db[burst_end:]
    final = np.median(tail[-int(0.05 * sr):])
    outside = np.nonzero(np.abs(tail[: -int(0.05 * sr)] - final) > within_db)[0]
    return float((outside[-1] + 1) / sr * 1000) if len(outside) else 0.0


def measure_latency(x, y, max_lag=48000):
    """Lag (samples) of y relative to x from FFT cross-correlation."""
    a, b = x[0].astype(np.float64), y[0].astype(np.float64)
    n = 1 << int(np.ceil(np.log2(len(a) + len(b))))
    corr = np.fft.irfft(np.fft.rfft(b, n) * np.conj(np.fft.rfft(a, n)), n)
    return int(np.argmax(corr[:max_lag]))
