//! BS.1770-4 / EBU R128 loudness meter: momentary (400 ms), short-term (3 s) and gated integrated.
//!
//! Energy is gathered in 10 ms steps for the momentary and short-term windows. Every 100 ms, a
//! complete 400 ms block feeds the gated integrated histogram. Memory stays fixed however long it runs.

const STEP_MS: f64 = 10.0;
const MOMENTARY_STEPS: usize = 40;
const SHORT_TERM_STEPS: usize = 300;
const GATING_STEPS: usize = 10;
const HIST_MIN_LUFS: f64 = -70.0;
const HIST_STEP_LU: f64 = 0.1;
const HIST_BINS: usize = 800;
const MAX_CHANNELS: usize = 2;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two K-weighting stages (high shelf, then RLB high-pass) for any sample rate.
fn k_weighting(fs: f64) -> [Biquad; 2] {
    let (f0, gain_db, q) = (1681.974450955533, 3.999843853973347, 0.7071752369554196);
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    let (f0, q) = (38.13547087602444, 0.5003270373238773);
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let a0 = 1.0 + k / q + k * k;
    let high_pass = Biquad { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0], z: [0.0; 2] };
    [shelf, high_pass]
}

/// Both channels through both K-weighting stages at once (left and right in the two f64 lanes);
/// returns the summed energy. SSE2 is part of the x86_64 baseline.
#[cfg(target_arch = "x86_64")]
fn stereo_sse2(filters: &mut [[Biquad; 2]; MAX_CHANNELS], left: &[f32], right: &[f32]) -> f64 {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is always available on x86_64; only register arithmetic and array loads.
    unsafe {
        let lanes = |s: usize, get: fn(&Biquad) -> f64| _mm_set_pd(get(&filters[1][s]), get(&filters[0][s]));
        let mut coef = [[_mm_setzero_pd(); 5]; 2];
        let mut z = [[_mm_setzero_pd(); 2]; 2];
        for s in 0..2 {
            coef[s] = [
                lanes(s, |f| f.b[0]),
                lanes(s, |f| f.b[1]),
                lanes(s, |f| f.b[2]),
                lanes(s, |f| f.a[0]),
                lanes(s, |f| f.a[1]),
            ];
            z[s] = [lanes(s, |f| f.z[0]), lanes(s, |f| f.z[1])];
        }
        let mut energy = _mm_setzero_pd();
        for (&l, &r) in left.iter().zip(right) {
            let mut x = _mm_set_pd(r as f64, l as f64);
            for s in 0..2 {
                let [b0, b1, b2, a1, a2] = coef[s];
                let y = _mm_add_pd(_mm_mul_pd(b0, x), z[s][0]);
                z[s][0] = _mm_add_pd(_mm_sub_pd(_mm_mul_pd(b1, x), _mm_mul_pd(a1, y)), z[s][1]);
                z[s][1] = _mm_sub_pd(_mm_mul_pd(b2, x), _mm_mul_pd(a2, y));
                x = y;
            }
            energy = _mm_add_pd(energy, _mm_mul_pd(x, x));
        }
        let mut out = [0.0f64; 2];
        for s in 0..2 {
            for k in 0..2 {
                _mm_storeu_pd(out.as_mut_ptr(), z[s][k]);
                filters[0][s].z[k] = out[0];
                filters[1][s].z[k] = out[1];
            }
        }
        _mm_storeu_pd(out.as_mut_ptr(), energy);
        out[0] + out[1]
    }
}

fn lufs(energy: f64) -> f32 {
    if energy > 0.0 { (-0.691 + 10.0 * energy.log10()) as f32 } else { f32::NEG_INFINITY }
}

pub struct LoudnessMeter {
    filters: [[Biquad; 2]; MAX_CHANNELS],
    gating_len: usize,
    step_len: usize,
    step_pos: usize,
    step_energy: f64,
    steps: [f64; SHORT_TERM_STEPS],
    step_index: usize,
    steps_seen: usize,
    hist: Vec<u32>,
    momentary: f32,
    short_term: f32,
    integrated: f32,
}

impl LoudnessMeter {
    /// Allocates the histogram. Do not call on the audio thread.
    pub fn new(sample_rate: f32) -> Self {
        let fs = sample_rate as f64;
        let k = k_weighting(fs);
        let gating_len = (fs * STEP_MS * GATING_STEPS as f64 / 1000.0).round() as usize;
        Self {
            filters: [k; MAX_CHANNELS],
            gating_len,
            step_len: gating_len / GATING_STEPS,
            step_pos: 0,
            step_energy: 0.0,
            steps: [0.0; SHORT_TERM_STEPS],
            step_index: 0,
            steps_seen: 0,
            hist: vec![0; HIST_BINS],
            momentary: f32::NEG_INFINITY,
            short_term: f32::NEG_INFINITY,
            integrated: f32::NEG_INFINITY,
        }
    }

    /// Clear every reading, including the integrated value.
    pub fn reset(&mut self) {
        for ch in &mut self.filters {
            for f in ch {
                f.z = [0.0; 2];
            }
        }
        self.step_len = self.gating_len / GATING_STEPS;
        self.step_pos = 0;
        self.step_energy = 0.0;
        self.steps = [0.0; SHORT_TERM_STEPS];
        self.step_index = 0;
        self.steps_seen = 0;
        self.hist.fill(0);
        self.momentary = f32::NEG_INFINITY;
        self.short_term = f32::NEG_INFINITY;
        self.integrated = f32::NEG_INFINITY;
    }

    pub fn momentary(&self) -> f32 {
        self.momentary
    }

    pub fn short_term(&self) -> f32 {
        self.short_term
    }

    pub fn integrated(&self) -> f32 {
        self.integrated
    }

    /// Measure 1 or 2 channels (left/right weights are 1.0).
    pub fn process<S: AsRef<[f32]>>(&mut self, channels: &[S]) {
        let n_ch = channels.len().min(MAX_CHANNELS);
        let frames = channels.first().map_or(0, |c| c.as_ref().len());
        let mut start = 0;
        while start < frames {
            // Work up to the next energy-step boundary, then update the sliding windows.
            let end = frames.min(start + self.step_len - self.step_pos);
            #[cfg(target_arch = "x86_64")]
            let energy = if n_ch == 2 {
                stereo_sse2(&mut self.filters, &channels[0].as_ref()[start..end], &channels[1].as_ref()[start..end])
            } else {
                self.weigh_scalar(channels, n_ch, start, end)
            };
            #[cfg(not(target_arch = "x86_64"))]
            let energy = self.weigh_scalar(channels, n_ch, start, end);
            self.step_energy += energy;
            self.step_pos += end - start;
            if self.step_pos == self.step_len {
                self.close_step();
            }
            start = end;
        }
    }

    fn weigh_scalar<S: AsRef<[f32]>>(&mut self, channels: &[S], n_ch: usize, start: usize, end: usize) -> f64 {
        let mut energy = 0.0;
        for (ch, filters) in self.filters.iter_mut().enumerate().take(n_ch) {
            let [a, b] = filters;
            for &x in &channels[ch].as_ref()[start..end] {
                let y = b.run(a.run(x as f64));
                energy += y * y;
            }
        }
        energy
    }

    fn mean_of_last(&self, count: usize) -> f64 {
        let count = count.min(self.steps_seen);
        let sum: f64 = (0..count).map(|k| self.steps[(self.step_index + SHORT_TERM_STEPS - 1 - k) % SHORT_TERM_STEPS]).sum();
        let frames_at = |steps: usize| (steps / GATING_STEPS) * self.gating_len + (steps % GATING_STEPS) * self.gating_len / GATING_STEPS;
        sum / (frames_at(self.steps_seen) - frames_at(self.steps_seen - count)) as f64
    }

    fn close_step(&mut self) {
        self.steps[self.step_index] = self.step_energy;
        self.step_index = (self.step_index + 1) % SHORT_TERM_STEPS;
        self.steps_seen += 1;
        // Distribute fractional 10 ms lengths inside the original 100 ms gate (e.g. at 22.05 kHz).
        let phase = self.steps_seen % GATING_STEPS;
        self.step_len = (phase + 1) * self.gating_len / GATING_STEPS - phase * self.gating_len / GATING_STEPS;
        self.step_pos = 0;
        self.step_energy = 0.0;

        let momentary_energy = self.mean_of_last(MOMENTARY_STEPS);
        self.short_term = lufs(self.mean_of_last(SHORT_TERM_STEPS));
        if self.steps_seen < MOMENTARY_STEPS {
            return;
        }
        self.momentary = lufs(momentary_energy);
        // BS.1770 integrated blocks retain their 75% overlap, independently of the display cadence.
        if self.steps_seen % GATING_STEPS != 0 {
            return;
        }
        let bin = ((self.momentary as f64 - HIST_MIN_LUFS) / HIST_STEP_LU).floor();
        if bin >= 0.0 {
            self.hist[(bin as usize).min(HIST_BINS - 1)] += 1;
            self.integrated = self.gated_integrated();
        }
    }

    /// Two-pass gating (absolute -70 LUFS, then relative -10 LU) over the histogram.
    fn gated_integrated(&self) -> f32 {
        let bin_energy = |i: usize| 10f64.powf((HIST_MIN_LUFS + (i as f64 + 0.5) * HIST_STEP_LU + 0.691) / 10.0);
        let mean_from = |first: usize| {
            let (mut sum, mut count) = (0.0, 0u64);
            for (i, &n) in self.hist.iter().enumerate().skip(first) {
                if n == 0 {
                    continue;
                }
                sum += n as f64 * bin_energy(i);
                count += n as u64;
            }
            if count > 0 { sum / count as f64 } else { 0.0 }
        };
        let relative_gate = lufs(mean_from(0)) as f64 - 10.0;
        let first = ((relative_gate - HIST_MIN_LUFS) / HIST_STEP_LU).floor().max(0.0) as usize;
        lufs(mean_from(first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BS.1770 reference: a 1 kHz sine at -20 dBFS peak on both channels reads -20.0 LUFS.
    #[test]
    fn stereo_sine_reads_its_reference_loudness() {
        let fs = 48000.0;
        let mut meter = LoudnessMeter::new(fs);
        let amp = 10f32.powf(-20.0 / 20.0);
        let x: Vec<f32> = (0..(fs as usize * 10)).map(|i| amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / fs).sin()).collect();
        for chunk in x.chunks(512) {
            meter.process(&[chunk, chunk]);
        }
        for (name, value) in [("short-term", meter.short_term()), ("integrated", meter.integrated())] {
            assert!((value + 20.0).abs() < 0.1, "{name} {value}");
        }
    }

    /// A 400 ms tone must retain its momentary level when it starts between gating boundaries.
    #[test]
    fn momentary_tracks_a_tone_offset_from_the_integrated_gate() {
        let fs = 48000.0;
        let mut meter = LoudnessMeter::new(fs);
        let mut x = vec![0.0; (fs * 0.04) as usize];
        let amp = 10f32.powf(-23.0 / 20.0);
        x.extend((0..(fs * 0.4) as usize).map(|i| amp * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / fs as f64).sin() as f32));
        x.resize((fs * 0.6) as usize, 0.0);
        let mut peak = f32::NEG_INFINITY;
        for chunk in x.chunks(480) {
            meter.process(&[chunk, chunk]);
            peak = peak.max(meter.momentary());
        }
        assert!((peak + 23.0).abs() <= 0.1, "momentary maximum {peak} LUFS");
    }
}
