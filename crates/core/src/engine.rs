//! What both plugin formats share: the parameters, the meters, the editor state, the audio
//! processor and the loudness worker.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;

pub use miniloud_dsp::ControlTargets;
use miniloud_dsp::{latency_samples, Limiter, LoudnessMeter, TruePeakMeter};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::params::{Params, StateLoad};

/// Seconds of output the loudness feed holds if the worker falls behind.
const FEED_SECONDS: f32 = 2.0;
/// The worker drains the feed this often; the audio thread only wakes it when the feed fills up.
const WORKER_PERIOD: Duration = Duration::from_millis(50);

pub const EDITOR_WIDTH: u32 = 700;
pub const EDITOR_HEIGHT: u32 = 496;

#[derive(Default)]
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }

    /// Raises the stored value to `v` if larger (values here are never negative, so the bit
    /// patterns order like the numbers).
    pub fn fetch_max(&self, v: f32) {
        self.0.fetch_max(v.max(0.0).to_bits(), Ordering::Relaxed);
    }

    /// Takes the value and resets it to 0.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// Audio thread and worker -> editor. Peaks are raised by the audio thread and taken by the editor
/// every frame; loudness values are stored by the worker; `reset_loudness` goes the other way.
pub struct Meters {
    pub reduction_db: AtomicF32,
    /// Drive the reduction guard currently takes off (dB).
    pub guard_db: AtomicF32,
    pub input_peak: [AtomicF32; 2],
    pub output_peak: [AtomicF32; 2],
    /// Output true peak (linear), raised by the audio thread and taken by the editor.
    pub output_true_peak: AtomicF32,
    pub momentary: AtomicF32,
    pub short_term: AtomicF32,
    pub integrated: AtomicF32,
    pub latency_ms: AtomicF32,
    pub reset_loudness: AtomicBool,
}

impl Default for Meters {
    fn default() -> Self {
        // Loudness reads as silence until audio arrives (0 LUFS would read as very loud).
        let silence = || AtomicF32::new(f32::NEG_INFINITY);
        Self {
            reduction_db: AtomicF32::default(),
            guard_db: AtomicF32::default(),
            input_peak: Default::default(),
            output_peak: Default::default(),
            output_true_peak: AtomicF32::default(),
            momentary: silence(),
            short_term: silence(),
            integrated: silence(),
            latency_ms: AtomicF32::default(),
            reset_loudness: AtomicBool::default(),
        }
    }
}

/// Editor window state. The size is in logical pixels and saved with the plugin state.
pub struct EditorState {
    size: AtomicU64,
    pub open: AtomicBool,
}

impl Default for EditorState {
    fn default() -> Self {
        let state = Self { size: AtomicU64::new(0), open: AtomicBool::new(false) };
        state.set_size((EDITOR_WIDTH, EDITOR_HEIGHT));
        state
    }
}

impl EditorState {
    pub fn size(&self) -> (u32, u32) {
        let v = self.size.load(Ordering::Relaxed);
        ((v >> 32) as u32, v as u32)
    }

    pub fn set_size(&self, (w, h): (u32, u32)) {
        self.size.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
    }
}

/// Everything the host wrapper, the editor, the audio thread and the worker share.
#[derive(Default)]
pub struct Shared {
    pub params: Params,
    pub meters: Meters,
    pub editor: EditorState,
    loudness: Mutex<Option<Loudness>>,
    /// Delta monitoring (editor only; not saved, not automated).
    pub delta: AtomicBool,
    /// Level matching (editor only; not saved, not automated).
    pub level_match: AtomicBool,
    sample_rate: AtomicF32,
    /// Latency (samples) the host was last told.
    reported_latency: AtomicU32,
}

impl Shared {
    pub fn set_sample_rate(&self, sample_rate: f32) {
        self.sample_rate.store(sample_rate);
    }

    /// Latency for the current look-ahead at the current sample rate; recorded as reported.
    pub fn report_latency(&self) -> u32 {
        let sr = self.sample_rate.load();
        let latency = if sr > 0.0 { latency_samples(sr, self.params.plain(crate::params::ParamId::Lookahead)) as u32 } else { 0 };
        self.reported_latency.store(latency, Ordering::Relaxed);
        latency
    }

    /// True when the look-ahead now gives a latency other than the one reported.
    pub fn latency_changed(&self) -> bool {
        let sr = self.sample_rate.load();
        sr > 0.0 && latency_samples(sr, self.params.plain(crate::params::ParamId::Lookahead)) as u32 != self.reported_latency.load(Ordering::Relaxed)
    }

    pub fn save_state(&self) -> String {
        self.params.save(self.editor.size())
    }

    pub fn load_state(&self, text: &str) {
        self.apply_state(&StateLoad::parse(text));
    }

    pub fn apply_state(&self, state: &StateLoad) {
        self.params.apply_state(state);
        if let Some(size) = state.editor_size {
            self.editor.set_size(size);
        }
    }
}

/// The loudness meter and the read side of the feed. Locked only by the worker and by `Processor::new`.
struct Loudness {
    feed: Vec<Consumer<f32>>,
    meter: LoudnessMeter,
}

impl Loudness {
    fn run(&mut self, meters: &Meters) {
        let Self { feed, meter } = self;
        if meters.reset_loudness.swap(false, Ordering::Relaxed) {
            meter.reset();
        }
        // Every ring gets the same pushes and pops, so the chunks split at the same place.
        let n = feed.iter().map(Consumer::slots).min().unwrap_or(0);
        if n == 0 {
            return;
        }
        match feed.as_mut_slice() {
            [mono] => {
                let chunk = mono.read_chunk(n).expect("n frames are available");
                let (a, b) = chunk.as_slices();
                meter.process(&[a]);
                meter.process(&[b]);
                chunk.commit_all();
            }
            [left, right] => {
                let (l, r) = (left.read_chunk(n).expect("n frames are available"), right.read_chunk(n).expect("n frames are available"));
                let ((l1, l2), (r1, r2)) = (l.as_slices(), r.as_slices());
                meter.process(&[l1, r1]);
                meter.process(&[l2, r2]);
                l.commit_all();
                r.commit_all();
            }
            _ => return,
        }
        meters.momentary.store(meter.momentary());
        meters.short_term.store(meter.short_term());
        meters.integrated.store(meter.integrated());
    }
}

/// A thread that measures loudness off the audio thread. Joined when dropped, so it never
/// outlives the plugin instance (or the loaded library).
pub struct LoudnessWorker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoudnessWorker {
    pub fn start(shared: Arc<Shared>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::Builder::new()
            .name("miniloud-loudness".into())
            .spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    if let Ok(mut loudness) = shared.loudness.lock() {
                        if let Some(loudness) = loudness.as_mut() {
                            loudness.run(&shared.meters);
                        }
                    }
                    thread::park_timeout(WORKER_PERIOD);
                }
            })
            .ok();
        Self { stop, handle }
    }

    pub fn thread(&self) -> Option<Thread> {
        self.handle.as_ref().map(|h| h.thread().clone())
    }
}

impl Drop for LoudnessWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

/// The audio side: limiter plus the loudness feed. Built on the main thread when the host
/// activates the plugin; `process` never allocates or locks.
pub struct Processor {
    shared: Arc<Shared>,
    limiter: Limiter,
    sample_rate: f32,
    feed: Vec<Producer<f32>>,
    /// Wake the worker early when the feed passes this fill (frames).
    wake_fill: usize,
    worker: Option<Thread>,
    true_peak: TruePeakMeter,
}

impl Processor {
    pub fn new(shared: Arc<Shared>, sample_rate: f32, channels: usize, worker: Option<Thread>) -> Self {
        let capacity = (sample_rate * FEED_SECONDS) as usize;
        let (feed, consumers): (Vec<_>, Vec<_>) = (0..channels).map(|_| RingBuffer::new(capacity)).unzip();
        if let Ok(mut loudness) = shared.loudness.lock() {
            *loudness = Some(Loudness { feed: consumers, meter: LoudnessMeter::new(sample_rate) });
        }
        let limiter = Limiter::new(sample_rate, shared.params.settings());
        shared.meters.latency_ms.store(limiter.latency() as f32 * 1000.0 / sample_rate);
        Self { shared, limiter, sample_rate, feed, wake_fill: capacity / 4, worker, true_peak: TruePeakMeter::default() }
    }

    /// Seed queued gain and bypass accumulators before a fresh processor's first buffer.
    pub fn initialize_control_history(&mut self, threshold_db: Option<f32>, output_db: Option<f32>, bypass: Option<bool>) {
        self.limiter.initialize_control_history(threshold_db, output_db, bypass);
    }

    pub fn reset(&mut self) {
        self.limiter.reset();
    }

    /// Limits 1 or 2 channels in place. Returns true when the latency changed.
    pub fn process(&mut self, channels: &mut [&mut [f32]]) -> bool {
        self.process_with_settings(channels, self.shared.params.settings())
    }

    /// Process with an explicit parameter snapshot. Formats which hold latency until
    /// reactivation can keep look-ahead fixed while applying other timed changes.
    pub fn process_with_settings(&mut self, channels: &mut [&mut [f32]], settings: miniloud_dsp::Settings) -> bool {
        self.process_inner::<false>(channels, settings, ControlTargets::default())
    }

    pub fn process_control_targets(&mut self, channels: &mut [&mut [f32]], settings: miniloud_dsp::Settings, controls: ControlTargets<'_>) -> bool {
        self.process_inner::<true>(channels, settings, controls)
    }

    fn process_inner<const CONTROL_LANES: bool>(&mut self, channels: &mut [&mut [f32]], settings: miniloud_dsp::Settings, controls: ControlTargets<'_>) -> bool {
        let shared = &*self.shared;
        let settings = miniloud_dsp::Settings {
            delta: shared.delta.load(Ordering::Relaxed),
            level_match: shared.level_match.load(Ordering::Relaxed),
            ..settings
        };
        let latency_changed = self.limiter.set(settings);
        if latency_changed {
            shared.meters.latency_ms.store(self.limiter.latency() as f32 * 1000.0 / self.sample_rate);
        }
        if CONTROL_LANES {
            self.limiter.process_control_targets(channels, controls);
        } else {
            self.limiter.process(channels);
        }

        // Meters exist only for the editor. With it closed (a DAW or VirtualDJ working in the
        // background), the audio thread only limits and the loudness meter pauses. The true-peak
        // meter retains the short history needed on reopening, so it never joins old samples to
        // new ones into a false peak.
        let m = self.limiter.meters();
        let meters = &shared.meters;
        // The guard's trim is also shown outside the editor (VirtualDJ's parameter label).
        meters.guard_db.store(m.guard_db);
        if !shared.editor.open.load(Ordering::Relaxed) {
            self.true_peak.advance(channels);
            return latency_changed;
        }
        meters.reduction_db.fetch_max(m.reduction_db);
        // A mono layout shows the same level on both bars.
        let mono = channels.len() == 1;
        for ch in 0..2 {
            let src = if mono { 0 } else { ch };
            meters.input_peak[ch].fetch_max(m.input_peak[src]);
            meters.output_peak[ch].fetch_max(m.output_peak[src]);
        }

        // Output true peak.
        meters.output_true_peak.fetch_max(self.true_peak.process(channels, 0.5));

        // Feed the loudness meter. If the worker falls behind, frames that do not fit are left
        // out of the measurement rather than blocking the audio thread.
        let frames = channels.first().map_or(0, |c| c.len());
        let room = self.feed.iter().map(Producer::slots).min().unwrap_or(0);
        let n = frames.min(room);
        for (ring, channel) in self.feed.iter_mut().zip(channels.iter()) {
            // Always fits: n is at most the free room of every ring.
            let _ = ring.push_entire_slice(&channel[..n]);
        }
        let filled = self.feed.first().map_or(0, |r| r.buffer().capacity() - r.slots());
        if filled > self.wake_fill {
            if let Some(worker) = &self.worker {
                worker.unpark();
            }
        }
        latency_changed
    }
}

/// The level meters' scale: (dB, position 0..1) points, linear between them.
pub const METER_SCALE: [(f32, f32); 4] = [(-60.0, 0.0), (-24.0, 0.42), (-12.0, 0.6), (0.0, 1.0)];

/// Where a level sits on the level meters, 0..1 (the editor's meters and VirtualDJ's skin meter).
pub fn meter_fraction(db: f32) -> f32 {
    if db <= METER_SCALE[0].0 {
        0.0
    } else {
        METER_SCALE
            .windows(2)
            .find(|w| db <= w[1].0)
            .map_or(1.0, |w| w[0].1 + (w[1].1 - w[0].1) * (db - w[0].0) / (w[1].0 - w[0].0))
    }
}
