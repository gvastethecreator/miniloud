//! Branch-free log2 / exp2 that the compiler can vectorize (std calls into libm per element).

use std::f32::consts::{LN_2, LOG2_E, SQRT_2};

/// log2(x) for normal x > 0. Absolute error below 1e-7.
#[inline(always)]
pub fn log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut exponent = ((bits >> 23) as i32 - 127) as f32;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    // Centre the mantissa on 1.0 so |t| <= 0.172 and the odd series converges fast.
    let big = m > SQRT_2;
    m = if big { m * 0.5 } else { m };
    exponent += if big { 1.0 } else { 0.0 };
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    exponent + t * (2.0 * LOG2_E) * (1.0 + t2 * (1.0 / 3.0 + t2 * (1.0 / 5.0 + t2 * (1.0 / 7.0))))
}

/// 2^y for y in [-126, 0]. Relative error below 1e-7.
#[inline(always)]
pub fn exp2(y: f32) -> f32 {
    // Adding 1.5 * 2^23 rounds to the nearest integer in the mantissa bits. Plain bit operations
    // vectorize; `as i32` does not (it saturates and maps NaN to 0, element by element).
    const MAGIC: f32 = 12_582_912.0;
    let y = y.clamp(-126.0, 0.0);
    let r = y + MAGIC;
    let i = r.to_bits() as i32 - MAGIC.to_bits() as i32;
    let u = (y - (r - MAGIC)) * LN_2; // |u| <= ln2 / 2
    // Taylor series of e^u in Horner form, with constant coefficients (no divisions per element).
    const C: [f32; 8] = [1.0, 1.0, 1.0 / 2.0, 1.0 / 6.0, 1.0 / 24.0, 1.0 / 120.0, 1.0 / 720.0, 1.0 / 5040.0];
    let p = C[0] + u * (C[1] + u * (C[2] + u * (C[3] + u * (C[4] + u * (C[5] + u * (C[6] + u * C[7]))))));
    p * f32::from_bits(((i + 127) as u32) << 23)
}

/// The whole-slice forms the limiter uses. With AVX2 they run eight lanes at once; the arithmetic
/// is the same (no fused multiply-add), so both paths give the same bits.
macro_rules! slice_fn {
    ($(#[$doc:meta])* $name:ident, $avx2:ident, |$x:ident, $k:ident| $body:expr) => {
        $(#[$doc])*
        pub fn $name(values: &mut [f32], $k: f32) {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 support was checked just above.
                unsafe { $avx2(values, $k) };
                return;
            }
            for $x in values.iter_mut() {
                *$x = $body;
            }
        }

        #[cfg(target_arch = "x86_64")]
        #[target_feature(enable = "avx2")]
        unsafe fn $avx2(values: &mut [f32], $k: f32) {
            for $x in values.iter_mut() {
                *$x = $body;
            }
        }
    };
}

slice_fn!(
    /// Each peak (linear) to the reduction it needs in dB: `k` scales the peak, 1.0 needs none.
    reduction_db, reduction_db_avx2, |x, k| super::DB_PER_OCTAVE * log2((*x * k).max(1.0))
);
slice_fn!(
    /// Each reduction in dB to a linear gain (`k` is unused, for the macro's shape).
    gain_of_reduction, gain_of_reduction_avx2, |x, k| exp2(-*x * super::OCTAVE_PER_DB + 0.0 * k)
);

#[cfg(test)]
mod tests {
    #[test]
    fn accuracy() {
        for k in 0..20000 {
            let x = 1.0 + k as f32 * 0.01;
            let err = (super::log2(x) as f64 - (x as f64).log2()).abs();
            assert!(err < 1e-6, "log2({x}) err {err}");
            let y = -(k as f32) * 0.005;
            let rel = (super::exp2(y) as f64 / 2f64.powf(y as f64) - 1.0).abs();
            assert!(rel < 1e-6, "exp2({y}) rel err {rel}");
        }
    }
}

/// Evaluate exp of the same rounded f32 argument used by db_to_gain.
/// The finite argument clamp only covers values that round to zero or infinity in f32.
#[inline(always)]
pub fn parameter_gain(db: f32) -> f32 {
    let x = f64::from((db * (std::f32::consts::LN_10 / 20.0)).clamp(-104.0, 89.0));
    const MAGIC: f64 = 6_755_399_441_055_744.0;
    let rounded = x * std::f64::consts::LOG2_E + MAGIC;
    let n = rounded - MAGIC;
    let exponent = rounded.to_bits().wrapping_sub(MAGIC.to_bits());
    let scale = f64::from_bits(exponent.wrapping_add(1023) << 52);
    let r = x - n * std::f64::consts::LN_2;
    let r2 = r * r;
    let r4 = r2 * r2;
    let r8 = r4 * r4;
    let value = (1.0 + r) + r2 * (0.5 + r * (1.0 / 6.0))
        + r4 * ((1.0 / 24.0 + r * (1.0 / 120.0)) + r2 * (1.0 / 720.0 + r * (1.0 / 5040.0)))
        + r8 * ((1.0 / 40320.0 + r * (1.0 / 362880.0))
            + r2 * ((1.0 / 3628800.0 + r * (1.0 / 39916800.0)) + r2 * (1.0 / 479001600.0)));
    (value * scale) as f32
}

/// The same scalar expression, made available to the compiler's existing AVX2 path.
pub fn parameter_gains(values: &mut [f32], sign: f32) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        unsafe { parameter_gains_avx2(values, sign) };
        return;
    }
    for value in values { *value = parameter_gain(*value * sign); }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn parameter_gains_avx2(values: &mut [f32], sign: f32) {
    for value in values { *value = parameter_gain(*value * sign); }
}
