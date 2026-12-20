//! Audio for the standalone app: an input device feeds MINILOUD, which plays on an output device.
//!
//! The two devices run on their own clocks. The input callback writes into a ring buffer; the
//! output callback reads it, limits the audio and plays it. The output keeps the wait in the ring
//! short: when the input runs slightly fast, the oldest frames are dropped; when it runs slow, the
//! output plays silence for the missing frames (a dropout, counted for the window).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use miniloud_core::engine::{Processor, Shared};
use rtrb::RingBuffer;

/// Frames limited per pass in the output callback (fixed scratch, no allocation while playing).
const BLOCK: usize = 1024;
/// The ring between the devices holds this long.
const RING_SECONDS: f32 = 0.5;
/// Longest wait allowed in the ring before the oldest frames are dropped.
const MAX_WAIT_SECONDS: f32 = 0.04;
/// Output blocks with input before missing input counts as a dropout (the devices settle at start).
const SETTLE_BLOCKS: u32 = 16;

/// What the audio callbacks report to the window.
#[derive(Default)]
pub struct Status {
    /// The error that stopped audio, if any.
    pub error: Mutex<Option<String>>,
    /// Output blocks that found too little input.
    pub dropouts: AtomicU32,
    /// Input callbacks that ran out of room and output callbacks that shed queued frames.
    pub overflow: AtomicU32,
    pub trimmed: AtomicU32,
}

fn queue_input(producer: &mut rtrb::Producer<f32>, data: &[f32], in_channels: usize, status: &Status) {
    // Stereo in the ring: a mono input on both sides, extra channels left out.
    for frame in data.chunks_exact(in_channels) {
        if producer.slots() < 2 {
            status.overflow.fetch_add(1, Ordering::Relaxed);
            break;
        }
        let (left, right) = if in_channels == 1 { (frame[0], frame[0]) } else { (frame[0], frame[1]) };
        let _ = producer.push(left);
        let _ = producer.push(right);
    }
}

fn trim_queue(consumer: &mut rtrb::Consumer<f32>, frames: usize, max_wait: usize, status: &Status) {
    // Keep the wait short: what is left after this callback stays under the limit.
    let excess = consumer.slots().saturating_sub(2 * frames + max_wait) & !1;
    if excess > 0 {
        if let Ok(chunk) = consumer.read_chunk(excess) {
            chunk.commit_all();
            status.trimmed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Running audio. Dropping it stops both devices.
pub struct Audio {
    _input: cpal::Stream,
    _output: cpal::Stream,
    pub sample_rate: u32,
    pub input: String,
    pub output: String,
}

pub fn input_names() -> Vec<String> {
    cpal::default_host().input_devices().map(|devices| devices.map(|d| d.to_string()).collect()).unwrap_or_default()
}

pub fn output_names() -> Vec<String> {
    cpal::default_host().output_devices().map(|devices| devices.map(|d| d.to_string()).collect()).unwrap_or_default()
}

/// Starts audio on the named devices (the system defaults when a name is missing or not found).
/// Both run at the output's sample rate.
pub fn start(shared: &Arc<Shared>, worker: Option<Thread>, input: Option<&str>, output: Option<&str>, status: &Arc<Status>) -> Result<Audio, String> {
    let host = cpal::default_host();
    let output_device = output
        .and_then(|name| host.output_devices().ok()?.find(|d| d.to_string() == name))
        .or_else(|| host.default_output_device())
        .ok_or("No output device.")?;
    let input_device = input
        .and_then(|name| host.input_devices().ok()?.find(|d| d.to_string() == name))
        .or_else(|| host.default_input_device())
        .ok_or("No input device.")?;
    let (input_name, output_name) = (input_device.to_string(), output_device.to_string());

    let out_config = output_device.default_output_config().map_err(|e| format!("{output_name}: {}", explain(&e.to_string())))?;
    if out_config.sample_format() != cpal::SampleFormat::F32 {
        return Err(format!("{output_name}: {} samples are not supported yet.", out_config.sample_format()));
    }
    let rate = out_config.sample_rate();
    let out_channels = usize::from(out_config.channels());
    let configs = input_configs(&input_device, rate);
    if configs.is_empty() {
        return Err(format!("{input_name} cannot run at {} kHz, the output's rate. Set both devices to the same rate in the system's sound settings.", f64::from(rate) / 1000.0));
    }

    let report = |status: &Arc<Status>| {
        let status = status.clone();
        move |error: cpal::Error| match error.kind() {
            cpal::ErrorKind::Xrun => {
                status.dropouts.fetch_add(1, Ordering::Relaxed);
            }
            // The system rerouted a default device; the stream keeps running.
            cpal::ErrorKind::DeviceChanged => {}
            _ => {
                if let Ok(mut slot) = status.error.lock() {
                    *slot = Some(error.to_string());
                }
            }
        }
    };

    // The system may refuse formats the device lists (shared mode takes only its own), so try them
    // in order, the device's own first. Each try gets its own ring; the one that opens is kept.
    let mut last_error = String::new();
    let mut opened = None;
    for config in configs {
        let in_channels = usize::from(config.channels);
        let (mut producer, consumer) = RingBuffer::<f32>::new(2 * (rate as f32 * RING_SECONDS) as usize);
        let input_status = status.clone();
        let stream = input_device.build_input_stream::<f32, _, _>(
            config,
            move |data, _| {
                queue_input(&mut producer, data, in_channels, &input_status);
            },
            report(status),
            None,
        );
        match stream {
            Ok(stream) => {
                opened = Some((stream, consumer));
                break;
            }
            Err(e) => last_error = e.to_string(),
        }
    }
    let (input_stream, mut consumer) = opened.ok_or_else(|| format!("{input_name}: {}", explain(&last_error)))?;

    shared.set_sample_rate(rate as f32);
    let mut processor = Processor::new(shared.clone(), rate as f32, 2, worker);
    let max_wait = 2 * (rate as f32 * MAX_WAIT_SECONDS) as usize;

    let dropouts = status.clone();
    let mut left = vec![0.0f32; BLOCK].into_boxed_slice();
    let mut right = vec![0.0f32; BLOCK].into_boxed_slice();
    let mut settled = 0u32;
    let output_stream = output_device
        .build_output_stream::<f32, _, _>(
            out_config.config(),
            move |data, _| {
                let frames = data.len() / out_channels;
                trim_queue(&mut consumer, frames, max_wait, &dropouts);
                for block in data.chunks_mut(BLOCK * out_channels) {
                    let n = block.len() / out_channels;
                    let have = (consumer.slots() / 2).min(n);
                    if have > 0 && settled < SETTLE_BLOCKS {
                        settled += 1;
                    }
                    if settled >= SETTLE_BLOCKS && have < n {
                        dropouts.dropouts.fetch_add(1, Ordering::Relaxed);
                    }
                    for i in 0..n {
                        let (l, r) = if i < have { (consumer.pop().unwrap_or(0.0), consumer.pop().unwrap_or(0.0)) } else { (0.0, 0.0) };
                        left[i] = l;
                        right[i] = r;
                    }
                    processor.process(&mut [&mut left[..n], &mut right[..n]]);
                    for (i, frame) in block.chunks_exact_mut(out_channels).enumerate() {
                        if out_channels == 1 {
                            frame[0] = 0.5 * (left[i] + right[i]);
                        } else {
                            frame[0] = left[i];
                            frame[1] = right[i];
                            frame[2..].fill(0.0);
                        }
                    }
                }
            },
            report(status),
            None,
        )
        .map_err(|e| format!("{output_name}: {}", explain(&e.to_string())))?;

    input_stream.play().map_err(|e| format!("{input_name}: {e}"))?;
    output_stream.play().map_err(|e| format!("{output_name}: {e}"))?;
    Ok(Audio { _input: input_stream, _output: output_stream, sample_rate: rate, input: input_name, output: output_name })
}

/// 32-bit float input configurations at `rate`, in the order to try: the device's own format first,
/// then stereo, mono, and the rest.
fn input_configs(device: &cpal::Device, rate: u32) -> Vec<cpal::StreamConfig> {
    let mut configs = Vec::new();
    if let Ok(own) = device.default_input_config() {
        if own.sample_format() == cpal::SampleFormat::F32 && own.sample_rate() == rate {
            configs.push(own.config());
        }
    }
    let mut ranges: Vec<_> = device
        .supported_input_configs()
        .map(|ranges| ranges.filter(|c| c.sample_format() == cpal::SampleFormat::F32 && c.min_sample_rate() <= rate && rate <= c.max_sample_rate()).collect())
        .unwrap_or_default();
    ranges.sort_by_key(|c| match c.channels() {
        2 => 0,
        1 => 1,
        n => 1 + u32::from(n),
    });
    for range in ranges {
        if let Some(config) = range.try_with_sample_rate(rate).map(|c| c.config()) {
            if !configs.contains(&config) {
                configs.push(config);
            }
        }
    }
    configs
}

/// Plain words for the Windows audio errors people meet, instead of their numbers.
fn explain(error: &str) -> String {
    // AUDCLNT_E_DEVICE_IN_USE (0x8889000A) and AUDCLNT_E_UNSUPPORTED_FORMAT (0x88890008), as signed numbers.
    if error.contains("-2004287478") {
        "another program is using it exclusively (a mixer such as Voicemeeter, or a program in exclusive mode). Pick another device, or close that program.".to_owned()
    } else if error.contains("-2004287480") {
        "the system does not accept its format in shared mode. Pick another device.".to_owned()
    } else {
        error.to_owned()
    }
}

#[test]
fn counts_discarded_blocks_and_keeps_stereo_aligned() {
    let status = Status::default();
    let (mut tx, mut rx) = RingBuffer::new(6);
    queue_input(&mut tx, &[1., 2., 3., 4., 5., 6., 7., 8., 9., 10.], 2, &status);
    trim_queue(&mut rx, 1, 2, &status);
    trim_queue(&mut rx, 1, 2, &status);
    assert_eq!(rx.slots(), 4);
    assert_eq!((rx.pop().unwrap(), rx.pop().unwrap()), (3., 4.));
    assert_eq!(status.overflow.load(Ordering::Relaxed), 1);
    assert_eq!(status.trimmed.load(Ordering::Relaxed), 1);
    assert_eq!(status.dropouts.load(Ordering::Relaxed), 0);
}
