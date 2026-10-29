"""Load limiter plugins through pedalboard with a common interface and measured latency."""

import re
import time

import numpy as np
import pedalboard

from .limiters import SPECS, Spec
from .metrics import measure_latency
from .signals import SR, noise

BLOCK = 512

# robustness.py drives MINILOUD's own parameters directly.
MINILOUD_PATH = next(s.path for s in SPECS if s.ours)

_NUMBER = re.compile(r"[-+−]?\d+(?:\.\d+)?")


def _shown(param) -> float | None:
    """The number a parameter shows (unicode minus and units handled), or None."""
    text = param.string_value.replace("−", "-")
    match = _NUMBER.search(text)
    if not match:
        return None
    value = float(match.group())
    return value * 1000.0 if re.search(r"\d\s*k", text) else value


def set_plain(param, value: float) -> float:
    """Sets a parameter to a plain value by searching its raw position (any scale, linear or not).
    Use legal steps for discrete controls; center the closest displayed-value interval for continuous controls.
    Values outside the parameter's range land on the nearest end. Returns the value shown."""
    param.raw_value = 0.0
    low = _shown(param)
    param.raw_value = 1.0
    high = _shown(param)
    if low is None or high is None:
        raise ValueError(f"{param.name}: cannot read a number from {param.string_value!r}")
    rising = high >= low
    if value <= min(low, high) or value >= max(low, high):
        param.raw_value = 0.0 if abs(value - low) <= abs(value - high) else 1.0
        return _shown(param)
    # JUCE uses INT_MAX for continuous parameters; the hosted VST3 flag alone can still say discrete.
    if param.is_discrete and 1 < param.num_steps < 0x7fffffff:
        steps = param.num_steps - 1
        lo, hi = 0, steps
        while hi - lo > 1:
            mid = (lo + hi) // 2
            param.raw_value = mid / steps
            if (_shown(param) < value) == rising:
                lo = mid
            else:
                hi = mid
        candidates = []
        for index in (lo, hi):
            raw = index / steps
            param.raw_value = raw
            candidates.append((abs(_shown(param) - value), raw))
        param.raw_value = min(candidates)[1]
        return _shown(param)
    lo, hi = 0.0, 1.0
    for _ in range(40):
        mid = (lo + hi) / 2
        param.raw_value = mid
        shown = _shown(param)
        if (shown < value) == rising:
            lo = mid
        else:
            hi = mid
    # Pick the end of the final interval whose shown value is closer.
    candidates = []
    for raw in (lo, hi):
        param.raw_value = raw
        candidates.append((abs(_shown(param) - value), raw))
    param.raw_value = min(candidates)[1]
    shown = _shown(param)
    # Locate both sides of the display's rounding interval. Selecting its lower edge can set
    # -12.005 dB while showing -12.00, which biases comparisons and exact DSP controls.
    bounds = []
    for inclusive in (False, True):
        lo, hi = 0.0, 1.0
        for _ in range(40):
            mid = (lo + hi) / 2
            param.raw_value = mid
            current = _shown(param)
            before = current < shown if rising else current > shown
            if before or (inclusive and current == shown):
                lo = mid
            else:
                hi = mid
        bounds.append((lo + hi) / 2)
    param.raw_value = sum(bounds) / 2
    return _shown(param)


class Limiter:
    """A plugin plus the map from the common settings (drive, ceiling, true peak) to its controls."""

    def __init__(self, spec: Spec):
        self.spec = spec
        self.name = spec.name
        self.plugin = pedalboard.load_plugin(str(spec.path))
        self.latency = None
        self._cache = {}
        for name, value in spec.fixed.items():
            self._set(name, value)

    def _set(self, name, value):
        param = self.plugin.parameters[name]
        key = (name, round(float(value), 4))
        if key in self._cache:
            param.raw_value = self._cache[key]
            return
        try:
            set_plain(param, float(value))
        except ValueError:
            # A switch that shows words (On / Off): 0 or 1.
            param.raw_value = 1.0 if value else 0.0
        self._cache[key] = param.raw_value

    def set(self, drive=None, ceiling=None, true_peak=None):
        """Drive (dB into the limiter), ceiling (dB) and true-peak limiting where the limiter has it."""
        if drive is not None:
            name, sign = self.spec.drive
            self._set(name, sign * drive)
        if ceiling is not None:
            for name in self.spec.ceiling:
                self._set(name, ceiling)
        if true_peak is not None and self.spec.true_peak:
            self._switch(self.spec.true_peak, true_peak)
        self.latency = None
        return self

    def _switch(self, name, on):
        self.plugin.parameters[name].raw_value = 1.0 if on else 0.0

    def _range(self, name, sign=1):
        param = self.plugin.parameters[name]
        saved = param.raw_value
        param.raw_value = 0.0
        a = _shown(param) * sign
        param.raw_value = 1.0
        b = _shown(param) * sign
        param.raw_value = saved
        return min(a, b), max(a, b)

    def drive_range(self):
        """(lowest, highest) drive the limiter's control reaches."""
        return self._range(*self.spec.drive)

    def ceiling_range(self):
        """(lowest, highest) ceiling the limiter's control reaches."""
        return self._range(self.spec.ceiling[0])

    def _run(self, x):
        return self.plugin.process(x, SR, buffer_size=BLOCK, reset=True)

    def calibrate(self):
        """Measure remaining alignment lag after the host's latency compensation, below threshold."""
        x = noise(1.0, -50.0)
        y = self._run(np.pad(x, ((0, 0), (0, 16384))))
        self.latency = measure_latency(x, y)
        return self.latency

    def process(self, x):
        """Process x and return the output aligned to x (latency removed, same length)."""
        if self.latency is None:
            self.calibrate()
        y = self._run(np.pad(x, ((0, 0), (0, self.latency + BLOCK))))
        return y[:, self.latency: self.latency + x.shape[1]]

    def realtime_factor(self, x, runs=5, repeats=8):
        """Seconds of audio per second of CPU time on the calling (audio) thread, median of runs.

        Thread CPU time leaves out other processes and the plugin's own background threads. Windows
        counts it in 15.6 ms ticks, so each run processes x `repeats` times.
        """
        rates = []
        for _ in range(runs):
            t0 = time.thread_time()
            for _ in range(repeats):
                self._run(x)
            rates.append(repeats * x.shape[1] / SR / (time.thread_time() - t0))
        return float(np.median(rates))


def load(spec: Spec) -> Limiter:
    return Limiter(spec)
