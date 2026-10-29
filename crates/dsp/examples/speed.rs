//! DSP-only throughput: `cargo run -p miniloud-dsp --release --example speed -- [seconds] [block] [sample_rate] [lookahead_ms] [amplitude]`

use std::time::Instant;

use miniloud_dsp::{Limiter, Settings};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, default: f64| args.get(i).map_or(default, |s| s.parse::<f64>().expect("numeric argument"));
    let seconds = arg(0, 60.0);
    let block = arg(1, 512.0) as usize;
    let sr = arg(2, 48000.0) as f32;
    let lookahead_ms = arg(3, 0.75) as f32;
    let amplitude = arg(4, 1.0) as f32;
    assert!(seconds > 0.0 && block > 0 && sr > 0.0);
    let mut rng = 0x1234_5678u32;
    let mut noise = || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    let source: Vec<f32> = (0..(seconds * f64::from(sr)) as usize).map(|i| amplitude * noise() * (0.3 + 0.2 * ((i as f32) * 0.0003).sin())).collect();

    for true_peak in [false, true] {
        let settings = Settings { threshold_db: -12.0, lookahead_ms, true_peak, ..Settings::default() };
        let mut limiter = Limiter::new(sr, settings);
        let mut times = Vec::with_capacity(5);
        for _ in 0..5 {
            limiter.reset();
            let mut left = source.clone();
            let mut right: Vec<f32> = source.iter().map(|x| -x).collect();
            let start = Instant::now();
            for (l, r) in left.chunks_mut(block).zip(right.chunks_mut(block)) {
                limiter.process(&mut [l, r]);
            }
            times.push(start.elapsed().as_secs_f64());
            std::hint::black_box((&left, &right));
        }
        times.sort_by(f64::total_cmp);
        let frames = source.len() as f64;
        println!(
            "true_peak={true_peak} sr={sr} block={block} lookahead_ms={lookahead_ms} amplitude={amplitude}: median {:.2} ns/frame, best {:.2} ns/frame (stereo), {:.0}x real time",
            times[2] / frames * 1e9,
            times[0] / frames * 1e9,
            seconds / times[2]
        );
    }

    let mut meter = miniloud_dsp::LoudnessMeter::new(sr);
    let right: Vec<f32> = source.iter().map(|x| -x).collect();
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for (l, r) in source.chunks(block).zip(right.chunks(block)) {
            meter.process(&[l, r]);
        }
        best = best.min(start.elapsed().as_secs_f64());
    }
    println!("loudness meter: {:.1} ns/frame (stereo)", best / source.len() as f64 * 1e9);
}
