//! Fixed-capacity sliding-window primitives. They allocate only in `new`.

/// Maximum over the last `len` pushed values (monotonic deque, amortized O(1)).
pub struct SlidingMax {
    values: Vec<f32>,
    mask: usize,
    /// Push time of each value; wrapping arithmetic keeps ages right past u32::MAX.
    stamps: Vec<u32>,
    head: usize,
    count: usize,
    now: u32,
    len: u32,
}

impl SlidingMax {
    pub fn new(capacity: usize) -> Self {
        let size = (capacity + 1).next_power_of_two();
        Self { values: vec![0.0; size], mask: size - 1, stamps: vec![0; size], head: 0, count: 0, now: 0, len: 1 }
    }

    pub fn configure(&mut self, len: usize) {
        assert!(len >= 1 && len < self.values.len());
        self.len = len as u32;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
        self.now = 0;
    }

    /// The reduction window is empty or holds only zeros (reductions are nonnegative).
    #[inline]
    pub fn at_rest(&self) -> bool {
        self.count == 0 || self.values[self.head] == 0.0
    }

    /// Change the window length without clearing it. A shorter window drops its old values now.
    pub fn set_len(&mut self, len: usize) {
        debug_assert!(len >= 1 && len < self.values.len());
        self.len = len as u32;
        while self.count > 0 && self.now.wrapping_sub(self.stamps[self.head]) >= self.len {
            self.head = self.slot(1);
            self.count -= 1;
        }
    }

    #[inline]
    fn slot(&self, i: usize) -> usize {
        (self.head + i) & self.mask
    }

    #[inline]
    pub fn push(&mut self, v: f32) -> f32 {
        while self.count > 0 && self.values[self.slot(self.count - 1)] <= v {
            self.count -= 1;
        }
        let tail = self.slot(self.count);
        self.values[tail] = v;
        self.stamps[tail] = self.now;
        self.count += 1;
        if self.now.wrapping_sub(self.stamps[self.head]) >= self.len {
            self.head = self.slot(1);
            self.count -= 1;
        }
        self.now = self.now.wrapping_add(1);
        self.values[self.head]
    }
}

/// Moving average over the last `len` values, initialized to 1.0 (unity gain). Works on whole
/// blocks: the history is contiguous, so the differences vectorize and only the running sum is
/// serial.
pub struct BoxFilter {
    /// The last `len` inputs (oldest first), then room for one block.
    history: Vec<f32>,
    capacity: usize,
    len: usize,
    inv_len: f64,
    sum: f64,
}

impl BoxFilter {
    /// Windows up to `capacity` values, blocks up to `block` values.
    pub fn new(capacity: usize, block: usize) -> Self {
        Self { history: vec![1.0; capacity + block], capacity, len: 1, inv_len: 1.0, sum: 1.0 }
    }

    pub fn configure(&mut self, len: usize) {
        assert!(len >= 1 && len <= self.capacity);
        self.len = len;
        self.inv_len = 1.0 / len as f64;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.history[..self.len].fill(1.0);
        self.sum = self.len as f64;
    }

    /// Whether the window holds only unity gain; then its sum is made exact, so a block of 1.0
    /// keeps returning exactly 1.0.
    pub fn settle_at_unity(&mut self) -> bool {
        let unity = self.history[..self.len].iter().all(|&v| v == 1.0);
        if unity {
            self.sum = self.len as f64;
        }
        unity
    }

    /// A unity block leaves both the samples and the exact running sum unchanged.
    pub fn is_exact_unity(&self) -> bool {
        self.sum == self.len as f64 && self.history[..self.len].iter().all(|&v| v == 1.0)
    }

    /// Replaces each value with the average of the last `len` values up to it.
    pub fn process(&mut self, values: &mut [f32]) {
        let (len, n) = (self.len, values.len());
        self.history[len..len + n].copy_from_slice(values);
        let mut sum = self.sum;
        for (v, (&new, &old)) in values.iter_mut().zip(self.history[len..len + n].iter().zip(&self.history[..n])) {
            // Subtract after widening: an f32 difference loses bits that the running sum cannot recover.
            sum += f64::from(new) - f64::from(old);
            *v = (sum * self.inv_len) as f32;
        }
        self.sum = sum;
        self.history.copy_within(n..n + len, 0);
    }
}

#[test]
fn one_sample_mean_preserves_gain() {
    let input = [0.1f32, 0.75, 0.3, 0.2, 0.9, 1.0, 1.0, 1.0];
    let mut mean = BoxFilter::new(1, input.len());
    mean.configure(1);
    let mut output = input;
    mean.process(&mut output);
    assert_eq!(output, input);
}

/// Keeps a smoothed gain under a per-sample bound. The part of the gain above its bound, lined up
/// by `delay`, is spread with a max over `k` samples and then a mean over `k`, and subtracted from
/// the gain delayed by `k - 1`. Each mean covers the maximum of a window that contains the sample it
/// corrects, so the result never exceeds the bound: no iteration, one pass per block.
pub struct Projection {
    /// `delay` earlier bounds (oldest first), then room for one block.
    bounds: Vec<f32>,
    delay: usize,
    k: usize,
    /// `k - 1` earlier values, then room for one block: the smoothed gain, its excess over the
    /// bound, and the excess's running maximum.
    smooth: Vec<f32>,
    excess: Vec<f32>,
    spread: Vec<f32>,
}

impl Projection {
    /// Delays up to `max_delay`, windows up to `max_k`, blocks up to `block` values.
    pub fn new(max_delay: usize, max_k: usize, block: usize) -> Self {
        Self {
            bounds: vec![1.0; max_delay + block],
            delay: 0,
            k: 1,
            smooth: vec![1.0; max_k + block],
            excess: vec![0.0; max_k + block],
            spread: vec![0.0; max_k + block],
        }
    }

    pub fn configure(&mut self, delay: usize, k: usize) {
        assert!(k >= 1 && k < self.smooth.len() && delay < self.bounds.len());
        self.delay = delay;
        self.k = k;
        self.reset();
    }

    pub fn reset(&mut self) {
        self.bounds.fill(1.0);
        self.smooth.fill(1.0);
        self.excess.fill(0.0);
        self.spread.fill(0.0);
    }

    /// Where the bounds (linear gain limits) of the next block go, as they are detected.
    pub fn bounds_slot(&mut self, n: usize) -> &mut [f32] {
        &mut self.bounds[self.delay..self.delay + n]
    }

    /// No correction is pending and none can arise from the bounds already stored.
    pub fn at_rest(&self) -> bool {
        let kd = self.k - 1;
        self.bounds[..self.delay].iter().all(|&b| b == 1.0)
            && self.smooth[..kd].iter().all(|&s| s == 1.0)
            && self.excess[..kd].iter().all(|&e| e == 0.0)
            && self.spread[..kd].iter().all(|&m| m == 0.0)
    }

    #[inline(always)]
    fn project(gains: &mut [f32], smooth: &[f32], excess: &[f32], spread: &mut [f32], k: usize) {
        let (kd, n) = (k - 1, gains.len());
        for i in 0..n {
            spread[kd + i] = excess[i..i + k].iter().fold(0.0f32, |m, &e| m.max(e));
        }
        let inv_k = 1.0 / k as f32;
        for (i, g) in gains.iter_mut().enumerate() {
            let mean = spread[i..i + k].iter().sum::<f32>() * inv_k;
            *g = smooth[i] - mean;
        }
    }

    /// Replaces a block of smoothed gains with the corrected ones; the bounds of the same block
    /// must be in `bounds_slot` already.
    pub fn process(&mut self, gains: &mut [f32]) {
        let (d, k, n) = (self.delay, self.k, gains.len());
        let kd = k - 1;
        self.smooth[kd..kd + n].copy_from_slice(gains);
        for ((e, &g), &b) in self.excess[kd..kd + n].iter_mut().zip(gains.iter()).zip(&self.bounds[..n]) {
            *e = (g - b).max(0.0);
        }
        // Zero excess is not enough: an earlier spread can still be draining.
        let no_correction = self.excess[..kd + n].iter().all(|e| e.to_bits() == 0)
            && self.spread[..kd].iter().all(|m| m.to_bits() == 0)
            // Subtraction can flush subnormals in the host's FP mode; copying must not bypass it.
            && self.smooth[..n].iter().all(|g| g.is_normal() || g.to_bits() & 0x7fff_ffff == 0);
        if no_correction {
            self.spread[kd..kd + n].fill(0.0);
            gains.copy_from_slice(&self.smooth[..n]);
        } else {
            if k == 8 {
                Self::project(gains, &self.smooth, &self.excess, &mut self.spread, 8);
            } else {
                Self::project(gains, &self.smooth, &self.excess, &mut self.spread, k);
            }
        }
        self.bounds.copy_within(n..n + d, 0);
        self.smooth.copy_within(n..n + kd, 0);
        self.excess.copy_within(n..n + kd, 0);
        self.spread.copy_within(n..n + kd, 0);
    }
}


#[test]
fn projection_preserves_pending_correction_and_delay() {
    let mut projection = Projection::new(0, 8, 8);
    projection.configure(0, 8);
    projection.bounds_slot(8).fill(1.0);
    projection.bounds_slot(8)[0] = 0.0;
    let mut gains = [1.0; 8];
    projection.process(&mut gains);
    assert_eq!(gains, [0.875, 0.75, 0.625, 0.5, 0.375, 0.25, 0.125, 0.0]);

    // No new excess remains, but the preceding peak correction must finish draining.
    projection.bounds_slot(8).fill(1.0);
    gains.fill(1.0);
    projection.process(&mut gains);
    assert_eq!(gains, [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.0]);

    // With no correction left, the gain still retains the projection's seven-sample delay.
    projection.bounds_slot(8).fill(1.0);
    gains.fill(0.5);
    projection.process(&mut gains);
    assert_eq!(gains, [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.5]);


    // A host may flush subnormals. The copy shortcut must preserve subtraction's behavior.
    #[cfg(target_arch = "x86_64")]
    #[allow(deprecated)]
    {
        use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
        struct Restore(u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                unsafe { _mm_setcsr(self.0) };
            }
        }
        let saved = Restore(unsafe { _mm_getcsr() });
        for flags in [0, 0x8000, 0x40, 0x8040] {
            unsafe { _mm_setcsr((saved.0 & !0x8040) | flags) };
            let mut projection = Projection::new(0, 8, 8);
            projection.configure(0, 8);
            let mut gains = [0.0; 8];
            for _ in 0..3 {
                projection.bounds_slot(8).fill(1.0);
                gains.fill(std::hint::black_box(f32::from_bits(531)));
                projection.process(&mut gains);
            }
            let expected = if flags == 0 { 531 } else { 0 };
            assert!(gains.iter().all(|g| g.to_bits() == expected), "flags={flags:#x}");
        }
    }
}
