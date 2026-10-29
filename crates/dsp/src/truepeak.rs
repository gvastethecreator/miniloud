//! 4x polyphase interpolator for inter-sample peak detection.
//!
//! 48 Kaiser-windowed sinc taps per phase keep the interpolation error under 0.01 dB up to 22 kHz
//! at 48 kHz (24 taps miss 1-2 dB at 22 kHz). A parabolic fit through neighbouring 4x points then
//! recovers peaks that fall between the 4x grid points (a plain 4x grid misses up to 0.5 dB at 20 kHz).
//!
//! Cost: the 0.5 phase is symmetric and the 0.25 / 0.75 phases mirror each other, so folding the
//! window (w[i] +/- w[47-i]) computes all three phases with 72 multiply-adds instead of 144.
//! The whole chunk loop runs inside one function per instruction set (AVX2+FMA or SSE2), and the
//! parabolic fit is branch-free: with real audio its conditions are unpredictable.

pub const TAPS: usize = 48;
/// Samples between the newest sample in a window and the sample the detector reports on.
pub const DELAY: usize = TAPS / 2;

const HALF: usize = TAPS / 2;
const KAISER_BETA: f64 = 6.0;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

fn kernel(d: f64) -> f64 {
    let half_width = TAPS as f64 / 2.0 + 0.5;
    let x = std::f64::consts::PI * d;
    let sinc = if d.abs() < 1e-12 { 1.0 } else { x.sin() / x };
    let r = (1.0 - (d / half_width).powi(2)).max(0.0);
    sinc * bessel_i0(KAISER_BETA * r.sqrt()) / bessel_i0(KAISER_BETA)
}

/// Taps for the estimate at DELAY samples before the newest one, plus `frac`.
fn phase(frac: f64) -> [f64; TAPS] {
    let mut h = [0.0; TAPS];
    for (i, c) in h.iter_mut().enumerate() {
        *c = kernel((TAPS - 1 - DELAY) as f64 + frac - i as f64);
    }
    let sum: f64 = h.iter().sum();
    h.map(|c| c / sum)
}

#[derive(Clone, Copy)]
struct Coefs {
    /// First half of the symmetric 0.5 phase.
    mid: [f32; HALF],
    /// (h0.25 + h0.75) / 2 and (h0.25 - h0.75) / 2 over the first half.
    even: [f32; HALF],
    odd: [f32; HALF],
}

/// The 0.25, 0.5 and 0.75 points for window w (oldest first), pairing w[i] with w[TAPS-1-i].
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
fn interpolate_scalar(k: &Coefs, w: &[f32]) -> [f32; 3] {
    let (mut m, mut e, mut o) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..HALF {
        let s = w[i] + w[TAPS - 1 - i];
        let d = w[i] - w[TAPS - 1 - i];
        m += k.mid[i] * s;
        e += k.even[i] * s;
        o += k.odd[i] * d;
    }
    [e + o, m, e - o]
}

/// Largest of |v[1..6]| and the parabolic peaks centred on v[1..5].
/// v = [previous 0.5, previous 0.75, sample, 0.25, 0.5, 0.75].
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
fn refine_scalar(v: [f32; 6]) -> f32 {
    let mut peak = v[1..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    for i in 1..5 {
        let (a, b, c) = (v[i - 1].abs(), v[i].abs(), v[i + 1].abs());
        let valid = (v[i - 1] * v[i] > 0.0) & (v[i] * v[i + 1] > 0.0) & (b >= a) & (b >= c);
        let curvature = (2.0 * b - a - c).max(1e-12);
        let refined = b + (c - a) * (c - a) / (8.0 * curvature);
        peak = peak.max(if valid { refined } else { 0.0 });
    }
    peak
}

#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
fn detect_scalar(k: &Coefs, last: &mut [f32; 2], buf: &[f32], peaks: &mut [f32]) {
    for (i, out) in peaks.iter_mut().enumerate() {
        let w = &buf[i..i + TAPS];
        let p = interpolate_scalar(k, w);
        let v = [last[0], last[1], w[TAPS - 1 - DELAY], p[0], p[1], p[2]];
        *last = [p[1], p[2]];
        *out = out.max(refine_scalar(v));
    }
}

#[cfg(target_arch = "x86_64")]
mod simd {
    use super::{Coefs, DELAY, HALF, TAPS};
    use std::arch::x86_64::*;

    #[inline(always)]
    unsafe fn hsum(v: __m128) -> f32 {
        let s = _mm_add_ps(v, _mm_movehl_ps(v, v));
        _mm_cvtss_f32(_mm_add_ss(s, _mm_shuffle_ps::<0b01>(s, s)))
    }

    #[inline(always)]
    unsafe fn hmax(v: __m128) -> f32 {
        let s = _mm_max_ps(v, _mm_movehl_ps(v, v));
        _mm_cvtss_f32(_mm_max_ss(s, _mm_shuffle_ps::<0b01>(s, s)))
    }

    /// Parabolic refinement for the four centres v[1..5] in one SSE register.
    #[inline(always)]
    unsafe fn refine(last: &mut [f32; 2], sample: f32, p: [f32; 3]) -> f32 {
        let a = _mm_setr_ps(last[0], last[1], sample, p[0]);
        let b = _mm_setr_ps(last[1], sample, p[0], p[1]);
        let c = _mm_setr_ps(sample, p[0], p[1], p[2]);
        *last = [p[1], p[2]];

        let abs = _mm_castsi128_ps(_mm_set1_epi32(0x7fff_ffff));
        let zero = _mm_setzero_ps();
        let (aa, ab, ac) = (_mm_and_ps(a, abs), _mm_and_ps(b, abs), _mm_and_ps(c, abs));
        let same_sign = _mm_and_ps(_mm_cmpgt_ps(_mm_mul_ps(a, b), zero), _mm_cmpgt_ps(_mm_mul_ps(b, c), zero));
        let valid = _mm_and_ps(same_sign, _mm_and_ps(_mm_cmpge_ps(ab, aa), _mm_cmpge_ps(ab, ac)));
        let curvature = _mm_max_ps(_mm_sub_ps(_mm_sub_ps(_mm_add_ps(ab, ab), aa), ac), _mm_set1_ps(1e-12));
        let diff = _mm_sub_ps(ac, aa);
        let refined = _mm_add_ps(ab, _mm_div_ps(_mm_mul_ps(diff, diff), _mm_mul_ps(curvature, _mm_set1_ps(8.0))));
        // |v[1..5]| is ab, |v[5]| is the last lane of ac.
        hmax(_mm_max_ps(_mm_max_ps(ab, ac), _mm_and_ps(valid, refined)))
    }

    #[inline(always)]
    unsafe fn interpolate_sse(k: &Coefs, w: *const f32) -> [f32; 3] {
        let (mut m, mut e, mut o) = (_mm_setzero_ps(), _mm_setzero_ps(), _mm_setzero_ps());
        for i in (0..HALF).step_by(4) {
            let a = _mm_loadu_ps(w.add(i));
            let b = _mm_loadu_ps(w.add(TAPS - 4 - i));
            let b = _mm_shuffle_ps::<0b00_01_10_11>(b, b);
            let (s, d) = (_mm_add_ps(a, b), _mm_sub_ps(a, b));
            m = _mm_add_ps(m, _mm_mul_ps(_mm_loadu_ps(k.mid.as_ptr().add(i)), s));
            e = _mm_add_ps(e, _mm_mul_ps(_mm_loadu_ps(k.even.as_ptr().add(i)), s));
            o = _mm_add_ps(o, _mm_mul_ps(_mm_loadu_ps(k.odd.as_ptr().add(i)), d));
        }
        let (m, e, o) = (hsum(m), hsum(e), hsum(o));
        [e + o, m, e - o]
    }

    /// SSE2 is part of the x86_64 baseline, so this path needs no runtime check.
    pub fn detect_sse(k: &Coefs, last: &mut [f32; 2], buf: &[f32], peaks: &mut [f32]) {
        assert!(buf.len() >= peaks.len() + TAPS - 1);
        for (i, out) in peaks.iter_mut().enumerate() {
            // SAFETY: SSE2 is always available on x86_64; the assert keeps every load in `buf`.
            unsafe {
                let w = buf.as_ptr().add(i);
                let p = interpolate_sse(k, w);
                *out = out.max(refine(last, *w.add(TAPS - 1 - DELAY), p));
            }
        }
    }

    /// Eight frames at once, one per lane: each tap pair is two contiguous loads, so there are no
    /// horizontal sums, and the four parabolic fits of all eight frames run in parallel.
    /// `count` (1..=8) is how many lanes are real frames; the fit carry comes from the last of them.
    #[inline(always)]
    unsafe fn block8_avx2(k: &Coefs, last: &mut [f32; 2], w: *const f32, out: *mut f32, count: usize) {
        // Two sets of sums (even and odd taps), so each chain of fused multiply-adds waits half as
        // long on the one before it.
        let zero = _mm256_setzero_ps();
        let (mut m, mut e, mut o) = ([zero; 2], [zero; 2], [zero; 2]);
        for i in (0..HALF).step_by(2) {
            for j in 0..2 {
                let a = _mm256_loadu_ps(w.add(i + j));
                let b = _mm256_loadu_ps(w.add(TAPS - 1 - i - j));
                let (s, d) = (_mm256_add_ps(a, b), _mm256_sub_ps(a, b));
                m[j] = _mm256_fmadd_ps(_mm256_set1_ps(k.mid[i + j]), s, m[j]);
                e[j] = _mm256_fmadd_ps(_mm256_set1_ps(k.even[i + j]), s, e[j]);
                o[j] = _mm256_fmadd_ps(_mm256_set1_ps(k.odd[i + j]), d, o[j]);
            }
        }
        let (m, e, o) = (_mm256_add_ps(m[0], m[1]), _mm256_add_ps(e[0], e[1]), _mm256_add_ps(o[0], o[1]));
        let (q1, q2, q3) = (_mm256_add_ps(e, o), m, _mm256_sub_ps(e, o));
        let sample = _mm256_loadu_ps(w.add(TAPS - 1 - DELAY));

        // The previous frame's 0.5 and 0.75 points: shift one lane up, carry lane 0 in.
        let up = _mm256_setr_epi32(7, 0, 1, 2, 3, 4, 5, 6);
        let p2 = _mm256_blend_ps::<1>(_mm256_permutevar8x32_ps(q2, up), _mm256_set1_ps(last[0]));
        let p3 = _mm256_blend_ps::<1>(_mm256_permutevar8x32_ps(q3, up), _mm256_set1_ps(last[1]));
        let mut tail = [0.0f32; 8];
        _mm256_storeu_ps(tail.as_mut_ptr(), q2);
        last[0] = tail[count - 1];
        _mm256_storeu_ps(tail.as_mut_ptr(), q3);
        last[1] = tail[count - 1];

        let abs = _mm256_castsi256_ps(_mm256_set1_epi32(0x7fff_ffff));
        let zero = _mm256_setzero_ps();
        let points = [p2, p3, sample, q1, q2, q3];
        let mut mags = [zero; 6];
        for (mag, v) in mags.iter_mut().zip(points) {
            *mag = _mm256_and_ps(v, abs);
        }
        let mut peak = mags[1];
        for v in &mags[2..] {
            peak = _mm256_max_ps(peak, *v);
        }
        for c in 1..5 {
            let (a, b, cc) = (points[c - 1], points[c], points[c + 1]);
            let (aa, ab, ac) = (mags[c - 1], mags[c], mags[c + 1]);
            let same = _mm256_and_ps(_mm256_cmp_ps::<_CMP_GT_OQ>(_mm256_mul_ps(a, b), zero), _mm256_cmp_ps::<_CMP_GT_OQ>(_mm256_mul_ps(b, cc), zero));
            let valid = _mm256_and_ps(same, _mm256_and_ps(_mm256_cmp_ps::<_CMP_GE_OQ>(ab, aa), _mm256_cmp_ps::<_CMP_GE_OQ>(ab, ac)));
            let curvature = _mm256_max_ps(_mm256_sub_ps(_mm256_sub_ps(_mm256_add_ps(ab, ab), aa), ac), _mm256_set1_ps(1e-12));
            let diff = _mm256_sub_ps(ac, aa);
            let refined = _mm256_add_ps(ab, _mm256_div_ps(_mm256_mul_ps(diff, diff), _mm256_mul_ps(curvature, _mm256_set1_ps(8.0))));
            peak = _mm256_max_ps(peak, _mm256_and_ps(valid, refined));
        }
        _mm256_storeu_ps(out, _mm256_max_ps(_mm256_loadu_ps(out), peak));
    }

    /// # Safety
    /// The CPU must support AVX2 and FMA.
    #[target_feature(enable = "avx2,fma")]
    pub unsafe fn detect_avx2(k: &Coefs, last: &mut [f32; 2], buf: &[f32], peaks: &mut [f32]) {
        assert!(buf.len() >= peaks.len() + TAPS - 1);
        let blocks = peaks.len() / 8;
        for j in 0..blocks {
            block8_avx2(k, last, buf.as_ptr().add(j * 8), peaks.as_mut_ptr().add(j * 8), 8);
        }
        // The last few frames go through the same arithmetic, zero-padded, so results never
        // depend on how the host sized its blocks.
        let rest = peaks.len() - blocks * 8;
        if rest > 0 {
            let mut window = [0.0f32; 8 + TAPS - 1];
            window[..rest + TAPS - 1].copy_from_slice(&buf[blocks * 8..blocks * 8 + rest + TAPS - 1]);
            let mut out = [0.0f32; 8];
            out[..rest].copy_from_slice(&peaks[blocks * 8..]);
            block8_avx2(k, last, window.as_ptr(), out.as_mut_ptr(), rest);
            peaks[blocks * 8..].copy_from_slice(&out[..rest]);
        }
    }

    /// Recomputes the fit carry from one window (the last frame of a skipped group).
    ///
    /// # Safety
    /// The CPU must support AVX2 and FMA.
    #[target_feature(enable = "avx2,fma")]
    pub unsafe fn carry_avx2(k: &Coefs, last: &mut [f32; 2], w: &[f32]) {
        let mut window = [0.0f32; 8 + TAPS - 1];
        window[..TAPS].copy_from_slice(&w[..TAPS]);
        let mut out = [0.0f32; 8];
        block8_avx2(k, last, window.as_ptr(), out.as_mut_ptr(), 1);
    }

    pub fn carry_sse(k: &Coefs, last: &mut [f32; 2], w: &[f32]) {
        assert!(w.len() >= TAPS);
        // SAFETY: SSE2 is always available on x86_64; the assert keeps every load in w.
        let p = unsafe { interpolate_sse(k, w.as_ptr()) };
        *last = [p[1], p[2]];
    }
}

/// Frames checked together by the skip test in `TruePeak::detect`.
const SKIP_GROUP: usize = 8;

/// Largest magnitude in `x`, with independent lanes so it vectorizes.
fn max_abs(x: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    let mut chunks = x.chunks_exact(8);
    for c in &mut chunks {
        for k in 0..8 {
            let a = c[k].abs();
            // A plain compare (unlike f32::max) lowers to a packed max instruction.
            lanes[k] = if a > lanes[k] { a } else { lanes[k] };
        }
    }
    let tail = chunks.remainder().iter().fold(0.0f32, |m, v| m.max(v.abs()));
    lanes.iter().fold(tail, |m, v| m.max(*v))
}

pub struct TruePeak {
    coefs: Coefs,
    /// The previous window's 0.5 and 0.75 points, so every 4x point can be the centre of a fit.
    last: [f32; 2],
    /// Set after a skipped group: `last` must be rebuilt before the next computed frame.
    stale: bool,
    /// Upper bound of any reported peak relative to the largest sample in its window:
    /// the largest absolute tap sum of a phase, times 1.125 for the parabolic overshoot.
    bound: f32,
    avx2: bool,
}

impl TruePeak {
    pub fn new() -> Self {
        let (q1, q2, q3) = (phase(0.25), phase(0.5), phase(0.75));
        let tap_sum = [&q1, &q2, &q3].iter().map(|q| q.iter().map(|c| c.abs()).sum::<f64>()).fold(1.0, f64::max);
        // A parabola through three points whose middle one is the largest peaks at most 1/8 higher.
        let bound = (tap_sum * 1.125) as f32 * 1.0001;
        let mut coefs = Coefs { mid: [0.0; HALF], even: [0.0; HALF], odd: [0.0; HALF] };
        for i in 0..HALF {
            coefs.mid[i] = q2[i] as f32;
            coefs.even[i] = ((q1[i] + q3[i]) / 2.0) as f32;
            coefs.odd[i] = ((q1[i] - q3[i]) / 2.0) as f32;
        }
        #[cfg(target_arch = "x86_64")]
        let avx2 = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma");
        #[cfg(not(target_arch = "x86_64"))]
        let avx2 = false;
        Self { coefs, last: [0.0; 2], stale: false, bound, avx2 }
    }

    pub fn reset(&mut self) {
        self.last = [0.0; 2];
        self.stale = false;
    }

    /// The next measured frame must rebuild its interpolation carry from current history.
    pub(crate) fn skip(&mut self) {
        self.last = [0.0; 2];
        self.stale = true;
    }

    /// For each i, raise peaks[i] to the true peak around buf[i + TAPS - DELAY].
    /// `buf` holds TAPS samples of history followed by the frames of `peaks` (one sample more than a
    /// window needs, so the fit carry can be rebuilt from the frame before a skipped stretch).
    /// Consecutive calls must receive consecutive audio.
    ///
    /// Peaks that provably stay below `floor` may be left unreported: groups of frames whose
    /// windows cannot reach it (largest sample times `bound`) skip the interpolation entirely.
    pub fn detect(&mut self, buf: &[f32], peaks: &mut [f32], floor: f32) {
        let limit = floor / self.bound;
        let frames = peaks.len();
        assert_eq!(buf.len(), frames + TAPS);
        let quiet = |start: usize| max_abs(&buf[start + 1..(start + SKIP_GROUP).min(frames) + TAPS]) < limit;
        let mut start = 0;
        while start < frames {
            if quiet(start) {
                // Nothing here can reach the floor; the fit carry is rebuilt when computing resumes.
                self.skip();
                start = (start + SKIP_GROUP).min(frames);
                continue;
            }
            if self.stale {
                // The previous frame's 0.5 and 0.75 points, so this frame fits exactly as if unskipped.
                self.carry(&buf[start..start + TAPS]);
                self.stale = false;
            }
            // Run consecutive loud groups through the interpolator in one call.
            let mut end = start + SKIP_GROUP;
            while end < frames && !quiet(end) {
                end += SKIP_GROUP;
            }
            let end = end.min(frames);
            self.detect_all(&buf[start + 1..end + TAPS], &mut peaks[start..end]);
            start = end;
        }
    }

    fn carry(&mut self, window: &[f32]) {
        #[cfg(target_arch = "x86_64")]
        {
            if self.avx2 {
                // SAFETY: AVX2 and FMA support was checked at construction.
                unsafe { simd::carry_avx2(&self.coefs, &mut self.last, window) }
            } else {
                simd::carry_sse(&self.coefs, &mut self.last, window)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let p = interpolate_scalar(&self.coefs, window);
            self.last = [p[1], p[2]];
        }
    }

    fn detect_all(&mut self, buf: &[f32], peaks: &mut [f32]) {
        #[cfg(target_arch = "x86_64")]
        {
            if self.avx2 {
                // SAFETY: AVX2 and FMA support was checked at construction.
                unsafe { simd::detect_avx2(&self.coefs, &mut self.last, buf, peaks) }
            } else {
                simd::detect_sse(&self.coefs, &mut self.last, buf, peaks)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        detect_scalar(&self.coefs, &mut self.last, buf, peaks)
    }
}

impl Default for TruePeak {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Skipping quiet groups must never change a peak that reaches the floor.
    #[test]
    fn skipping_keeps_every_peak_above_the_floor() {
        let mut seed = 7u32;
        let frames = 6000;
        let buf: Vec<f32> = (0..TAPS + frames)
            .map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0;
                // Bursts well over the floor between quiet passages.
                noise * if (i / 700) % 2 == 0 { 1.4 } else { 0.25 }
            })
            .collect();
        let (mut all, mut skipped) = (vec![0.0f32; frames], vec![0.0f32; frames]);
        TruePeak::new().detect(&buf, &mut all, 0.0);
        TruePeak::new().detect(&buf, &mut skipped, 1.0);
        assert!(skipped.iter().zip(&all).any(|(s, a)| *s == 0.0 && *a > 0.0), "nothing was skipped");
        for (i, (s, a)) in skipped.iter().zip(&all).enumerate() {
            if *a >= 1.0 {
                assert_eq!(s, a, "frame {i}");
            }
        }
    }

    /// Every code path must match a direct (unfolded) 48-tap convolution plus the scalar fit.
    #[test]
    fn simd_paths_match_direct_reference() {
        let direct = [phase(0.25), phase(0.5), phase(0.75)];
        let mut seed = 1u32;
        let buf: Vec<f32> = (0..TAPS - 1 + 300)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect();

        let mut last = [0.0f32; 2];
        let expected: Vec<f32> = (0..300)
            .map(|i| {
                let w = &buf[i..i + TAPS];
                let p = direct.map(|h| h.iter().zip(w).map(|(c, s)| c * *s as f64).sum::<f64>() as f32);
                let v = [last[0], last[1], w[TAPS - 1 - DELAY], p[0], p[1], p[2]];
                last = [p[1], p[2]];
                refine_scalar(v)
            })
            .collect();

        let mut runs = vec![];
        let mut tp = TruePeak::new();
        let mut out = vec![0.0f32; 300];
        let padded: Vec<f32> = std::iter::once(0.0).chain(buf.iter().copied()).collect();
        tp.detect(&padded, &mut out, 0.0);
        runs.push(out);
        let mut out = vec![0.0f32; 300];
        detect_scalar(&tp.coefs, &mut [0.0; 2], &buf, &mut out);
        runs.push(out);
        #[cfg(target_arch = "x86_64")]
        {
            let mut out = vec![0.0f32; 300];
            simd::detect_sse(&tp.coefs, &mut [0.0; 2], &buf, &mut out);
            runs.push(out);
        }
        for run in runs {
            for (got, want) in run.iter().zip(&expected) {
                assert!((got - want).abs() < 1e-4 * want.max(1e-3), "{got} vs {want}");
            }
        }
    }
}
