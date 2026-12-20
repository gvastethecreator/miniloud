//! MiniLoud look-ahead brickwall limiter.
//!
//! Signal flow per sample and channel:
//! drive -> peak / true-peak detection -> required reduction (dB) -> short hold (stretched over
//! steady tones) -> release -> gain -> two cascaded box filters (smooth attack) -> projection under
//! each sample's own limit -> apply to delayed audio -> output gain.
//!
//! Projection: holding the reduction over the whole attack window would keep the smoothed gain
//! under every peak, but it also takes gain away on both sides of each peak. The hold is short
//! instead; where the smoothed gain still exceeds a sample's limit, the excess is spread over a few
//! samples and subtracted (`window::Projection`), so every limit is met exactly and nothing else
//! moves.
//!
//! Release: short (2 ms by default), so the gain dips only around each peak and moves nothing else.
//! Slower gain motion (10-100 ms) measured as audible distortion on music at equal loudness; a slow
//! release stage that held part of the reduction was removed for that reason.
//!
//! Stereo: each channel holds and releases its own reduction, so a peak on one side does not duck
//! the other. The period follows the louder channel, so steady bass is held on both sides alike.
//!
//! Period hold: when the peaks that set the reduction recur at a steady interval (bass notes, steady
//! tones), the hold spans that interval, so the gain does not ripple between the peaks of each cycle.
//! Irregular material (most of a mix) keeps the short hold and loses no loudness.
//!
//! Output = limit(input * drive, 0 dBFS) * output gain, so the output gain is also the ceiling.
//!
//! Audio is processed in chunks of up to `CHUNK` frames, one stage at a time, so detection reads
//! contiguous memory and the log / exp stages vectorize.
//!
//! The constants below were chosen with the equal-loudness bench on real music (`bench/`).

mod fastmath;
mod loudness;
mod truepeak;
mod window;

pub use loudness::LoudnessMeter;

use truepeak::{TruePeak, TAPS};
use window::{BoxFilter, Projection, SlidingMax};

/// Samples of latency beyond the look-ahead: with it, the gain stage has look-ahead + 2 samples
/// between a detected peak and the sample it limits.
const EDGE: usize = 3;
/// Samples over which the projection spreads an excess (its latency is one less).
const PROJECTION: usize = 8;
/// Fixed headroom for the peak estimate. It does not guarantee reconstructed-output compliance:
/// full-band stress and some preserved music exceed the ceiling under independent references.
/// The measured excesses are listed under "Current limit" in the README.
const TRUE_PEAK_MARGIN_DB: f32 = 0.05;
/// A peak within this many dB of the recent peak reduction counts as one of a recurring series.
const TOUCH_DB: f32 = 1.0;
/// Peak intervals that match within this fraction count as periodic.
const PERIOD_TOLERANCE: f32 = 0.1;
/// Intervals the period hold bridges: 2 to 40 ms (peaks of tones from 12.5 to 250 Hz).
const PERIOD_MIN_MS: f32 = 2.0;
const PERIOD_MAX_MS: f32 = 40.0;
/// A periodic series whose peaks stay within `STEADY_DB` for `STEADY_TOUCHES` touches is a steady
/// tone: its hold spans `STEADY_PERIODS` periods, so it keeps a constant gain (even when it beats
/// with another tone). Other material, notes that change level included, keeps the short hold:
/// holding them costs audible distortion at equal loudness.
const STEADY_TOUCHES: u32 = 8;
const STEADY_DB: f32 = 0.5;
const STEADY_PERIODS: usize = 6;
/// A reduction under this (dB) counts as none, so the release comes to rest (and quiet chunks skip
/// the per-sample stages) instead of decaying for ever. 0.001 dB is a 0.01 % gain step, smoothed
/// by the attack filter.
const REST_DB: f32 = 1e-3;
/// Smoothing time for threshold and output changes.
const PARAM_SMOOTH_MS: f32 = 10.0;
const MAX_CHANNELS: usize = 2;
const CHUNK: usize = 256;
/// 20 * log10(2) and its inverse: dB <-> log2 conversions.
const DB_PER_OCTAVE: f32 = 6.020_6;
const OCTAVE_PER_DB: f32 = 1.0 / DB_PER_OCTAVE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Drive is -threshold dB.
    pub threshold_db: f32,
    /// Post-limiter gain, equal to the output ceiling.
    pub output_db: f32,
    /// Fast-stage release time constant.
    pub release_ms: f32,
    /// Attack (look-ahead) length.
    pub lookahead_ms: f32,
    /// Detect inter-sample peaks with 4x interpolation.
    pub true_peak: bool,
    /// Period hold: steady bass and tones keep a constant gain. Off = release after every peak.
    pub adaptive_release: bool,
    /// Reduction guard: when the average gain reduction stays above this, the drive is lowered
    /// slowly until it does not. `GUARD_OFF_DB` or more turns the guard off.
    pub max_reduction_db: f32,
    /// Pass the input through, delayed by the same latency, with a short crossfade.
    pub bypass: bool,
    /// Monitor what the limiter removes (unlimited minus limited), clipped at the ceiling.
    pub delta: bool,
    /// Monitor at the input's level: the output is scaled so its long-term RMS matches the input's,
    /// for a fair comparison with bypass (louder always sounds better). Not for the final output.
    pub level_match: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            threshold_db: 0.0,
            output_db: -1.0,
            release_ms: 2.0,
            lookahead_ms: 0.75,
            true_peak: true,
            adaptive_release: true,
            max_reduction_db: GUARD_OFF_DB,
            bypass: false,
            delta: false,
            level_match: false,
        }
    }
}

pub const MAX_LOOKAHEAD_MS: f32 = 10.0;


/// Level matching compares input and output RMS over about this long.
const MATCH_SECONDS: f32 = 3.0;
/// Level matching never changes the output by more than this (dB).
const MATCH_MIN_DB: f32 = -40.0;
const MATCH_MAX_DB: f32 = 12.0;

/// Max-reduction setting at or above which the reduction guard is off.
pub const GUARD_OFF_DB: f32 = 24.0;
/// The guard works in blocks of this many samples, counted from the stream start, and applies a
/// block's result two blocks later, so its output does not depend on the host's block size.
const GUARD_BLOCK: u64 = 256;
/// Time constant of the average reduction the guard watches.
const GUARD_AVERAGE_S: f32 = 1.0;
/// Drive reduction speed: per dB above the limit, capped (dB/s).
const GUARD_GAIN: f32 = 0.5;
const GUARD_MAX_RATE: f32 = 3.0;
/// Recovery speed (dB/s) once the average is this far below the limit.
const GUARD_RECOVER: f32 = 0.5;
const GUARD_HYSTERESIS_DB: f32 = 1.5;
/// The guard never takes more than this off the drive.
const GUARD_MAX_DB: f32 = 24.0;

/// Slow drive trim that keeps the average gain reduction under a limit.
struct Guard {
    /// Samples processed since the last reset.
    pos: u64,
    /// Sum of the applied reduction (dB) over the current block.
    sum: f32,
    /// Average applied reduction (dB).
    average: f32,
    average_coef: f32,
    /// Seconds per block.
    dt: f32,
    /// Current drive trim (dB, 0 or positive).
    trim_db: f32,
    /// Trim at the end of each of the last blocks, indexed by block number.
    history: [f32; 4],
}

impl Guard {
    fn new(sample_rate: f32) -> Self {
        let dt = GUARD_BLOCK as f32 / sample_rate;
        Self { pos: 0, sum: 0.0, average: 0.0, average_coef: 1.0 - (-dt / GUARD_AVERAGE_S).exp(), dt, trim_db: 0.0, history: [0.0; 4] }
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.sum = 0.0;
        self.average = 0.0;
        self.trim_db = 0.0;
        self.history = [0.0; 4];
    }

    /// The trim to use for the block that sample `t` belongs to.
    fn trim_for(&self, t: u64) -> f32 {
        let block = t / GUARD_BLOCK;
        if block >= 2 { self.history[((block - 2) & 3) as usize] } else { 0.0 }
    }

    /// The same as `n` pushes of no reduction from position `start`: only block ends do anything.
    fn push_rest(&mut self, start: u64, n: usize, limit_db: f32) {
        let end = start + n as u64;
        let mut last = (start / GUARD_BLOCK + 1) * GUARD_BLOCK - 1;
        while last < end {
            self.push(last, 0.0, limit_db);
            last += GUARD_BLOCK;
        }
    }

    /// Adds the applied reduction of consecutive samples from position `start`.
    fn push_block(&mut self, start: u64, reductions: &[f32], limit_db: f32) {
        let mut i = 0;
        while i < reductions.len() {
            let t = start + i as u64;
            let end = (i + (GUARD_BLOCK - t % GUARD_BLOCK) as usize).min(reductions.len());
            for &r in &reductions[i..end] {
                self.sum += r;
            }
            if (start + end as u64) % GUARD_BLOCK == 0 {
                self.end_block(start + end as u64 - 1, limit_db);
            }
            i = end;
        }
    }

    /// Adds one sample of applied reduction; `t` is its position in the stream.
    #[inline]
    fn push(&mut self, t: u64, reduction_db: f32, limit_db: f32) {
        self.sum += reduction_db;
        if (t + 1) % GUARD_BLOCK == 0 {
            self.end_block(t, limit_db);
        }
    }

    /// Closes the block that sample `t` ends.
    fn end_block(&mut self, t: u64, limit_db: f32) {
        let mean = self.sum / GUARD_BLOCK as f32;
        self.sum = 0.0;
        self.average += (mean - self.average) * self.average_coef;
        self.trim_db = if limit_db >= GUARD_OFF_DB {
            0.0
        } else if self.average > limit_db {
            (self.trim_db + ((self.average - limit_db) * GUARD_GAIN).min(GUARD_MAX_RATE) * self.dt).min(GUARD_MAX_DB)
        } else if self.average < limit_db - GUARD_HYSTERESIS_DB {
            (self.trim_db - GUARD_RECOVER * self.dt).max(0.0)
        } else {
            self.trim_db
        };
        self.history[((t / GUARD_BLOCK) & 3) as usize] = self.trim_db;
    }
}

/// A factory preset: the limiter's character. Drive is not part of it, because how hard to push
/// depends on each track's level. Shared by every plugin format.
pub struct Preset {
    pub name: &'static str,
    pub output_db: f32,
    pub release_ms: f32,
    pub lookahead_ms: f32,
    pub true_peak: bool,
    pub adaptive: bool,
}

/// The first preset equals `Settings::default()` (minus drive).
pub const PRESETS: [Preset; 6] = [
    Preset { name: "Balanced", output_db: -1.0, release_ms: 2.0, lookahead_ms: 0.75, true_peak: true, adaptive: true },
    Preset { name: "Transparent", output_db: -1.0, release_ms: 150.0, lookahead_ms: 1.5, true_peak: true, adaptive: true },
    Preset { name: "Loud", output_db: -0.3, release_ms: 40.0, lookahead_ms: 0.75, true_peak: true, adaptive: true },
    Preset { name: "Punchy", output_db: -0.5, release_ms: 25.0, lookahead_ms: 0.5, true_peak: true, adaptive: false },
    Preset { name: "DJ Master", output_db: -0.5, release_ms: 50.0, lookahead_ms: 0.75, true_peak: true, adaptive: true },
    Preset { name: "Broadcast", output_db: -2.0, release_ms: 100.0, lookahead_ms: 1.5, true_peak: true, adaptive: true },
];

/// True-peak meter for audio that is already processed (the editor's output reading). Uses the
/// limiter's detector; peaks under `floor` may read low, since quiet stretches skip interpolation.
pub struct TruePeakMeter {
    detectors: [TruePeak; MAX_CHANNELS],
    /// Per channel: TAPS samples of history, then the current chunk.
    history: [Vec<f32>; MAX_CHANNELS],
    peaks: Vec<f32>,
}

impl Default for TruePeakMeter {
    fn default() -> Self {
        Self {
            detectors: [TruePeak::new(), TruePeak::new()],
            history: [vec![0.0; TAPS + CHUNK], vec![0.0; TAPS + CHUNK]],
            peaks: vec![0.0; CHUNK],
        }
    }
}

impl TruePeakMeter {
    /// Keep only the history needed when metering resumes, without measuring hidden output.
    pub fn advance<S: AsRef<[f32]>>(&mut self, channels: &[S]) {
        for ((channel, hist), det) in channels.iter().zip(self.history.iter_mut()).zip(self.detectors.iter_mut()) {
            let samples = channel.as_ref();
            let n = samples.len();
            if n == 0 { continue; }
            if n < TAPS {
                hist.copy_within(n..TAPS, 0);
                hist[TAPS - n..TAPS].copy_from_slice(samples);
            } else {
                hist[..TAPS].copy_from_slice(&samples[n - TAPS..]);
            }
            det.skip();
        }
    }

    /// Drains the detector after the last audio frame and returns the remaining peak.
    /// The zero extension belongs only to the detector, not to the audio or its duration.
    pub fn finish(mut self, floor: f32) -> f32 {
        let tail = [0.0; TAPS];
        self.process(&[&tail[..], &tail[..]], floor)
    }

    /// Largest true peak (linear) over 1 or 2 channels of equal length.
    pub fn process<S: AsRef<[f32]>>(&mut self, channels: &[S], floor: f32) -> f32 {
        let frames = channels.first().map_or(0, |c| c.as_ref().len());
        let mut max = 0.0f32;
        let mut start = 0;
        while start < frames {
            let n = (frames - start).min(CHUNK);
            for ((channel, hist), det) in channels.iter().zip(self.history.iter_mut()).zip(self.detectors.iter_mut()) {
                hist[TAPS..TAPS + n].copy_from_slice(&channel.as_ref()[start..start + n]);
                let peaks = &mut self.peaks[..n];
                peaks.fill(0.0);
                det.detect(&hist[..TAPS + n], peaks, floor);
                max = peaks.iter().fold(max, |m, &p| if p > m { p } else { m });
                hist.copy_within(n..n + TAPS, 0);
            }
            start += n;
        }
        max
    }
}

/// Levels measured during the last `process` call, for metering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meters {
    /// Per-channel peak of the input as received (before the drive), linear.
    pub input_peak: [f32; MAX_CHANNELS],
    /// Per-channel peak of the output, linear.
    pub output_peak: [f32; MAX_CHANNELS],
    /// Largest gain reduction applied, in dB (0 or positive).
    pub reduction_db: f32,
    /// How much the reduction guard has lowered the drive, in dB (0 or positive).
    pub guard_db: f32,
}

/// Look-ahead in samples for a setting, as the limiter rounds it.
fn lookahead_samples(sample_rate: f32, lookahead_ms: f32) -> usize {
    let ms = lookahead_ms.clamp(0.05, MAX_LOOKAHEAD_MS);
    ((ms * 0.001 * sample_rate).round() as usize).max(1)
}

/// Delay in samples the limiter adds at this sample rate and look-ahead (what `Limiter::latency`
/// reports once configured), so a host wrapper can answer latency queries without a limiter.
pub fn latency_samples(sample_rate: f32, lookahead_ms: f32) -> usize {
    lookahead_samples(sample_rate, lookahead_ms) - 1 + EDGE + truepeak::DELAY
}

#[inline]
fn drive_with_peak(input: &[f32], drive: &[f32], out: &mut [f32], mut peak: f32) -> f32 {
    debug_assert_eq!(input.len(), drive.len());
    debug_assert_eq!(input.len(), out.len());
    let full = input.len() & !3;
    let mut lanes = [peak; 4];
    for ((samples, gains), destination) in input[..full].chunks_exact(4)
        .zip(drive[..full].chunks_exact(4)).zip(out[..full].chunks_exact_mut(4)) {
        for i in 0..4 {
            let a = samples[i].abs();
            lanes[i] = if a > lanes[i] { a } else { lanes[i] };
            destination[i] = samples[i] * gains[i];
        }
    }
    for a in lanes { peak = if a > peak { a } else { peak }; }
    for ((&x, out), &gain) in input[full..].iter().zip(&mut out[full..]).zip(&drive[full..]) {
        let a = x.abs();
        peak = if a > peak { a } else { peak };
        *out = x * gain;
    }
    peak
}

fn db_to_gain(db: f32) -> f32 {
    (db * (std::f32::consts::LN_10 / 20.0)).exp()
}

pub(crate) fn release_coefficient(ms: f32, sample_rate: f32) -> f64 {
    let mut x = 1000.0 / (f64::from(ms) * f64::from(sample_rate)).max(1.0);
    let mut squares = 0;
    while x > 0.125 {
        x *= 0.5;
        squares += 1;
    }
    // Degree-six Taylor polynomial on [0, 1/8], grouped to shorten dependencies.
    let x2 = x * x;
    let mut value = (1.0 - x) + x2 * (0.5 - x * (1.0 / 6.0))
        + (x2 * x2) * ((1.0 / 24.0) - x * (1.0 / 120.0) + x2 * (1.0 / 720.0));
    for _ in 0..squares { value *= value; }
    value
}

#[inline(always)]
fn release_polynomial(x: f64) -> f64 {
    let x2 = x * x;
    (1.0 - x) + x2 * (0.5 - x * (1.0 / 6.0))
        + (x2 * x2) * ((1.0 / 24.0) - x * (1.0 / 120.0) + x2 * (1.0 / 720.0))
}

fn release_coefficients(ms: &[f32], sample_rate: f32, out: &mut [f64]) {
    debug_assert_eq!(ms.len(), out.len());
    for (source, destination) in ms.chunks(4).zip(out.chunks_mut(4)) {
        let mut values = [1.0; 4];
        values[..source.len()].copy_from_slice(source);
        let mut x: [f64; 4] = std::array::from_fn(|i|
            1000.0 / (f64::from(values[i]) * f64::from(sample_rate)).max(1.0));
        let mut squares = [0_u32; 4];
        while x.iter().any(|&v| v > 0.125) {
            for i in 0..4 {
                if x[i] > 0.125 { x[i] *= 0.5; squares[i] += 1; }
            }
        }
        let mut result = x.map(release_polynomial);
        while squares.iter().any(|&v| v > 0) {
            for i in 0..4 {
                if squares[i] > 0 { result[i] *= result[i]; squares[i] -= 1; }
            }
        }
        destination.copy_from_slice(&result[..destination.len()]);
    }
}

fn time_coef(ms: f32, sample_rate: f32) -> f32 {
    (-1.0 / (ms * 0.001 * sample_rate).max(1e-3)).exp()
}

/// Finds peaks that recur at a steady interval.
///
/// A touch starts when the short-hold reduction comes within `TOUCH_DB` of its recent peak, which
/// falls `TOUCH_DB` over the longest period. That reference does not depend on the release: with a
/// fast release the applied reduction follows the waveform and would count as one endless touch.
/// Touches closer than the shortest period count as one (a high tone riding on a bass note).
/// The series is periodic when the interval since the last touch matches the previous interval, or
/// the one before it: the positive and negative peaks of an asymmetric wave alternate short and long.
struct PeriodTracker {
    since: u32,
    /// Recent peak reduction (dB) and how much it falls per sample.
    reference: f32,
    fall: f32,
    /// The last two intervals, newest first.
    intervals: [u32; 2],
    touching: bool,
    /// Only an observed peak can start an interval; the stream origin is not a peak.
    has_peak: bool,
    /// Periodic touches in a row at about `level` (dB).
    steady: u32,
    level: f32,
    min: u32,
    max: u32,
}

impl PeriodTracker {
    fn reset(&mut self) {
        self.since = 0;
        self.reference = 0.0;
        self.intervals = [0; 2];
        self.has_peak = false;
        self.touching = false;
        self.steady = 0;
    }

    /// The same as `n` updates with no reduction.
    fn skip(&mut self, n: usize) {
        self.since = self.since.saturating_add(n as u32);
        // Retain acquisition and the rounding of update(0). Multiplying fall by n
        // changes later peak decisions according to the size of the skipped chunk.
        for _ in 0..n {
            if self.reference == 0.0 { break; }
            self.reference = (self.reference - self.fall).max(0.0);
        }
        self.touching = false;
    }

    /// Takes the short-hold reduction (dB). When a touch starts, returns how many samples the hold
    /// must add (0 when not periodic).
    #[inline]
    fn update(&mut self, reduction: f32) -> Option<usize> {
        self.since = self.since.saturating_add(1);
        self.reference = reduction.max(self.reference - self.fall);
        let touch = reduction > 0.0 && reduction >= self.reference - TOUCH_DB;
        let starts = touch && !self.touching && (!self.has_peak || self.since >= self.min);
        self.touching = touch;
        if !starts {
            return None;
        }
        if !self.has_peak {
            self.has_peak = true;
            self.since = 0;
            return None;
        }
        let interval = self.since;
        self.since = 0;
        let near = |other: u32| (interval as f32 - other as f32).abs() <= PERIOD_TOLERANCE * interval as f32;
        let periodic = near(self.intervals[0]) || near(self.intervals[1]);
        let span = interval.max(self.intervals[0]);
        self.intervals = [interval, self.intervals[0]];
        if !periodic || !(self.min..=self.max).contains(&span) {
            self.steady = 0;
            return Some(0);
        }
        if self.steady == 0 || (self.reference - self.level).abs() > STEADY_DB {
            self.steady = 1;
            self.level = self.reference;
        } else {
            self.steady += 1;
        }
        Some(if self.steady >= STEADY_TOUCHES { span as usize * STEADY_PERIODS } else { 0 })
    }
}

struct Smoothed {
    value: f32,
    target: f32,
    coef: f32,
}

impl Smoothed {
    #[inline]
    fn next(&mut self) -> f32 {
        self.value = self.target + (self.value - self.target) * self.coef;
        self.value
    }

}

struct GainSmoother {
    value: f64,
    target: f32,
    coef: f32,
}

impl GainSmoother {
    /// Keep small increments in the accumulator and round only the emitted gain.
    /// At numerical rest, land on the target and fill the remaining constant values.
    fn fill(&mut self, out: &mut [f32]) {
        let target = f64::from(self.target);
        if self.value == target {
            out.fill(self.target);
            return;
        }
        let coef = f64::from(self.coef);
        for i in 0..out.len() {
            let previous = self.value;
            self.value = target + (self.value - target) * coef;
            out[i] = self.value as f32;
            if self.value == previous {
                self.value = target;
                out[i..].fill(self.target);
                break;
            }
        }
    }
}

/// Monitoring gain measured on a fixed one-millisecond clock, independent of host chunks.
/// A completed energy window sets the ramp for the next window; it never changes earlier audio.
struct LevelMatch {
    energy: [f32; 2],
    pending: [f32; 2],
    keep: f32,
    window: usize,
    count: usize,
    gain: f32,
    target: f32,
    step: f32,
}

impl LevelMatch {
    fn new(sample_rate: f32) -> Self {
        let window = (sample_rate * 0.001).round().max(1.0) as usize;
        Self {
            energy: [0.0; 2], pending: [0.0; 2],
            keep: (-(window as f32) / (MATCH_SECONDS * sample_rate)).exp(),
            window, count: 0, gain: 1.0, target: 1.0, step: 0.0,
        }
    }

    fn reset(&mut self) {
        self.energy = [0.0; 2];
        self.disable();
    }

    fn disable(&mut self) {
        self.pending = [0.0; 2];
        self.count = 0;
        self.gain = 1.0;
        self.target = 1.0;
        self.step = 0.0;
    }

    #[inline(never)]
    fn apply(&mut self, gains: &mut [Vec<f32>; MAX_CHANNELS], dry: &[Vec<f32>; MAX_CHANNELS],
             driven: &[Vec<f32>; MAX_CHANNELS], delayed: usize, n: usize, stereo: bool) {
        let [g0, g1] = gains;
        let plain = dry[0][delayed..delayed + n].iter().zip(&dry[1][delayed..delayed + n]);
        let driven = driven[0][delayed..delayed + n].iter().zip(&driven[1][delayed..delayed + n]);
        for (((l, r), (&d0, &d1)), (&x0, &x1)) in g0[..n].iter_mut().zip(&mut g1[..n]).zip(plain).zip(driven) {
            let y0 = x0 * *l;
            let (mut input, mut output) = (d0 * d0, y0 * y0);
            if stereo {
                let y1 = x1 * *r;
                input += d1 * d1;
                output += y1 * y1;
            }
            let scale = self.next(input, output);
            *l *= scale;
            if stereo { *r *= scale; }
        }
    }

    #[inline]
    fn next(&mut self, input_energy: f32, output_energy: f32) -> f32 {
        self.pending[0] += input_energy;
        self.pending[1] += output_energy;
        self.count += 1;
        self.gain += self.step;
        if self.count == self.window {
            self.gain = self.target;
            let weight = (1.0 - self.keep) / self.window as f32;
            for (mean, &sum) in self.energy.iter_mut().zip(&self.pending) {
                *mean = *mean * self.keep + sum * weight;
            }
            if self.energy[0] > 1e-12 && self.energy[1] > 1e-12 {
                self.target = (self.energy[0] / self.energy[1]).sqrt()
                    .clamp(db_to_gain(MATCH_MIN_DB), db_to_gain(MATCH_MAX_DB));
            }
            self.step = (self.target - self.gain) / self.window as f32;
            self.pending = [0.0; 2];
            self.count = 0;
        }
        self.gain
    }
}

/// Plain parameter targets, one per frame. Missing lanes keep their current settings.
#[derive(Clone, Copy, Default)]
pub struct ControlTargets<'a> {
    pub threshold_db: Option<&'a [f32]>,
    pub output_db: Option<&'a [f32]>,
    pub release_ms: Option<&'a [f32]>,
    /// Boolean targets, already timed by the format adapter (0 = wet, 1 = bypass).
    pub bypass: Option<&'a [f32]>,
}

impl<'a> ControlTargets<'a> {
    fn segment(self, start: usize, n: usize) -> Self {
        Self {
            threshold_db: self.threshold_db.map(|v| &v[start..start + n]),
            output_db: self.output_db.map(|v| &v[start..start + n]),
            release_ms: self.release_ms.map(|v| &v[start..start + n]),
            bypass: self.bypass.map(|v| &v[start..start + n]),
        }
    }
}

pub struct Limiter {
    sample_rate: f32,
    settings: Settings,
    lookahead: usize,
    latency: usize,
    /// Detector input scale: the true-peak margin, or 1.0 in sample-peak mode.
    detect_scale: f32,
    detectors: [TruePeak; MAX_CHANNELS],
    /// Per channel: history driven samples from earlier chunks, then the current chunk. The history
    /// covers both the detector window and the latency, so the delayed audio is a contiguous read.
    driven: [Vec<f32>; MAX_CHANNELS],
    /// The input as received, laid out like `driven`, for the bypass path.
    dry: [Vec<f32>; MAX_CHANNELS],
    /// Active history, independent of the capacity reserved for the longest look-ahead.
    history: usize,
    /// Per-frame scratch: the drive ramp, then the output gain.
    work: Vec<f32>,
    /// Per channel and frame: peak, then required reduction (dB), then gain.
    gains: [Vec<f32>; MAX_CHANNELS],
    /// Per-frame processed share during a bypass crossfade.
    mix: Vec<f32>,
    wet: Smoothed,
    /// Short hold of the louder channel, for the period tracker: the look-ahead window plus EDGE
    /// on both sides of each peak.
    hold: SlidingMax,
    hold_len: usize,
    /// Hold per channel: the short hold, stretched by one period while the louder channel's peaks
    /// are periodic and Adaptive Release is on.
    period_hold: [SlidingMax; MAX_CHANNELS],
    period: PeriodTracker,
    /// Smooth attack per channel.
    boxes: [[BoxFilter; 2]; MAX_CHANNELS],
    /// Keeps each channel's smoothed gain under each sample's limit.
    projection: [Projection; MAX_CHANNELS],
    /// Reduction applied per channel (dB).
    fast_db: [f64; MAX_CHANNELS],
    fast_coef: f64,
    drive: GainSmoother,
    /// Drive gain from the settings, before the guard's trim.
    drive_gain: f32,
    guard: Guard,
    /// Guard trim (dB) currently in the drive target.
    guard_applied: f32,
    output: GainSmoother,
    level_match: LevelMatch,
    input_peak: [f32; MAX_CHANNELS],
    output_peak: [f32; MAX_CHANNELS],
    min_gain: f32,
}

impl Limiter {
    /// Allocates every buffer for `MAX_LOOKAHEAD_MS` at `sample_rate`. Do not call on the audio thread.
    pub fn new(sample_rate: f32, settings: Settings) -> Self {
        let max_look = (MAX_LOOKAHEAD_MS * 0.001 * sample_rate).ceil() as usize + 1;
        let max_hold = max_look + 2 * EDGE + 1;
        let history = (max_look + EDGE + truepeak::DELAY).max(TAPS);
        let max_period = (PERIOD_MAX_MS * 0.001 * sample_rate) as u32;
        let smooth = time_coef(PARAM_SMOOTH_MS, sample_rate);
        let mut limiter = Self {
            sample_rate,
            settings,
            lookahead: 0,
            latency: 0,
            detect_scale: 1.0,
            detectors: [TruePeak::new(), TruePeak::new()],
            driven: [vec![0.0; history + CHUNK], vec![0.0; history + CHUNK]],
            dry: [vec![0.0; history + CHUNK], vec![0.0; history + CHUNK]],
            history,
            work: vec![0.0; CHUNK],
            gains: [vec![0.0; CHUNK], vec![0.0; CHUNK]],
            mix: vec![1.0; CHUNK],
            wet: Smoothed { value: 1.0, target: 1.0, coef: smooth },
            hold: SlidingMax::new(max_hold),
            hold_len: 1,
            period_hold: [SlidingMax::new(max_hold + STEADY_PERIODS * max_period as usize), SlidingMax::new(max_hold + STEADY_PERIODS * max_period as usize)],
            period: PeriodTracker {
                since: 0,
                reference: 0.0,
                fall: TOUCH_DB / max_period.max(1) as f32,
                intervals: [0; 2],
                touching: false,
                has_peak: false,
                steady: 0,
                level: 0.0,
                min: (PERIOD_MIN_MS * 0.001 * sample_rate) as u32,
                max: max_period,
            },
            boxes: [[BoxFilter::new(max_look, CHUNK), BoxFilter::new(max_look, CHUNK)], [BoxFilter::new(max_look, CHUNK), BoxFilter::new(max_look, CHUNK)]],
            projection: [Projection::new(max_look + EDGE, PROJECTION, CHUNK), Projection::new(max_look + EDGE, PROJECTION, CHUNK)],
            fast_db: [0.0; MAX_CHANNELS],
            fast_coef: 0.0,
            drive: GainSmoother { value: 1.0, target: 1.0, coef: smooth },
            drive_gain: 1.0,
            guard: Guard::new(sample_rate),
            guard_applied: 0.0,
            output: GainSmoother { value: 1.0, target: 1.0, coef: smooth },
            level_match: LevelMatch::new(sample_rate),
            input_peak: [0.0; MAX_CHANNELS],
            output_peak: [0.0; MAX_CHANNELS],
            min_gain: 1.0,
        };
        limiter.configure(settings);
        limiter.drive.value = f64::from(limiter.drive.target);
        limiter.output.value = f64::from(limiter.output.target);
        limiter.wet.value = limiter.wet.target;
        limiter
    }

    /// Prime a fresh instance from queued antecedents before its first audio buffer.
    /// Absent lanes keep construction state. Never use this for an active ramp or reset.
    pub fn initialize_control_history(&mut self, threshold_db: Option<f32>, output_db: Option<f32>, bypass: Option<bool>) {
        if let Some(value) = threshold_db { self.drive.value = f64::from(fastmath::parameter_gain(-value)); }
        if let Some(value) = output_db { self.output.value = f64::from(fastmath::parameter_gain(value)); }
        if let Some(value) = bypass { self.wet.value = if value { 0.0 } else { 1.0 }; }
    }

    /// Samples of delay the host must compensate.
    pub fn latency(&self) -> usize {
        self.latency
    }

    /// Apply new settings. Returns true when the latency changed (the host must be told).
    /// Allocation-free, so it is safe on the audio thread.
    pub fn set(&mut self, settings: Settings) -> bool {
        if settings == self.settings {
            return false;
        }
        let old = self.latency;
        self.configure(settings);
        self.latency != old
    }

    fn configure(&mut self, s: Settings) {
        let sr = self.sample_rate;
        let lookahead = lookahead_samples(sr, s.lookahead_ms);
        if lookahead != self.lookahead {
            self.lookahead = lookahead;
            self.latency = latency_samples(sr, s.lookahead_ms);
            // Retain only the samples the detector and current delay can read. Buffers still
            // have maximum capacity, so changing look-ahead never allocates on the audio thread.
            self.history = self.latency.max(TAPS);
            // Cascaded boxes of lengths a and b span a + b - 1 = lookahead samples.
            let first = (lookahead + 2) / 2;
            for boxes in self.boxes.iter_mut() {
                boxes[0].configure(first);
                boxes[1].configure(lookahead + 1 - first);
            }
            // The gain stage spans look-ahead + 2 samples: the projection's latency, then the boxes'
            // (about half the look-ahead), and the rest is the hold's half-width, centred on it.
            let span = lookahead + EDGE - 1;
            let k = PROJECTION.min(span);
            let bound_delay = span - (k - 1);
            for projection in self.projection.iter_mut() {
                projection.configure(bound_delay, k);
            }
            self.hold_len = 2 * bound_delay.saturating_sub(lookahead / 2) + 1;
            self.hold.configure(self.hold_len);
            self.reset();
        }
        if !s.adaptive_release {
            for hold in self.period_hold.iter_mut() {
                hold.set_len(self.hold_len);
            }
        }
        self.detect_scale = if s.true_peak { db_to_gain(TRUE_PEAK_MARGIN_DB) } else { 1.0 };
        self.fast_coef = release_coefficient(s.release_ms, sr);
        self.drive_gain = fastmath::parameter_gain(-s.threshold_db);
        self.drive.target = self.drive_gain * db_to_gain(-self.guard_applied);
        self.output.target = fastmath::parameter_gain(s.output_db);
        self.wet.target = if s.bypass { 0.0 } else { 1.0 };
        if !s.level_match || s.delta {
            self.level_match.disable();
        }
        self.settings = s;
    }

    /// Clear all signal state (transport jumps, bypass, look-ahead change).
    pub fn reset(&mut self) {
        self.detectors.iter_mut().for_each(TruePeak::reset);
        self.driven.iter_mut().for_each(|d| d.fill(0.0));
        self.dry.iter_mut().for_each(|d| d.fill(0.0));
        self.boxes.iter_mut().flatten().for_each(BoxFilter::reset);
        self.projection.iter_mut().for_each(Projection::reset);
        self.hold.reset();
        for hold in self.period_hold.iter_mut() {
            hold.configure(self.hold_len);
        }
        self.period.reset();
        self.fast_db = [0.0; MAX_CHANNELS];
        self.guard.reset();
        self.guard_applied = 0.0;
        self.drive.target = self.drive_gain;
        self.level_match.reset();
    }

    /// Process 1 or 2 channels in place. All channels must have the same length.
    pub fn process(&mut self, channels: &mut [&mut [f32]]) {
        self.process_inner::<false, false>(channels, ControlTargets::default());
    }

    pub fn process_control_targets(&mut self, channels: &mut [&mut [f32]], controls: ControlTargets<'_>) {
        if let Some(first) = channels.first() {
            for lane in [controls.threshold_db, controls.output_db, controls.release_ms, controls.bypass].into_iter().flatten() {
                assert_eq!(lane.len(), first.len());
            }
        }
        if controls.release_ms.is_some() {
            self.process_inner::<true, true>(channels, controls);
        } else {
            self.process_inner::<true, false>(channels, controls);
        }
    }

    fn process_inner<const AUTOMATED: bool, const RELEASE_LANE: bool>(&mut self, channels: &mut [&mut [f32]], controls: ControlTargets<'_>) {
        let n_ch = channels.len().min(MAX_CHANNELS);
        if n_ch == 0 {
            return;
        }
        let frames = channels[0].len();
        self.input_peak = [0.0; MAX_CHANNELS];
        self.output_peak = [0.0; MAX_CHANNELS];
        self.min_gain = 1.0;
        let mut start = 0;
        while start < frames {
            let n = (frames - start).min(CHUNK);
            let targets = if AUTOMATED { controls.segment(start, n) } else { ControlTargets::default() };
            self.process_chunk::<AUTOMATED, RELEASE_LANE>(&mut channels[..n_ch], start, n, targets);
            start += n;
        }
    }

    /// Levels of the last `process` call.
    pub fn meters(&self) -> Meters {
        Meters {
            input_peak: self.input_peak,
            output_peak: self.output_peak,
            reduction_db: -20.0 * self.min_gain.max(1e-9).log10(),
            guard_db: self.guard_applied,
        }
    }

    fn process_chunk<const AUTOMATED: bool, const RELEASE_LANE: bool>(&mut self, channels: &mut [&mut [f32]], start: usize, n: usize, controls: ControlTargets<'_>) {
        let Self { driven, dry, detectors, work, gains, mix, history, .. } = self;
        let history = *history;
        let work = &mut work[..n];
        let mix = &mut mix[..n];

        // 1. Drive into the contiguous detector buffer (and meter the input as received).
        // The drive ramp first (serial smoother), then one tight loop per channel.
        // The guard's trim changes only at its block starts (see `Guard`).
        let pos = self.guard.pos;
        let mut i = 0;
        while i < n {
            let t = pos + i as u64;
            if t % GUARD_BLOCK == 0 {
                let trim = self.guard.trim_for(t);
                if trim != self.guard_applied {
                    self.guard_applied = trim;
                    self.drive.target = self.drive_gain * db_to_gain(-trim);
                }
            }
            // Up to the next guard block start.
            let end = (i + (GUARD_BLOCK - t % GUARD_BLOCK) as usize).min(n);
            if let Some(threshold_db) = controls.threshold_db.filter(|_| AUTOMATED) {
                // Guard trim is constant until the next fixed guard boundary.
                let trim_gain = db_to_gain(-self.guard_applied);
                work[i..end].copy_from_slice(&threshold_db[i..end]);
                fastmath::parameter_gains(&mut work[i..end], -1.0);
                for (out, &threshold) in work[i..end].iter_mut().zip(&threshold_db[i..end]) {
                    if threshold != self.settings.threshold_db {
                        self.drive_gain = *out;
                        self.drive.target = self.drive_gain * trim_gain;
                        self.settings.threshold_db = threshold;
                    }
                    self.drive.fill(std::slice::from_mut(out));
                }
            } else {
                self.drive.fill(&mut work[i..end]);
            }
            i = end;
        }
        for (((ch, buf), plain), peak) in channels.iter().zip(driven.iter_mut()).zip(dry.iter_mut()).zip(self.input_peak.iter_mut()) {
            let p = drive_with_peak(&ch[start..start + n], work,
                &mut buf[history..history + n], *peak);
            plain[history..history + n].copy_from_slice(&ch[start..start + n]);
            *peak = p;
        }

        // 2. Peak per channel and frame.
        let n_ch = channels.len();
        for ((buf, det), peaks) in driven.iter().zip(detectors.iter_mut()).zip(gains.iter_mut()).take(n_ch) {
            let peaks = &mut peaks[..n];
            peaks.fill(0.0);
            let buf = &buf[history - TAPS..history + n];
            if self.settings.true_peak {
                // Only peaks that can need reduction matter; quieter windows may skip interpolation.
                det.detect(buf, peaks, 1.0 / self.detect_scale);
            } else {
                for (peak, x) in peaks.iter_mut().zip(&buf[TAPS - truepeak::DELAY..]) {
                    *peak = peak.max(x.abs());
                }
            }
        }

        // 3. Required reduction in dB (0 at or below the 0 dBFS ceiling).
        // Each sample's own limit (linear), for the projection.
        for (g, projection) in gains.iter_mut().zip(self.projection.iter_mut()).take(n_ch) {
            fastmath::reduction_db(&mut g[..n], self.detect_scale);
            let bounds = projection.bounds_slot(n);
            bounds.copy_from_slice(&g[..n]);
            fastmath::gain_of_reduction(bounds, 0.0);
        }

        // 4. Hold, then the release; gains become the reduction to apply (dB).
        // The period tracker reads the louder channel (the hold of the max equals the max of the
        // holds). With Adaptive Release off the per-channel holds stay short.
        let adaptive = self.settings.adaptive_release;
        let limit = self.settings.max_reduction_db;
        let stereo = n_ch == 2;
        // At rest (no reduction held, attack windows at unity) a chunk that needs no reduction
        // leaves every window holding only zeros: skip the per-sample stages, same result.
        let at_rest = self.fast_db[..n_ch].iter().all(|&f| f == 0.0)
            && gains[..n_ch].iter().all(|g| g[..n].iter().all(|&v| v == 0.0))
            && self.hold.at_rest() && self.period_hold[..n_ch].iter().all(SlidingMax::at_rest)
            && self.boxes[..n_ch].iter_mut().flatten().all(|b| b.settle_at_unity())
            && self.projection[..n_ch].iter().all(Projection::at_rest);
        let mut coef = self.fast_coef;
        let mut release_values = [0.0; CHUNK];
        if RELEASE_LANE {
            // Complete the same scalar conversions before entering the state-heavy envelope loop.
            let release = controls.release_ms.expect("release lane");
            let mut previous_ms = self.settings.release_ms;
            if at_rest {
                // Zero release state and held reduction stay zero for every coefficient in [0,1].
                // Only the final setting/coefficient can affect a later active chunk.
                let last = release[n - 1];
                if last != previous_ms {
                    coef = release_coefficient(last, self.sample_rate);
                    previous_ms = last;
                }
            } else {
                release_coefficients(release, self.sample_rate, &mut release_values[..n]);
                coef = release_values[n - 1];
                previous_ms = release[n - 1];
            }
            self.fast_coef = coef;
            self.settings.release_ms = previous_ms;
        }
        if at_rest {
            if adaptive {
                self.period.skip(n);
            }
            self.guard.push_rest(pos, n, limit);
        }
        // State in locals and plain slices: the loop keeps them in registers, with no bounds checks.
        let [g0, g1] = gains;
        let (left, right) = (&mut g0[..n], &mut g1[..n]);
        let [hold0, hold1] = &mut self.period_hold;
        let [mut fast0, mut fast1] = self.fast_db;
        for (index, ((l, r), reduced)) in left.iter_mut().zip(right.iter_mut()).zip(work.iter_mut()).take(if at_rest { 0 } else { n }).enumerate() {
            if RELEASE_LANE { coef = release_values[index]; }
            let (in_l, in_r) = (*l, if stereo { *r } else { 0.0 });
            let louder = self.hold.push(in_l.max(in_r));
            if adaptive {
                if let Some(extra) = self.period.update(louder) {
                    hold0.set_len(self.hold_len + extra);
                    hold1.set_len(self.hold_len + extra);
                }
            }
            fast0 = f64::from(hold0.push(in_l)).max(fast0 * coef);
            if fast0 < f64::from(REST_DB) {
                fast0 = 0.0;
            }
            *l = fast0 as f32;
            let mut reduction = fast0;
            if stereo {
                fast1 = f64::from(hold1.push(in_r)).max(fast1 * coef);
                if fast1 < f64::from(REST_DB) {
                    fast1 = 0.0;
                }
                *r = fast1 as f32;
                reduction = reduction.max(fast1);
            }
            *reduced = reduction as f32;
        }
        self.fast_db = [fast0, fast1];

        if !at_rest {
            self.guard.push_block(pos, work, limit);
        }

        // 5. dB to linear gain.
        for g in gains.iter_mut().take(n_ch).filter(|_| !at_rest) {
            fastmath::gain_of_reduction(&mut g[..n], 0.0);
        }

        // 6. Smooth attack, output gain, apply to the delayed audio.
        let mut min_gain = self.min_gain;
        let delta = self.settings.delta;
        if let Some(output_db) = controls.output_db.filter(|_| AUTOMATED) {
            let mut previous_db = self.settings.output_db;
            work.copy_from_slice(output_db);
            fastmath::parameter_gains(work, 1.0);
            for (out, &db) in work.iter_mut().zip(output_db) {
                if db != previous_db {
                    self.output.target = *out;
                    previous_db = db;
                }
                self.output.fill(std::slice::from_mut(out));
            }
            self.settings.output_db = previous_db;
        } else {
            self.output.fill(work);
        }
        let shape = |limited: f32, output: f32| if delta { limited - 1.0 } else { limited } * output;
        for ((g, [first, second]), projection) in gains.iter_mut().zip(self.boxes.iter_mut()).zip(self.projection.iter_mut()).take(n_ch) {
            let g = &mut g[..n];
            let channel_rest = at_rest || (g.iter().all(|&v| v == 1.0)
                && first.is_exact_unity() && second.is_exact_unity()
                && projection.at_rest() && projection.bounds_slot(n).iter().all(|&v| v == 1.0));
            if channel_rest {
                for (v, &output) in g.iter_mut().zip(work.iter()) {
                    *v = if delta { 0.0 } else { output };
                }
                continue;
            }
            first.process(g);
            second.process(g);
            projection.process(g);
            for (v, &output) in g.iter_mut().zip(work.iter()) {
                min_gain = min_gain.min(*v);
                *v = shape(*v, output);
            }
        }
        self.min_gain = min_gain;
        let delayed = history - self.latency;

        // Compare corresponding delayed samples. Energy windows and gain ramps continue across
        // chunks, so changing a host's block size does not change the monitored audio.
        if self.settings.level_match && !delta {
            self.level_match.apply(gains, dry, driven, delayed, n, stereo);
        }
        // Bypass: crossfade between the processed and the equally delayed input.
        let bypass = controls.bypass.filter(|_| AUTOMATED);
        let fading = bypass.is_some() || self.wet.value != 1.0 || self.wet.target != 1.0;
        if let Some(bypass) = bypass {
            for (m, &value) in mix.iter_mut().zip(bypass) {
                self.wet.target = if value >= 0.5 { 0.0 } else { 1.0 };
                *m = self.wet.next();
                if (self.wet.value - self.wet.target).abs() < 1e-4 {
                    self.wet.value = self.wet.target;
                    *m = self.wet.target;
                }
            }
            self.settings.bypass = bypass[n - 1] >= 0.5;
        } else if fading {
            for m in mix.iter_mut() {
                *m = self.wet.next();
                if (self.wet.value - self.wet.target).abs() < 1e-4 {
                    self.wet.value = self.wet.target;
                    *m = self.wet.target;
                }
            }
        }
        for ((((ch, buf), plain), peak), g) in channels.iter_mut().zip(driven.iter()).zip(dry.iter()).zip(self.output_peak.iter_mut()).zip(gains.iter()) {
            let mut p = *peak;
            let out = &mut ch[start..start + n];
            let g = &g[..n];
            if delta || fading {
                for (i, ((o, &x), &gain)) in out.iter_mut().zip(&buf[delayed..delayed + n]).zip(g).enumerate() {
                    let mut wet = x * gain;
                    if delta {
                        // Clip only the removed signal. Bypass always receives the delayed dry input.
                        let ceiling = if let Some(output_db) = controls.output_db.filter(|_| AUTOMATED) {
                            fastmath::parameter_gain(output_db[i])
                        } else { self.output.target };
                        wet = wet.clamp(-ceiling, ceiling);
                    }
                    *o = if fading { wet * mix[i] + plain[delayed + i] * (1.0 - mix[i]) } else { wet };
                    p = p.max(o.abs());
                }
            } else {
                for ((o, &x), &gain) in out.iter_mut().zip(&buf[delayed..delayed + n]).zip(g.iter()) {
                    *o = x * gain;
                    p = p.max(o.abs());
                }
            }
            *peak = p;
        }

        // 7. Keep the last history samples for the next chunk.
        for buf in driven.iter_mut().take(channels.len()) {
            buf.copy_within(n..n + history, 0);
        }
        for buf in dry.iter_mut().take(channels.len()) {
            buf.copy_within(n..n + history, 0);
        }
        self.guard.pos += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_time_constant_stays_accurate_at_high_sample_rates() {
        let sample_rate = 192000.0;
        let release_ms = 944.66046;
        let settings = Settings {
            output_db: 0.0, release_ms, lookahead_ms: 0.05,
            true_peak: false, adaptive_release: false, ..Settings::default()
        };
        let mut limiter = Limiter::new(sample_rate, settings);
        let elapsed = (release_ms * 0.001 * sample_rate).round() as usize;
        let probe = elapsed + limiter.latency();
        let mut input = vec![0.125; probe + 1];
        input[0] = 4.0;
        limiter.process(&mut [&mut input]);
        let reduction = 20.0 * (0.125 / f64::from(input[probe])).log10();
        let expected = 20.0 * 4.0f64.log10()
            * (-1000.0 * elapsed as f64 / (f64::from(release_ms) * f64::from(sample_rate))).exp();
        // The short hold and attack affect the probe by less than 0.001 dB. Rounded f32
        // recurrence accumulates about 0.024 dB here, well beyond that timing allowance.
        assert!((reduction - expected).abs() < 0.001,
            "release reduction {reduction} dB, expected {expected} dB after {elapsed} samples");
    }


    #[test]
    fn sample_peak_never_exceeds_ceiling() {
        let settings = Settings { threshold_db: -18.0, output_db: 0.0, true_peak: false, ..Settings::default() };
        let mut limiter = Limiter::new(48000.0, settings);
        let mut rng = fastrand::Rng::with_seed(1);
        let mut left: Vec<f32> = (0..96000).map(|i| (rng.f32() * 2.0 - 1.0) * if i % 9000 < 300 { 1.0 } else { 0.2 }).collect();
        let mut right: Vec<f32> = left.iter().map(|x| -x * 0.7).collect();
        for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)) {
            limiter.process(&mut [l, r]);
        }
        let peak = left.iter().chain(&right).fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak <= 1.0 + 1e-5, "peak {peak}");
        assert!(peak > 0.9, "limiter should reach the ceiling, peak {peak}");
    }

    /// The guard must pull a sustained heavy reduction down to its limit, the same for any block size.
    #[test]
    fn guard_holds_the_average_reduction_at_its_limit() {
        let settings = Settings { threshold_db: -24.0, max_reduction_db: 6.0, ..Settings::default() };
        let mut rng = fastrand::Rng::with_seed(3);
        let input: Vec<f32> = (0..48000 * 12).map(|_| (rng.f32() * 2.0 - 1.0) * 0.3).collect();
        let run = |block: usize| {
            let mut limiter = Limiter::new(48000.0, settings);
            let (mut l, mut r) = (input.clone(), input.clone());
            for (a, b) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
                limiter.process(&mut [a, b]);
            }
            (l, limiter.meters().guard_db)
        };
        let (out, trim) = run(512);
        assert!(trim > 8.0, "guard trim {trim} dB");
        // Average reduction over the last 2 s, from the output level against the driven input.
        let tail = 48000 * 10..48000 * 12;
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let applied = 20.0 * (rms(&input[tail.clone()]) * db_to_gain(24.0 - trim) / rms(&out[tail.clone()])).log10() - 1.0;
        assert!((applied - 6.0).abs() < 2.5, "average reduction {applied} dB");
        assert_eq!(run(37).0, out, "block size changed the output");
    }

    /// A full-scale sine at fs/4 with 45 degrees phase has samples at -3 dB and its true peak at 0 dB.
    #[test]
    fn true_peak_meter_reads_inter_sample_peaks() {
        let x: Vec<f32> = (0..4800).map(|i| (std::f32::consts::FRAC_PI_2 * i as f32 + std::f32::consts::FRAC_PI_4).sin()).collect();
        let tp = TruePeakMeter::default().process(&[&x[..], &x[..]], 0.1);
        assert!((20.0 * tp.log10()).abs() < 0.15, "true peak {} dB", 20.0 * tp.log10());

        // Reopening must use current history, including after a partial history block.
        for gap in [TAPS - 1, CHUNK + 1] {
            let (mut reference, mut resumed) = (TruePeakMeter::default(), TruePeakMeter::default());
            let warm = [&x[..23], &x[..23]];
            reference.process(&warm, 0.1);
            resumed.process(&warm, 0.1);
            let end = 23 + gap;
            let hidden = [&x[23..end], &x[23..end]];
            reference.process(&hidden, f32::INFINITY);
            resumed.advance(&hidden);
            for i in end..end + 2 * TAPS {
                let frame = [&x[i..i + 1], &x[i..i + 1]];
                assert_eq!(resumed.process(&frame, 0.1).to_bits(), reference.process(&frame, 0.1).to_bits(), "meter resumed with stale history");
            }
        }
    }

    /// Delta monitoring: silence when nothing is limited, and never above the ceiling.
    #[test]
    fn delta_is_what_the_limiter_removes() {
        let quiet: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.05).sin() * 0.25).collect();
        let loud: Vec<f32> = quiet.iter().map(|x| x * 4.0).collect();
        for (input, drive, expect_sound) in [(&quiet, 0.0, false), (&loud, -12.0, true)] {
            let settings = Settings { threshold_db: drive, output_db: -1.0, delta: true, ..Settings::default() };
            let mut limiter = Limiter::new(48000.0, settings);
            let (mut l, mut r) = (input.clone(), input.clone());
            limiter.process(&mut [&mut l, &mut r]);
            let peak = l.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak <= db_to_gain(-1.0) + 1e-6, "delta above the ceiling: {peak}");
            assert_eq!(peak > 0.01, expect_sound, "delta peak {peak}");
        }
    }

    /// Bypassed, the output is the input delayed by the reported latency.
    #[test]
    fn bypass_passes_the_input_through_delayed() {
        let settings = Settings { threshold_db: -12.0, bypass: true, ..Settings::default() };
        let mut rng = fastrand::Rng::with_seed(9);
        let input: Vec<f32> = (0..20000).map(|_| rng.f32() * 2.0 - 1.0).collect();
        for state in [settings, Settings { delta: true, output_db: -6.0, ..settings }] {
            let mut limiter = Limiter::new(48000.0, state);
            let (mut l, mut r) = (input.clone(), input.clone());
            for (a, b) in l.chunks_mut(300).zip(r.chunks_mut(300)) {
                limiter.process(&mut [a, b]);
            }
            let lat = limiter.latency();
            for i in lat..input.len() {
                assert_eq!(l[i], input[i - lat], "sample {i}");
            }
        }
    }

    /// Level matching brings a driven, limited signal back to the input's RMS.
    #[test]
    fn level_match_plays_at_the_input_level() {
        let sr = 48000.0;
        let settings = Settings { threshold_db: -12.0, output_db: -1.0, level_match: true, ..Settings::default() };
        let mut limiter = Limiter::new(sr, settings);
        // A tone with a slow swell, so the limiter works unevenly.
        let input: Vec<f32> = (0..8 * 48000).map(|i| {
            let t = i as f32 / sr;
            0.3 * (1.0 + 0.5 * (std::f32::consts::TAU * 0.5 * t).sin()) * (std::f32::consts::TAU * 220.0 * t).sin()
        }).collect();
        let (mut left, mut right) = (input.clone(), input.clone());
        for (l, r) in left.chunks_mut(480).zip(right.chunks_mut(480)) {
            limiter.process(&mut [l, r]);
        }
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let tail = 6 * 48000;
        let difference = 20.0 * (rms(&left[tail..]) / rms(&input[tail..])).log10();
        assert!(difference.abs() < 0.5, "matched output is {difference:.2} dB from the input");
        for block in [17, 1025] {
            limiter.reset();
            let (mut other_left, mut other_right) = (input.clone(), input.clone());
            for (l, r) in other_left.chunks_mut(block).zip(other_right.chunks_mut(block)) {
                limiter.process(&mut [l, r]);
            }
            assert!(other_left == left && other_right == right, "Match changed with block size {block}");
        }
        // At unity drive and output, compare the same delayed samples: Match must not
        // introduce gain modulation when the limiter does no work.
        let mut unity = Limiter::new(sr, Settings { output_db: 0.0, level_match: true, ..Settings::default() });
        let latency = unity.latency();
        let mut unprocessed = input.clone();
        for chunk in unprocessed.chunks_mut(127) {
            unity.process(&mut [chunk]);
        }
        assert!(unprocessed[latency..] == input[..input.len() - latency], "Match changed unity output");
    }

    #[test]
    fn automation_follows_sample_time() {
        let input: Vec<f32> = (0..96000).map(|i| (0.5 * (std::f64::consts::TAU * 50.0 * i as f64 / 48000.0).sin()) as f32).collect();
        let render = |blocks: &[usize]| {
            let mut settings = Settings { threshold_db: -12.0, ..Settings::default() };
            let mut limiter = Limiter::new(48000.0, settings);
            let (mut left, mut right) = (input.clone(), input.clone());
            let events = [117, 20701, 60013, 70000, 80000, 85007];
            let (mut pos, mut block, mut event) = (0, 0, 0);
            while pos < input.len() {
                if event < events.len() && pos == events[event] {
                    match event {
                        0 | 2 => settings.threshold_db = -18.0,
                        1 => settings.threshold_db = -6.0,
                        3 => settings.bypass = true,
                        4 => settings.bypass = false,
                        _ => { settings.threshold_db = -17.999998; settings.output_db = -0.999997; }
                    }
                    limiter.set(settings);
                    event += 1;
                }
                let mut end = (pos + blocks[block % blocks.len()]).min(input.len());
                if event < events.len() { end = end.min(events[event]); }
                limiter.process(&mut [&mut left[pos..end], &mut right[pos..end]]);
                pos = end;
                block += 1;
            }
            (left, right)
        };
        let expected = render(&[17]);
        for blocks in [&[512][..], &[3, 127, 17, 1025, 64][..]] {
            assert!(render(blocks) == expected, "automation changed with blocks {blocks:?}");
        }
        // A complete bypass gesture inside one block must survive batching.
        let settings = Settings { threshold_db: -12.0, ..Settings::default() };
        let mut bypass = vec![0.0; 4096];
        bypass[117..323].fill(1.0);
        let mut expected = input[..bypass.len()].to_vec();
        let mut reference = Limiter::new(48000.0, settings);
        for (sample, &value) in expected.iter_mut().zip(&bypass) {
            reference.set(Settings { bypass: value >= 0.5, ..settings });
            reference.process(&mut [std::slice::from_mut(sample)]);
        }
        for block in [512, 1025] {
            let mut actual = input[..bypass.len()].to_vec();
            let mut limiter = Limiter::new(48000.0, settings);
            for (audio, targets) in actual.chunks_mut(block).zip(bypass.chunks(block)) {
                limiter.process_control_targets(&mut [audio], ControlTargets { bypass: Some(targets), ..ControlTargets::default() });
            }
            assert_eq!(actual, expected, "batched Bypass changed with block size {block}");
        }
    }


    #[test]
    fn moving_output_keeps_its_smoothing_time() {
        let sample_rate = 48000.0;
        let coef = f64::from(time_coef(PARAM_SMOOTH_MS, sample_rate));
        for hold in [1, 4] {
            let mut settings = Settings { output_db: -6.0, true_peak: false, ..Settings::default() };
            let mut limiter = Limiter::new(sample_rate, settings);
            let mut expected_gain = f64::from(db_to_gain(settings.output_db));
            let mut worst = 0.0_f64;
            for frame in 0..96000 {
                if frame % hold == 0 {
                    settings.output_db = -6.0 + 3.0 * (std::f64::consts::TAU * frame as f64 / 48000.0).sin() as f32;
                }
                let target = f64::from(db_to_gain(settings.output_db));
                expected_gain = target + (expected_gain - target) * coef;
                limiter.set(settings);
                let mut audio = [0.125];
                limiter.process(&mut [&mut audio]);
                if frame >= 48000 {
                    worst = worst.max((f64::from(audio[0]) - 0.125 * expected_gain).abs());
                }
            }
            assert!(worst < 1e-7, "moving output bypassed smoothing with {hold}-sample targets: {worst}");
        }
    }

    #[test]
    fn automated_gain_reaches_static_gain() {
        let initial = Settings { output_db: 0.0, ..Settings::default() };
        let target = Settings { threshold_db: -12.0, output_db: -6.0, ..initial };
        let mut changing = Limiter::new(48000.0, initial);
        changing.process(&mut [&mut [0.001; 512]]);
        changing.set(target);
        let mut actual = vec![0.001; 48000];
        changing.process(&mut [&mut actual]);
        let mut constant = Limiter::new(48000.0, target);
        let mut expected = vec![0.001; actual.len()];
        constant.process(&mut [&mut expected]);
        assert!(actual[24000..] == expected[24000..], "automated gain never reached the requested static gain");
    }

    /// The period hold must bridge the peaks of a steady bass tone: constant gain, no ripple.
    #[test]
    fn steady_bass_gets_constant_gain() {
        let sr = 48000.0;
        let settings = Settings { threshold_db: -12.0, output_db: 0.0, true_peak: false, ..Settings::default() };
        let mut limiter = Limiter::new(sr, settings);
        let input: Vec<f32> = (0..96000).map(|i| (std::f32::consts::TAU * 50.0 * i as f32 / sr).sin()).collect();
        let (mut left, mut right) = (input.clone(), input.clone());
        for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)) {
            limiter.process(&mut [l, r]);
        }
        let drive = db_to_gain(12.0);
        let lat = limiter.latency();
        let gains: Vec<f32> = (48000..96000).filter(|&i| input[i - lat].abs() > 0.5).map(|i| left[i] / (input[i - lat] * drive)).collect();
        let (lo, hi) = gains.iter().fold((f32::MAX, 0.0f32), |(lo, hi), g| (lo.min(*g), hi.max(*g)));
        assert!(20.0 * (hi / lo).log10() < 0.01, "gain ripple {} dB", 20.0 * (hi / lo).log10());
    }

    #[test]
    fn bass_attack_does_not_depend_on_leading_silence() {
        let sr = 48000.0;
        let settings = Settings { threshold_db: -12.0, output_db: -1.0, ..Settings::default() };
        let input: Vec<f32> = (0..14400).map(|i| {
            let t = i as f64 / sr as f64;
            (0.5 * (std::f64::consts::TAU * 30.0 * t).cos()
                * (t / 0.0002).min(1.0) * ((0.3 - t) / 0.002).min(1.0)) as f32
        }).collect();
        let render = |limiter: &mut Limiter, prefix: usize| {
            let delay = limiter.latency();
            let mut left = vec![0.0; prefix + input.len() + delay];
            left[prefix..prefix + input.len()].copy_from_slice(&input);
            let mut right = left.clone();
            limiter.process(&mut [&mut left, &mut right]);
            left[prefix + delay..prefix + delay + input.len()].to_vec()
        };
        let mut limiter = Limiter::new(sr, settings);
        let expected = render(&mut limiter, 0);
        assert_eq!(render(&mut Limiter::new(sr, settings), 31), expected,
            "leading silence changed period acquisition");
        limiter.reset();
        assert_eq!(render(&mut limiter, 31), expected,
            "reset retained a previous peak");
    }
}
