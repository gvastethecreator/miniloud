//! Batch processing: runs audio files through MINILOUD with a snapshot of the settings. The app's
//! "Process files" panel and `miniloud-cli` share this crate; the plugins do not link it.
//!
//! Files are streamed (decode a packet, limit it, write it), so long DJ sets never sit in memory.
//! The output has the input's sample rate, channel count and length (the limiter's latency is
//! compensated) and, for integer outputs, its bit depth (16 bit with TPDF dither, else 24).
//! Every file is measured on the way (loudness in and out, true peak, reduction); `analyze` measures
//! without writing, and `find_drive` searches the drive for a loudness target (in memory for
//! small files, decoding again on every pass for long ones, so memory stays bounded).
//!
//! Safety: every file is written to a temporary file next to its destination and only then moved
//! over it, so a failure or a cancel never leaves a half-written file or touches the original.
//! A cancel is read between blocks: the file in progress is dropped and its temporary file deleted.
//! When a backup is kept, the original is copied there first; an existing backup is never
//! overwritten (it holds the oldest original).
//!
//! Decoding covers FLAC, WAV, AIFF, MP3, M4A (AAC / ALAC) and Ogg Vorbis. Output is lossless only
//! (FLAC, WAV, AIFF); lossy files can be exported but not replaced in place.

mod files;
pub use files::{plain, publish_new, validate, verified_copy};

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use miniloud_dsp::{Limiter, LoudnessMeter, Settings, TruePeakMeter};
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::audio::{AudioCodecId, AudioDecoder, AudioDecoderOptions};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Extensions read as audio.
const LOSSLESS: [&str; 4] = ["flac", "wav", "aif", "aiff"];
const LOSSY: [&str; 4] = ["mp3", "m4a", "ogg", "aac"];
/// Marks temporary files (left behind only if the app is killed mid-file; scans skip them).
const TEMP_MARK: &str = ".miniloud-tmp";
/// Frames limited per pass while flushing the limiter at the end of a file.
const TAIL_BLOCK: usize = 4096;
/// Frames limited per pass when the audio is in memory.
const MEMORY_BLOCK: usize = 32768;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// The source's format; lossy sources become FLAC.
    Same,
    Flac,
    Wav,
    Aiff,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::Same, Format::Flac, Format::Wav, Format::Aiff];

    pub fn label(self) -> &'static str {
        match self {
            Format::Same => "Same as source",
            Format::Flac => "FLAC",
            Format::Wav => "WAV",
            Format::Aiff => "AIFF",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Write processed copies under this folder, keeping the source's folder structure.
    Export(PathBuf),
    /// Copy each original under this folder, then replace it.
    ReplaceWithBackup(PathBuf),
    /// Replace the originals (no way back).
    Replace,
}

/// What to process and how.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The chosen file or folder; outputs and backups keep paths relative to it.
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub mode: Mode,
    pub format: Format,
    pub keep_tags: bool,
}

/// Shared with the window while a batch runs.
#[derive(Default)]
pub struct Progress {
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    pub skipped: AtomicUsize,
    pub failed: AtomicUsize,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    pub plan_error: Mutex<Option<String>>,
    /// One state per file of the plan, in the same order.
    pub files: Mutex<Vec<FileState>>,
}

/// Where one file of a batch is.
#[derive(Clone, Debug, PartialEq)]
pub enum FileState {
    Waiting,
    /// Share of the file written so far (0 when the container does not say how long it is).
    Working(f32),
    Done(Report),
    Skipped(String),
    Failed(String),
}

impl Progress {
    /// Check all paths on the worker thread. Keep the queue intact when a plan is rejected.
    pub fn prepare(&self, plan: &Plan, paths_for: impl Fn(&Plan, &Path) -> (PathBuf, PathBuf)) -> bool {
        let jobs = plan.files.iter().map(|src| (plan, src.as_path()));
        if let Err(problem) = files::validate_with(jobs, &self.cancel, paths_for) {
            if problem != Problem::Cancelled {
                *self.plan_error.lock().unwrap() = Some(problem.to_string());
            }
            self.finished.store(true, Ordering::Relaxed);
            return false;
        }
        true
    }

    fn set(&self, index: usize, state: FileState) {
        if let Some(slot) = self.files.lock().ok().as_mut().and_then(|files| files.get_mut(index)) {
            *slot = state;
        }
    }
}

/// Why a file was not processed: skipped (it cannot be, as it is), failed (something went wrong)
/// or cancelled (the caller asked to stop).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Skipped(String),
    Failed(String),
    Cancelled,
}

impl Problem {
    pub fn reason(&self) -> &str {
        match self {
            Problem::Skipped(s) | Problem::Failed(s) => s,
            Problem::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.reason())
    }
}

fn failed(e: impl fmt::Display) -> Problem {
    Problem::Failed(e.to_string())
}

/// Levels of a stretch of audio. Silence reads `f32::NEG_INFINITY`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    /// Integrated loudness (LUFS, BS.1770-4 gated).
    pub integrated_lufs: f32,
    /// True peak (dBTP).
    pub true_peak_db: f32,
    /// Sample peak (dBFS).
    pub sample_peak_db: f32,
    pub frames: u64,
    pub rate: u32,
    pub channels: usize,
}

impl Levels {
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.rate.max(1))
    }

    /// Peak to loudness ratio (LU): true peak minus integrated loudness.
    pub fn plr(&self) -> f32 {
        self.true_peak_db - self.integrated_lufs
    }
}

/// What `process` measured: the source, the output as written, and the largest gain reduction (dB).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    pub input: Levels,
    pub output: Levels,
    pub reduction_db: f32,
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

pub fn is_audio(path: &Path) -> bool {
    let ext = extension(path);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    !name.contains(TEMP_MARK) && (LOSSLESS.contains(&ext.as_str()) || LOSSY.contains(&ext.as_str()))
}

/// FLAC, WAV or AIFF: the formats that can be replaced in place.
pub fn is_lossless(path: &Path) -> bool {
    LOSSLESS.contains(&extension(path).as_str())
}

/// Audio files under `path` (the file itself if it is one), sorted. Folders under `skip` (an
/// export or backup folder inside the source) are left out.
pub fn scan(path: &Path, recursive: bool, skip: &[&Path]) -> Vec<PathBuf> {
    fn walk(dir: &Path, recursive: bool, skip: &[&Path], out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = plain(&path) else { continue };
            if meta.is_dir() {
                if recursive && !skip.iter().any(|s| path.starts_with(s)) {
                    walk(&path, recursive, skip, out);
                }
            } else if meta.is_file() && is_audio(&path) {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    if path.is_file() {
        if is_audio(path) {
            files.push(path.to_path_buf());
        }
    } else {
        walk(path, recursive, skip, &mut files);
    }
    files.sort();
    files
}

/// The output format for a source file.
fn format_for(src: &Path, format: Format) -> Format {
    match (format, extension(src).as_str()) {
        (Format::Same, "wav") => Format::Wav,
        (Format::Same, "aif" | "aiff") => Format::Aiff,
        (Format::Same, _) => Format::Flac,
        (other, _) => other,
    }
}

fn format_extension(src: &Path, format: Format) -> String {
    match format {
        Format::Flac => "flac".to_owned(),
        Format::Wav => "wav".to_owned(),
        // Keep the source's spelling (aif or aiff) when it already is AIFF.
        Format::Aiff if matches!(extension(src).as_str(), "aif" | "aiff") => extension(src),
        Format::Aiff => "aiff".to_owned(),
        Format::Same => unreachable!("resolved by format_for"),
    }
}

/// `src` relative to the plan's root (its file name when it is not under the root).
fn relative<'a>(plan: &Plan, src: &'a Path) -> &'a Path {
    src.strip_prefix(&plan.root).ok().filter(|r| !r.as_os_str().is_empty()).unwrap_or_else(|| Path::new(src.file_name().unwrap_or_default()))
}

/// Where the processed file goes (the source itself when replacing).
pub fn destination(plan: &Plan, src: &Path) -> PathBuf {
    match &plan.mode {
        Mode::Export(folder) => folder.join(relative(plan, src)).with_extension(format_extension(src, format_for(src, plan.format))),
        Mode::ReplaceWithBackup(_) | Mode::Replace => src.to_path_buf(),
    }
}

/// Where the original is copied before it is replaced, when the plan keeps backups.
pub fn backup(plan: &Plan, src: &Path) -> Option<PathBuf> {
    match &plan.mode {
        Mode::ReplaceWithBackup(folder) => Some(folder.join(relative(plan, src))),
        Mode::Export(_) | Mode::Replace => None,
    }
}

/// Starts the batch on worker threads. The returned handle finishes when every worker has.
pub fn start(plan: Plan, settings: Settings, target: Option<f32>, progress: Arc<Progress>) -> JoinHandle<()> {
    progress.total.store(plan.files.len(), Ordering::Relaxed);
    if let Ok(mut files) = progress.files.lock() {
        *files = vec![FileState::Waiting; plan.files.len()];
    }
    // A target search may hold MEMORY_LIMIT bytes of decoded audio. Only run one at a time.
    let workers = if target.is_some() { 1 } else { thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 8) };
    let plan = Arc::new(plan);
    let next = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        if !progress.prepare(&plan, files::render_paths) { return; }
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let (plan, next, progress) = (plan.clone(), next.clone(), progress.clone());
                thread::spawn(move || loop {
                    if progress.cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(src) = plan.files.get(i) else { break };
                    progress.set(i, FileState::Working(0.0));
                    let update = |share| progress.set(i, FileState::Working(share));
                    let result = (|| {
                        let mut settings = settings;
                        let mut searched = 0.0;
                        if let Some(target) = target.filter(|_| matches!(plan.mode, Mode::Export(_)) || is_lossless(src)) {
                            let found = find_drive(src, settings, target, TARGET_TOLERANCE, &progress.cancel, &|step, share| {
                                let stage = match step { Step::Decoding => 0, Step::Measuring => 1, Step::Pass(n) => n + 1 };
                                update((stage as f32 + share) / (MAX_PASSES + 3) as f32);
                            })?;
                            settings.threshold_db = -found.drive_db;
                            searched = (found.passes + 2) as f32 / (MAX_PASSES + 3) as f32;
                        }
                        process(&plan, src, settings, &progress.cancel, &|share| update(searched + share * (1.0 - searched)))
                    })();
                    let (state, counter) = match result {
                        Ok(report) => (FileState::Done(report), &progress.done),
                        Err(Problem::Cancelled) => (FileState::Skipped("cancelled".into()), &progress.skipped),
                        Err(Problem::Skipped(reason)) => (FileState::Skipped(reason), &progress.skipped),
                        Err(Problem::Failed(reason)) => (FileState::Failed(reason), &progress.failed),
                    };
                    progress.set(i, state);
                    counter.fetch_add(1, Ordering::Relaxed);
                })
            })
            .collect();
        for handle in handles {
            let _ = handle.join();
        }
        progress.finished.store(true, Ordering::Relaxed);
    })
}

/// Processes one file according to the plan. `progress` gets the share of the file written so far
/// (only when the container says how long the file is).
pub fn process(plan: &Plan, src: &Path, settings: Settings, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Report, Problem> {
    // The files are processed as they are; monitoring never reaches them.
    let settings = Settings { bypass: false, delta: false, level_match: false, ..settings };
    let replacing = !matches!(plan.mode, Mode::Export(_));
    if cancel.load(Ordering::Relaxed) {
        return Err(Problem::Cancelled);
    }
    if replacing && !is_lossless(src) {
        return Err(Problem::Skipped("lossy files can only be exported (replacing would re-encode them)".into()));
    }
    let (dest, temp) = files::render_paths(plan, src);
    let format = if replacing { format_for(src, Format::Same) } else { format_for(src, plan.format) };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }

    let before = if replacing { Some(plain(src)?) } else { None };
    let file = File::create_new(&temp).map_err(|e| failed(format!("Cannot create {}: {e}", temp.display())))?;
    let result = (|| {
        let report = render(src, file, format, settings, cancel, progress)?;
        if plan.keep_tags {
            copy_tags(src, &temp).map_err(Problem::Failed)?;
        }
        files::check(cancel)?;
        if let Some(backup) = backup(plan, src) {
            files::keep_backup(src, &backup, &temp, cancel)?;
        }
        files::check(cancel)?;
        if let Some(before) = before {
            let now = plain(src)?;
            if before.len() != now.len() || before.modified().ok() != now.modified().ok() {
                return Err(failed("Source changed during processing. The original was kept."));
            }
            fs::rename(&temp, &dest).map_err(failed)?;
        } else {
            publish_new(&temp, &dest).map_err(failed)?;
        }
        Ok(report)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Decodes `src`, limits it and writes `dest` in `format`.
fn render(src: &Path, dest: File, format: Format, settings: Settings, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Report, Problem> {
    let mut stream = Stream::open(src, settings)?;
    let (channels, rate, output) = (stream.source.channels, stream.source.rate, stream.source.output);
    let mut sink: Box<dyn Sink> = match format {
        Format::Wav => Box::new(WavSink::create(dest, channels, rate, output)?),
        Format::Aiff => Box::new(AiffSink::create(dest, channels, rate, output.int_bits())?),
        Format::Flac => Box::new(FlacSink::create(dest, channels, rate, output.int_bits())?),
        Format::Same => unreachable!("resolved by format_for"),
    };
    let mut output_meter = Meter::new(rate, channels);
    while let Some(mut planes) = stream.next_block()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(Problem::Cancelled);
        }
        sink.write(&mut planes[..channels]).map_err(failed)?;
        output_meter.push(&planes[..channels]);
        if let Some(share) = stream.share_read() {
            progress(share);
        }
    }
    sink.finish().map_err(failed)?;
    Ok(stream.report(output_meter.finish()))
}

/// Measures a file without changing it. `progress` gets the share of the file read so far.
pub fn analyze(path: &Path, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Levels, Problem> {
    let mut source = Source::open(path)?;
    let (channels, total) = (source.channels, source.frames);
    let mut meter = Meter::new(source.rate, channels);
    let mut planar: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
    let mut read = 0u64;
    while let Some(block) = source.next_block()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(Problem::Cancelled);
        }
        read += deinterleave(block, channels, &mut planar) as u64;
        meter.push(&planar[..channels]);
        if let Some(share) = share(read, total) {
            progress(share);
        }
    }
    Ok(meter.finish())
}

/// A file decoded into memory (planar, 1 or 2 channels), for the loudness target search.
struct Audio {
    planar: Vec<Vec<f32>>,
    rate: u32,
}

/// Decoded audio the target search keeps in memory, in bytes (f32 samples). A longer file is
/// decoded again on every pass instead.
pub const MEMORY_LIMIT: u64 = 256 << 20;

/// Reads a whole file into memory. None when it would take more than `limit` bytes, counted from
/// the frames the container declares or, when it does not say, as the decoding goes.
fn decode(path: &Path, limit: u64, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Option<Audio>, Problem> {
    let mut source = Source::open(path)?;
    let (channels, total) = (source.channels, source.frames);
    let bytes = |frames: u64| frames * channels as u64 * 4;
    if total.is_some_and(|t| bytes(t) > limit) {
        return Ok(None);
    }
    let mut planar = vec![Vec::new(); channels];
    while let Some(block) = source.next_block()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(Problem::Cancelled);
        }
        for (c, plane) in planar.iter_mut().enumerate() {
            plane.extend(block.iter().skip(c).step_by(channels));
        }
        if bytes(planar[0].len() as u64) > limit {
            return Ok(None);
        }
        if let Some(share) = share(planar[0].len() as u64, total) {
            progress(share);
        }
    }
    Ok(Some(Audio { planar, rate: source.rate }))
}

impl Audio {
    fn channels(&self) -> usize {
        self.planar.len()
    }

    fn frames(&self) -> usize {
        self.planar.first().map_or(0, Vec::len)
    }

    /// The audio as it is.
    fn levels(&self) -> Levels {
        let mut meter = Meter::new(self.rate, self.channels());
        for start in (0..self.frames()).step_by(MEMORY_BLOCK) {
            let end = (start + MEMORY_BLOCK).min(self.frames());
            let planes: Vec<&[f32]> = self.planar.iter().map(|p| &p[start..end]).collect();
            meter.push(&planes);
        }
        meter.finish()
    }

    /// The audio limited with `settings` (nothing is written): its levels. `progress` gets the
    /// share done so far.
    fn limited(&self, settings: Settings, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Levels, Problem> {
        let settings = Settings { bypass: false, delta: false, level_match: false, ..settings };
        let channels = self.channels();
        let mut limited = Limited::new(self.rate, channels, settings);
        let mut meter = Meter::new(self.rate, channels);
        let frames = self.frames();
        for start in (0..frames).step_by(MEMORY_BLOCK) {
            if cancel.load(Ordering::Relaxed) {
                return Err(Problem::Cancelled);
            }
            let n = (frames - start).min(MEMORY_BLOCK);
            for (plane, source) in limited.planar.iter_mut().zip(&self.planar) {
                plane.clear();
                plane.extend_from_slice(&source[start..start + n]);
            }
            let from = limited.run(n);
            meter.push(&limited.output(from)[..channels]);
            progress((start + n) as f32 / frames as f32);
        }
        limited.finish(&mut meter);
        Ok(meter.finish())
    }
}

/// The levels of `path` limited with `settings`, decoded as they are measured: nothing is stored.
fn limit_stream(path: &Path, settings: Settings, cancel: &AtomicBool, progress: &dyn Fn(f32)) -> Result<Levels, Problem> {
    let settings = Settings { bypass: false, delta: false, level_match: false, ..settings };
    let mut source = Source::open(path)?;
    let (channels, total) = (source.channels, source.frames);
    let mut limited = Limited::new(source.rate, channels, settings);
    let mut meter = Meter::new(source.rate, channels);
    let mut read = 0u64;
    while let Some(block) = source.next_block()? {
        if cancel.load(Ordering::Relaxed) {
            return Err(Problem::Cancelled);
        }
        let frames = deinterleave(block, channels, &mut limited.planar);
        let from = limited.run(frames);
        meter.push(&limited.output(from)[..channels]);
        read += frames as u64;
        if let Some(share) = share(read, total) {
            progress(share);
        }
    }
    limited.finish(&mut meter);
    Ok(meter.finish())
}

/// The outcome of a loudness target search.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Match {
    /// The drive to use (dB).
    pub drive_db: f32,
    /// Integrated loudness at that drive (LUFS).
    pub lufs: f32,
    /// True when `lufs` is within the tolerance of the target.
    pub reached: bool,
    /// Full renders it took.
    pub passes: usize,
}

/// Where a search is: reading the file to measure it, or one of the limiting passes (from 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Decoding,
    Measuring,
    Pass(usize),
}

/// Drives the search covers (dB): the Threshold parameter's range, inverted.
pub const DRIVE_RANGE: (f32, f32) = (0.0, 30.0);
pub const TARGET_TOLERANCE: f32 = 0.05;
const MAX_PASSES: usize = 10;
/// A pass of the search: the drive tried and the loudness error it gave.
type Point = (f32, f32);

/// The drive at which the file at `path` limited with `settings` reaches `target_lufs`
/// integrated, within `tolerance` LU. Loudness rises with drive, so an Illinois regula falsi
/// converges in a few passes, each limiting the whole file without writing it. A file that
/// decodes to at most `MEMORY_LIMIT` bytes is read into memory once; a longer one is decoded again
/// on every pass. `progress` gets the step and the share of it done.
pub fn find_drive(path: &Path, settings: Settings, target_lufs: f32, tolerance: f32, cancel: &AtomicBool, progress: &dyn Fn(Step, f32)) -> Result<Match, Problem> {
    find_drive_within(MEMORY_LIMIT, path, settings, target_lufs, tolerance, cancel, progress)
}

fn find_drive_within(limit: u64, path: &Path, settings: Settings, target_lufs: f32, tolerance: f32, cancel: &AtomicBool, progress: &dyn Fn(Step, f32)) -> Result<Match, Problem> {
    let audio = decode(path, limit, cancel, &|share| progress(Step::Decoding, share))?;
    let input_lufs = match &audio {
        Some(audio) => {
            progress(Step::Measuring, 0.0);
            audio.levels().integrated_lufs
        }
        None => analyze(path, cancel, &|share| progress(Step::Measuring, share))?.integrated_lufs,
    };
    search(input_lufs, settings, target_lufs, tolerance, |pass, settings| match &audio {
        Some(audio) => audio.limited(settings, cancel, &|share| progress(Step::Pass(pass), share)),
        None => limit_stream(path, settings, cancel, &|share| progress(Step::Pass(pass), share)),
    })
}

/// The regula falsi behind `find_drive`: `render(pass, settings)` returns the levels of the
/// limited file.
fn search(input_lufs: f32, settings: Settings, target_lufs: f32, tolerance: f32, mut render: impl FnMut(usize, Settings) -> Result<Levels, Problem>) -> Result<Match, Problem> {
    let (min, max) = DRIVE_RANGE;
    if !input_lufs.is_finite() {
        return Ok(Match { drive_db: min, lufs: input_lufs, reached: false, passes: 0 });
    }
    // Without limiting the output would be the input plus drive and ceiling: start there.
    let mut drive = (target_lufs - input_lufs - settings.output_db).clamp(min, max);
    // Every pass as (drive, loudness error); the nearest points under and over the target.
    let mut tried: Vec<Point> = Vec::new();
    let (mut below, mut above): (Option<Point>, Option<Point>) = (None, None);
    let mut side = 0;
    let mut best = (drive, f32::INFINITY);
    for pass in 1..=MAX_PASSES {
        let levels = render(pass, Settings { threshold_db: -drive, ..settings })?;
        let error = levels.integrated_lufs - target_lufs;
        tried.push((drive, error));
        if error.abs() < best.1.abs() {
            best = (drive, error);
        }
        if error.abs() <= tolerance {
            return Ok(Match { drive_db: drive, lufs: levels.integrated_lufs, reached: true, passes: pass });
        }
        if error < 0.0 {
            if drive >= max {
                break; // even the largest drive stays under the target
            }
            below = Some((drive, error));
            if side == -1 {
                if let Some(a) = above.as_mut() {
                    a.1 /= 2.0;
                }
            }
            side = -1;
        } else {
            if drive <= min {
                break; // over the target with no drive at all
            }
            above = Some((drive, error));
            if side == 1 {
                if let Some(b) = below.as_mut() {
                    b.1 /= 2.0;
                }
            }
            side = 1;
        }
        let next = match (below, above) {
            (Some((lo, flo)), Some((hi, fhi))) => (lo * fhi - hi * flo) / (fhi - flo),
            // Only one side seen: step by the error over the slope so far (at most 1 LU per dB).
            _ => {
                let slope = match tried[..] {
                    [.., (d1, e1), (d2, e2)] if (d2 - d1).abs() > 1e-3 => ((e2 - e1) / (d2 - d1)).clamp(0.1, 1.5),
                    _ => 1.0,
                };
                drive - error / slope
            }
        };
        drive = if next.is_finite() { next.clamp(min, max) } else { (min + max) / 2.0 };
    }
    Ok(Match { drive_db: best.0, lufs: best.1 + target_lufs, reached: false, passes: tried.len() })
}

/// The share of `total` frames that `read` is, when the total is known.
fn share(read: u64, total: Option<u64>) -> Option<f32> {
    total.filter(|&t| t > 0).map(|t| (read as f64 / t as f64).min(1.0) as f32)
}

/// Splits an interleaved block into `planar`; returns the frame count.
fn deinterleave(interleaved: &[f32], channels: usize, planar: &mut [Vec<f32>; 2]) -> usize {
    for (c, plane) in planar.iter_mut().enumerate().take(channels) {
        plane.clear();
        plane.extend(interleaved.iter().skip(c).step_by(channels));
    }
    interleaved.len() / channels
}

fn db(linear: f32) -> f32 {
    if linear > 0.0 { 20.0 * linear.log10() } else { f32::NEG_INFINITY }
}

/// Integrated loudness, true peak and sample peak of what goes through it.
struct Meter {
    loudness: LoudnessMeter,
    true_peak: TruePeakMeter,
    true_peak_max: f32,
    sample_peak: f32,
    frames: u64,
    rate: u32,
    channels: usize,
}

impl Meter {
    fn new(rate: u32, channels: usize) -> Self {
        Self { loudness: LoudnessMeter::new(rate as f32), true_peak: TruePeakMeter::default(), true_peak_max: 0.0, sample_peak: 0.0, frames: 0, rate, channels }
    }

    fn push<S: AsRef<[f32]>>(&mut self, planes: &[S]) {
        self.loudness.process(planes);
        self.sample_peak = planes.iter().flat_map(|p| p.as_ref()).fold(self.sample_peak, |m, x| m.max(x.abs()));
        // Only skip interpolation that cannot raise the file's largest observed peak.
        let floor = self.true_peak_max.max(self.sample_peak);
        self.true_peak_max = self.true_peak_max.max(self.true_peak.process(planes, floor));
        self.frames += planes.first().map_or(0, |p| p.as_ref().len()) as u64;
    }

    fn finish(self) -> Levels {
        let true_peak = self.true_peak_max.max(self.true_peak.finish(self.true_peak_max.max(self.sample_peak)));
        Levels {
            integrated_lufs: self.loudness.integrated(),
            // A true peak is never under the sample peak; quiet stretches only skip interpolation.
            true_peak_db: db(true_peak.max(self.sample_peak)),
            sample_peak_db: db(self.sample_peak),
            frames: self.frames,
            rate: self.rate,
            channels: self.channels,
        }
    }
}

/// The limiter with its latency compensated: blocks go in through `planar`, and what comes out is
/// the input limited, one latency later, so the output has the input's length once the tail is out.
struct Limited {
    limiter: Limiter,
    channels: usize,
    planar: [Vec<f32>; 2],
    /// Output frames still to drop (the limiter's latency).
    skip: usize,
    /// Silent frames still to feed after the source ends, to push the last audio out.
    tail: usize,
    /// Largest gain reduction so far (dB).
    reduction_db: f32,
}

impl Limited {
    fn new(rate: u32, channels: usize, settings: Settings) -> Self {
        let limiter = Limiter::new(rate as f32, settings);
        let latency = limiter.latency();
        Self { limiter, channels, planar: [Vec::new(), Vec::new()], skip: latency, tail: latency, reduction_db: 0.0 }
    }

    /// Fills `planar` with the next block of the silent tail; None once the tail is out.
    fn load_tail(&mut self) -> Option<usize> {
        if self.tail == 0 {
            return None;
        }
        let n = self.tail.min(TAIL_BLOCK);
        self.tail -= n;
        for plane in self.planar.iter_mut().take(self.channels) {
            plane.clear();
            plane.resize(n, 0.0);
        }
        Some(n)
    }

    /// Feeds the silent tail through, metering what comes out.
    fn finish(&mut self, meter: &mut Meter) {
        while let Some(n) = self.load_tail() {
            let from = self.run(n);
            meter.push(&self.output(from)[..self.channels]);
        }
    }

    /// Limits the loaded block (`frames` frames) in place; the output starts at the returned frame.
    fn run(&mut self, frames: usize) -> usize {
        let [left, right] = &mut self.planar;
        if self.channels == 1 {
            self.limiter.process(&mut [&mut left[..frames]]);
        } else {
            self.limiter.process(&mut [&mut left[..frames], &mut right[..frames]]);
        }
        self.reduction_db = self.reduction_db.max(self.limiter.meters().reduction_db);
        let drop = self.skip.min(frames);
        self.skip -= drop;
        drop
    }

    /// The limited frames from `start` of each channel (the second is empty for mono).
    fn output(&self, start: usize) -> [&[f32]; 2] {
        [&self.planar[0][start..], if self.channels == 2 { &self.planar[1][start..] } else { &[] }]
    }
}

/// The output sample type for a source.
#[derive(Clone, Copy)]
enum Output {
    Int(u32),
    Float,
}

impl Output {
    /// Integer bit depth for formats that store integers (a float source becomes 24 bit).
    fn int_bits(self) -> u32 {
        match self {
            Output::Int(bits) => bits,
            Output::Float => 24,
        }
    }
}

/// Float PCM (WAV, AIFF): the container says so through the codec, not always through the sample
/// format.
fn is_float_pcm(codec: AudioCodecId) -> bool {
    use symphonia::core::codecs::audio::well_known::*;
    [CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F64LE, CODEC_ID_PCM_F64BE].contains(&codec)
}

/// A file decoded packet by packet.
pub struct Source {
    reader: Box<dyn FormatReader>,
    codec: AudioCodecId,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    pub channels: usize,
    pub rate: u32,
    /// Frames the container declares, when it does.
    pub frames: Option<u64>,
    output: Output,
    decoded: u64,
    check_length: bool,
    interleaved: Vec<f32>,
}

impl Source {
    /// Opens `path`. The MPEG reader can lock onto junk ahead of the audio (left behind by some
    /// taggers) and mistake it for another MPEG layer; then the file is opened again from its first
    /// real Layer III frame (tags are copied separately, so none are lost).
    pub fn open(path: &Path) -> Result<Self, Problem> {
        use symphonia::core::codecs::audio::well_known::CODEC_ID_MP3;
        let first = Self::open_at(path, 0);
        if extension(path) != "mp3" || first.as_ref().is_ok_and(|s| s.codec == CODEC_ID_MP3) {
            return first;
        }
        match mp3_start(path).map(|offset| Self::open_at(path, offset)) {
            Some(Ok(source)) if source.codec == CODEC_ID_MP3 => Ok(source),
            _ => first.and(Err(Problem::Skipped("not readable (no MPEG layer III audio found)".into()))),
        }
    }

    fn open_at(path: &Path, offset: u64) -> Result<Self, Problem> {
        let mut file = File::open(path).map_err(failed)?;
        let source: Box<dyn symphonia::core::io::MediaSource> = if offset == 0 {
            Box::new(file)
        } else {
            file.seek(SeekFrom::Start(offset)).map_err(failed)?;
            Box::new(symphonia::core::io::ReadOnlySource::new(file))
        };
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        hint.with_extension(&extension(path));
        let reader = symphonia::default::get_probe()
            .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| Problem::Skipped(format!("not readable ({e})")))?;
        let track = reader.default_track(TrackType::Audio).ok_or_else(|| Problem::Skipped("no audio track".into()))?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or_else(|| Problem::Skipped("no audio track".into()))?.clone();
        let frames = track.num_frames;
        let track = track.id;
        let codec = params.codec;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| Problem::Skipped(format!("codec not supported ({e})")))?;
        let rate = params.sample_rate.ok_or_else(|| Problem::Skipped("unknown sample rate".into()))?;
        let channels = params.channels.as_ref().map_or(0, |c| c.count());
        if !(1..=2).contains(&channels) {
            return Err(Problem::Skipped(format!("{channels} channels (mono and stereo only)")));
        }
        let float = is_float_pcm(codec) || matches!(params.sample_format, Some(symphonia::core::audio::sample::SampleFormat::F32 | symphonia::core::audio::sample::SampleFormat::F64));
        let output = match (is_lossless(path), float, params.bits_per_sample) {
            (true, true, _) => Output::Float,
            (true, false, Some(bits)) if bits <= 16 => Output::Int(16),
            _ => Output::Int(24),
        };
        let check_length = is_lossless(path) && frames.is_some_and(|n| n > 0);
        Ok(Self { reader, codec, decoder, track, channels, rate, frames, output, decoded: 0, check_length, interleaved: Vec::new() })
    }

    /// File processing must never silently skip a damaged audio packet.
    pub fn next_block(&mut self) -> Result<Option<&[f32]>, Problem> {
        loop {
            match self.reader.next_packet() {
                Ok(Some(packet)) if packet.track_id == self.track => match self.decoder.decode(&packet) {
                    Ok(buffer) => {
                        if buffer.spec().channels().count() != self.channels {
                            return Err(Problem::Failed("the channel count changes inside the file".into()));
                        }
                        copy_interleaved(&buffer, &mut self.interleaved);
                        self.decoded += (self.interleaved.len() / self.channels) as u64;
                        if !self.interleaved.is_empty() {
                            return Ok(Some(&self.interleaved));
                        }
                    }
                    Err(e) => return Err(failed(e)),
                },
                Ok(Some(_)) => continue,
                Ok(None) if self.check_length && self.frames != Some(self.decoded) => {
                    return Err(failed(format!("Incomplete audio: expected {} frames, decoded {}", self.frames.unwrap(), self.decoded)));
                }
                Ok(None) => return Ok(None),
                Err(e) => return Err(failed(e)),
            }
        }
    }
}

/// A source measured and limited as it is read. Output is metered after encoding.
struct Stream {
    source: Source,
    limited: Limited,
    input: Meter,
    ended: bool,
}

impl Stream {
    fn open(path: &Path, settings: Settings) -> Result<Self, Problem> {
        let source = Source::open(path)?;
        let (rate, channels) = (source.rate, source.channels);
        Ok(Self {
            source,
            limited: Limited::new(rate, channels, settings),
            input: Meter::new(rate, channels),
            ended: false,
        })
    }

    /// The share of the source read so far, when its length is known.
    fn share_read(&self) -> Option<f32> {
        share(self.source.decoded, self.source.frames)
    }

    fn report(self, output: Levels) -> Report {
        Report { input: self.input.finish(), output, reduction_db: self.limited.reduction_db }
    }

    /// The next planar block, mutable for encoding; None at the end.
    fn next_block(&mut self) -> Result<Option<[&mut [f32]; 2]>, Problem> {
        let channels = self.source.channels;
        loop {
            let frames = if self.ended {
                match self.limited.load_tail() {
                    Some(n) => n,
                    None => return Ok(None),
                }
            } else {
                match self.source.next_block()? {
                    Some(block) => {
                        let frames = deinterleave(block, channels, &mut self.limited.planar);
                        self.input.push(&self.limited.planar[..channels]);
                        frames
                    }
                    None => {
                        self.ended = true;
                        continue;
                    }
                }
            };
            // The writer quantizes these same planes before they reach the output meter.
            let start = self.limited.run(frames);
            if start == frames {
                continue;
            }
            let [left, right] = &mut self.limited.planar;
            return Ok(Some([&mut left[start..], if channels == 2 { &mut right[start..] } else { &mut [] }]));
        }
    }
}

/// Byte offset of the first MPEG Layer III frame that is followed by two more valid frames at the
/// lengths their headers give (so junk that merely looks like a header is passed over).
fn mp3_start(path: &Path) -> Option<u64> {
    use std::io::Read;
    const SCAN: usize = 8 << 20;
    let mut data = Vec::new();
    File::open(path).ok()?.take(SCAN as u64).read_to_end(&mut data).ok()?;
    // Skip an ID3v2 tag (10-byte header, sync-safe size, optional 10-byte footer).
    let mut start = 0;
    if data.len() > 10 && &data[..3] == b"ID3" {
        let size = data[6..10].iter().fold(0usize, |acc, &b| (acc << 7) | usize::from(b & 0x7F));
        start = 10 + size + if data[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let frame = |at: usize| -> Option<(usize, u8, u8)> {
        let h = data.get(at..at + 4)?;
        if h[0] != 0xFF || h[1] & 0xE0 != 0xE0 {
            return None;
        }
        let (version, layer) = ((h[1] >> 3) & 3, (h[1] >> 1) & 3);
        let (bitrate, rate, padding) = (usize::from(h[2] >> 4), usize::from((h[2] >> 2) & 3), usize::from((h[2] >> 1) & 1));
        if version == 1 || layer != 1 || bitrate == 0 || bitrate == 15 || rate == 3 {
            return None;
        }
        const MPEG1: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
        const MPEG2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
        let (kbps, hz, factor) = match version {
            3 => (MPEG1[bitrate], [44100, 48000, 32000][rate], 144),
            2 => (MPEG2[bitrate], [22050, 24000, 16000][rate], 72),
            _ => (MPEG2[bitrate], [11025, 12000, 8000][rate], 72),
        };
        Some((factor * kbps * 1000 / hz + padding, version, h[2] & 0x0C))
    };
    (start..data.len().saturating_sub(4)).find(|&at| {
        let Some((len, version, rate)) = frame(at) else { return false };
        let mut next = at + len;
        (0..2).all(|_| match frame(next) {
            Some((l, v, r)) if v == version && r == rate => {
                next += l;
                true
            }
            _ => false,
        })
    }).map(|at| at as u64)
}

fn copy_interleaved(buffer: &GenericAudioBufferRef, out: &mut Vec<f32>) {
    out.clear();
    out.resize(buffer.samples_interleaved(), 0.0);
    buffer.copy_to_slice_interleaved(out);
}

/// Copies the source's tags (text and pictures) to `dest`, converting them to a kind `dest`'s
/// format stores when needed.
pub fn copy_tags(src: &Path, dest: &Path) -> Result<(), String> {
    use lofty::config::WriteOptions;
    use lofty::file::FileType;
    use lofty::prelude::*;
    let source = lofty::read_from_path(src).map_err(|e| format!("cannot preserve source tags: {e}"))?;
    let dest_type = FileType::from_path(dest).ok_or("unknown output type")?;
    if extension(src) == "flac" && dest_type == FileType::Flac {
        // A generic tag round-trip can normalize decimal BPM and custom fields.
        // Native Vorbis comments and pictures need no format mapping here.
        use lofty::ogg::OggPictureStorage;
        let mut file = File::open(src).map_err(|e| format!("tags: {e}"))?;
        let flac = lofty::flac::FlacFile::read_from(&mut file, lofty::config::ParseOptions::new().read_properties(false)).map_err(|e| format!("tags: {e}"))?;
        let mut comments = flac.vorbis_comments().cloned().unwrap_or_default();
        for (picture, information) in flac.pictures() {
            comments.insert_picture(picture.clone(), Some(*information)).map_err(|e| format!("tags: {e}"))?;
        }
        return comments.save_to_path(dest, WriteOptions::default()).map_err(|e| format!("tags: {e}"));
    }
    let primary = source.primary_tag_type();
    // The primary tag last, so it wins where two tags map to the same kind.
    let mut tags: Vec<_> = source.tags().iter().filter(|t| !t.is_empty()).collect();
    tags.sort_by_key(|t| t.tag_type() == primary);
    for tag in tags {
        let mut tag = tag.clone();
        let mut original_comments = std::collections::BTreeMap::<String, Vec<String>>::new();
        if !dest_type.tag_support(tag.tag_type()).is_writable() {
            // WAV's primary RIFF INFO tag cannot hold cover art; its ID3 chunk can.
            let target = if dest_type.tag_support(lofty::tag::TagType::Id3v2).is_writable() { lofty::tag::TagType::Id3v2 } else { dest_type.primary_tag_type() };
            if target == lofty::tag::TagType::Id3v2 && tag.tag_type() == lofty::tag::TagType::VorbisComments {
                // Decimal BPM and arbitrary Vorbis fields have no standard ID3 mapping.
                // Keep their original names/values as TXXX as well as the normal ID3 fields.
                if extension(src) == "flac" {
                    let mut file = File::open(src).map_err(|e| format!("tags: {e}"))?;
                    let flac = lofty::flac::FlacFile::read_from(&mut file, lofty::config::ParseOptions::new().read_properties(false)).map_err(|e| format!("tags: {e}"))?;
                    if let Some(comments) = flac.vorbis_comments() {
                        for (key, value) in comments.items() { original_comments.entry(key.to_owned()).or_default().push(value.to_owned()); }
                    }
                } else {
                    for item in tag.items() {
                        if let (Some(key), Some(value)) = (item.key().map_key(tag.tag_type()), item.value().text().or_else(|| item.value().locator())) {
                            original_comments.entry(key.to_owned()).or_default().push(value.to_owned());
                        }
                    }
                }
            }
            tag.re_map(target);
        }
        if original_comments.is_empty() {
            tag.save_to_path(dest, WriteOptions::default()).map_err(|e| format!("tags: {e}"))?;
        } else {
            let mut id3 = lofty::id3::v2::Id3v2Tag::from(tag);
            for (key, values) in original_comments { id3.insert_user_text(key, values.join("\0")); }
            id3.save_to_path(dest, WriteOptions::default()).map_err(|e| format!("tags: {e}"))?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ writers

trait Sink {
    /// Encode in frame/channel order, replacing integer samples with their exact written values.
    fn write(&mut self, planes: &mut [&mut [f32]]) -> io::Result<()>;
    fn finish(self: Box<Self>) -> io::Result<()>;
}

/// Float to integer with rounding; 16 bit gets TPDF dither.
struct Quantizer {
    scale: f32,
    inverse_scale: f32,
    min: f32,
    max: f32,
    dither: bool,
    seed: u32,
}

impl Quantizer {
    fn new(bits: u32) -> Self {
        let scale = (1i64 << (bits - 1)) as f32;
        Self { scale, inverse_scale: 1.0 / scale, min: -scale, max: scale - 1.0, dither: bits <= 16, seed: 0x9E37_79B9 }
    }

    fn random(&mut self) -> f32 {
        // xorshift32, uniform in [0, 1)
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }

    fn quantize(&mut self, x: &mut f32) -> i32 {
        let noise = if self.dither { self.random() - self.random() } else { 0.0 };
        let value = (*x * self.scale + noise).round().clamp(self.min, self.max) as i32;
        *x = value as f32 * self.inverse_scale;
        value
    }
}

struct WavSink {
    writer: hound::WavWriter<BufWriter<File>>,
    quantizer: Option<Quantizer>,
}

impl WavSink {
    fn create(file: File, channels: usize, rate: u32, output: Output) -> Result<Self, Problem> {
        let (bits, sample_format, quantizer) = match output {
            Output::Int(bits) => (bits as u16, hound::SampleFormat::Int, Some(Quantizer::new(bits))),
            Output::Float => (32, hound::SampleFormat::Float, None),
        };
        let spec = hound::WavSpec { channels: channels as u16, sample_rate: rate, bits_per_sample: bits, sample_format };
        let writer = hound::WavWriter::new(BufWriter::new(file), spec).map_err(failed)?;
        Ok(Self { writer, quantizer })
    }
}

impl Sink for WavSink {
    fn write(&mut self, planes: &mut [&mut [f32]]) -> io::Result<()> {
        let to_io = |e: hound::Error| io::Error::other(e.to_string());
        match &mut self.quantizer {
            Some(q) => {
                for i in 0..planes[0].len() {
                    for plane in planes.iter_mut() {
                        self.writer.write_sample(q.quantize(&mut plane[i])).map_err(to_io)?;
                    }
                }
            }
            None => {
                for i in 0..planes[0].len() {
                    for plane in planes.iter() {
                        self.writer.write_sample(plane[i]).map_err(to_io)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        self.writer.finalize().map_err(|e| io::Error::other(e.to_string()))
    }
}

/// AIFF: big-endian integer PCM. The sizes are patched in when the file is finished.
struct AiffSink {
    file: BufWriter<File>,
    channels: usize,
    bytes: usize,
    quantizer: Quantizer,
    frames: u64,
}

impl AiffSink {
    fn create(file: File, channels: usize, rate: u32, bits: u32) -> Result<Self, Problem> {
        let mut file = BufWriter::new(file);
        let header = aiff_header(channels, rate, bits, 0);
        file.write_all(&header).map_err(failed)?;
        Ok(Self { file, channels, bytes: bits as usize / 8, quantizer: Quantizer::new(bits), frames: 0 })
    }
}

/// FORM / COMM / SSND headers for `frames` frames (the SSND data follows).
fn aiff_header(channels: usize, rate: u32, bits: u32, frames: u64) -> Vec<u8> {
    let data = frames * channels as u64 * u64::from(bits / 8);
    let mut h = Vec::with_capacity(54);
    h.extend_from_slice(b"FORM");
    h.extend_from_slice(&((4 + 26 + 16 + data) as u32).to_be_bytes());
    h.extend_from_slice(b"AIFF");
    h.extend_from_slice(b"COMM");
    h.extend_from_slice(&18u32.to_be_bytes());
    h.extend_from_slice(&(channels as u16).to_be_bytes());
    h.extend_from_slice(&(frames as u32).to_be_bytes());
    h.extend_from_slice(&(bits as u16).to_be_bytes());
    h.extend_from_slice(&extended(f64::from(rate)));
    h.extend_from_slice(b"SSND");
    h.extend_from_slice(&((8 + data) as u32).to_be_bytes());
    h.extend_from_slice(&0u32.to_be_bytes()); // offset
    h.extend_from_slice(&0u32.to_be_bytes()); // block size
    h
}

/// A positive value as an 80-bit IEEE extended float (AIFF's sample rate field).
fn extended(value: f64) -> [u8; 10] {
    let mut out = [0u8; 10];
    if value <= 0.0 {
        return out;
    }
    let exponent = value.log2().floor() as i32;
    let mantissa = (value / 2f64.powi(exponent) * (1u64 << 63) as f64) as u64;
    out[..2].copy_from_slice(&((exponent + 16383) as u16).to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

impl Sink for AiffSink {
    fn write(&mut self, planes: &mut [&mut [f32]]) -> io::Result<()> {
        for i in 0..planes[0].len() {
            for plane in planes.iter_mut() {
                let v = self.quantizer.quantize(&mut plane[i]);
                let bytes = v.to_be_bytes();
                self.file.write_all(&bytes[4 - self.bytes..])?;
            }
        }
        self.frames += planes[0].len() as u64;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let header = aiff_header(self.channels, 0, (self.bytes * 8) as u32, self.frames);
        self.file.flush()?;
        let mut file = self.file.into_inner().map_err(|e| e.into_error())?;
        // Patch FORM size (offset 4), COMM frames (offset 22) and SSND size (offset 42).
        for (offset, range) in [(4u64, 4..8), (22, 22..26), (42, 42..46)] {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&header[range])?;
        }
        file.flush()
    }
}

/// FLAC, written frame by frame; STREAMINFO (totals, frame sizes, MD5) is rewritten at the end.
struct FlacSink {
    file: BufWriter<File>,
    config: flacenc::error::Verified<flacenc::config::Encoder>,
    info: flacenc::component::StreamInfo,
    block: usize,
    channels: usize,
    buffer: (flacenc::source::FrameBuf, flacenc::source::Context),
    pending: Vec<i32>,
    quantizer: Quantizer,
}

impl FlacSink {
    fn create(file: File, channels: usize, rate: u32, bits: u32) -> Result<Self, Problem> {
        use flacenc::error::Verify;
        let config = flacenc::config::Encoder::default().into_verified().map_err(|e| failed(format!("{e:?}")))?;
        let block = config.block_size;
        let mut info = flacenc::component::StreamInfo::new(rate as usize, channels, bits as usize).map_err(|e| failed(format!("{e:?}")))?;
        info.set_block_sizes(block, block).map_err(|e| failed(format!("{e:?}")))?;
        let buffer = (flacenc::source::FrameBuf::with_size(channels, block).map_err(|e| failed(format!("{e:?}")))?, flacenc::source::Context::new(bits as usize, channels));
        let mut file = BufWriter::new(file);
        file.write_all(&flac_header(&info)?).map_err(failed)?;
        Ok(Self { file, config, info, block, channels, buffer, pending: Vec::new(), quantizer: Quantizer::new(bits) })
    }

    /// Encodes `pending` (a full block, or the last partial one) as one frame.
    fn encode_pending(&mut self) -> io::Result<()> {
        use flacenc::component::BitRepr;
        use flacenc::source::Fill;
        let err = |e: String| io::Error::other(e);
        self.buffer.fill_interleaved(&self.pending).map_err(|e| err(format!("{e:?}")))?;
        let number = self.buffer.1.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.buffer.0, number, &self.info).map_err(|e| err(format!("{e:?}")))?;
        self.info.update_frame_info(&frame);
        let mut sink = flacenc::bitsink::ByteSink::new();
        frame.write(&mut sink).map_err(|e| err(format!("{e:?}")))?;
        self.file.write_all(sink.as_slice())?;
        self.pending.clear();
        Ok(())
    }
}

/// "fLaC" and the STREAMINFO block (the only metadata block; tags are added afterwards).
fn flac_header(info: &flacenc::component::StreamInfo) -> Result<Vec<u8>, Problem> {
    use flacenc::component::BitRepr;
    let mut sink = flacenc::bitsink::ByteSink::new();
    info.write(&mut sink).map_err(|e| failed(format!("{e:?}")))?;
    let body = sink.as_slice();
    if body.len() != 34 {
        return Err(failed(format!("unexpected STREAMINFO size {}", body.len())));
    }
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]); // last metadata block, type 0, 34 bytes
    out.extend_from_slice(body);
    Ok(out)
}

impl Sink for FlacSink {
    fn write(&mut self, planes: &mut [&mut [f32]]) -> io::Result<()> {
        let block_samples = self.block * self.channels;
        for i in 0..planes[0].len() {
            for plane in planes.iter_mut() {
                let v = self.quantizer.quantize(&mut plane[i]);
                self.pending.push(v);
                if self.pending.len() == block_samples {
                    self.encode_pending()?;
                }
            }
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.encode_pending()?;
        }
        let total = self.buffer.1.total_samples();
        self.info.set_total_samples(total);
        // The spec's block sizes leave out the last, shorter frame; a fixed-size stream has min = max.
        self.info.set_block_sizes(self.block, self.block).map_err(|e| io::Error::other(format!("{e:?}")))?;
        self.info.set_md5_digest(&self.buffer.1.md5_digest());
        let header = flac_header(&self.info).map_err(|p| io::Error::other(p.reason().to_owned()))?;
        self.file.flush()?;
        let mut file = self.file.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_meter_includes_the_last_inter_sample_peak() {
        // Two equal samples reconstruct above either sample between them. At EOF the detector
        // has not seen that interval yet. Finalizing must not add silence to loudness or length.
        for gain in [1.0f32, 0.001] {
            let mut input = vec![0.0; 48000];
            input[47998..].fill(0.7 * gain);
            let mut meter = Meter::new(48000, 1);
            meter.push(&[&input]);
            let loudness = meter.loudness.integrated();
            let levels = meter.finish();
            assert!((levels.true_peak_db - db(gain) + 1.0).abs() < 0.03, "{} dBTP", levels.true_peak_db);
            assert!((levels.sample_peak_db - db(gain) + 3.09804).abs() < 1e-4);
            assert_eq!(levels.integrated_lufs, loudness);
            assert_eq!(levels.frames, input.len() as u64);
        }
    }

    /// An integer stereo WAV: a quiet 1 kHz tone (below the limiter's threshold), with a title tag.
    fn source(dir: &Path, bits: u16) -> (PathBuf, Vec<f32>) {
        let path = dir.join("song.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48000, bits_per_sample: bits, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        let tone: Vec<f32> = (0..48000).map(|i| 0.25 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48000.0).sin()).collect();
        for &x in &tone {
            let v = (x * (1i32 << (bits - 1)) as f32).round() as i32;
            writer.write_sample(v).unwrap();
            writer.write_sample(-v).unwrap();
        }
        writer.finalize().unwrap();
        use lofty::prelude::*;
        let mut tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
        tag.set_title("Test Title".into());
        tag.save_to_path(&path, lofty::config::WriteOptions::default()).unwrap();
        (path, tone)
    }

    /// Left channel and sample rate of any readable file.
    fn decode_left(path: &Path) -> (Vec<f32>, u32) {
        let audio = decode(path, u64::MAX, &AtomicBool::new(false), &|_| {}).unwrap_or_else(|p| panic!("{}: {p}", path.display())).unwrap();
        (audio.planar[0].clone(), audio.rate)
    }

    fn title(path: &Path) -> Option<String> {
        use lofty::prelude::*;
        let file = lofty::read_from_path(path).ok()?;
        file.tags().iter().find_map(|t| t.title().map(|s| s.to_string()))
    }

    #[test]
    fn exports_and_replaces_keeping_length_alignment_and_tags() {
        let dir = std::env::temp_dir().join(format!("miniloud-batch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("song.wav");
        let settings = Settings { threshold_db: 0.0, output_db: -1.0, ..Settings::default() };
        let gain = 10f32.powf(-1.0 / 20.0);
        let cancel = AtomicBool::new(false);
        let quiet = |_: f32| {};

        for (bits, format) in [(16, Format::Flac), (16, Format::Wav), (16, Format::Aiff), (24, Format::Flac), (24, Format::Wav), (24, Format::Aiff)] {
            let (src, tone) = source(&dir, bits);
            let out = dir.join(format!("export-{format:?}-{bits}"));
            let plan = Plan { root: dir.clone(), files: vec![src.clone()], mode: Mode::Export(out.clone()), format, keep_tags: true };
            let report = process(&plan, &src, settings, &cancel, &quiet).unwrap_or_else(|p| panic!("{format:?}: {p}"));
            let dest = destination(&plan, &src);
            let (left, rate) = decode_left(&dest);
            assert_eq!((left.len(), rate), (tone.len(), 48000), "{format:?}: length and rate");
            // Below the threshold the limiter only applies the output gain: same samples, no shift.
            let error = left.iter().zip(&tone).skip(2000).map(|(y, x)| (y - x * gain).abs()).fold(0.0f32, f32::max);
            assert!(error < 1e-4, "{format:?}: misaligned or changed, error {error}");
            assert_eq!(title(&dest).as_deref(), Some("Test Title"), "{format:?}: tag");
            // The report measured the source and the output: 1 dB apart, no reduction.
            assert!((report.input.integrated_lufs - report.output.integrated_lufs - 1.0).abs() < 0.1, "{format:?}: {report:?}");
            assert!(report.reduction_db < 0.01, "{format:?}: reduction {}", report.reduction_db);
            assert_eq!(report.output.frames, tone.len() as u64, "{format:?}: frames measured");
            assert_eq!(report.output, analyze(&dest, &cancel, &quiet).unwrap(), "{format:?}/{bits}: report matches written PCM");
            if format == Format::Flac && bits == 16 {
                use lofty::prelude::*;
                let mut comments = lofty::ogg::tag::VorbisComments::default();
                comments.set_title("Test Title".into());
                comments.insert("BPM".into(), "123.45".into());
                comments.insert("DJ_CUSTOM".into(), "keep this cue note".into());
                comments.save_to_path(&dest, lofty::config::WriteOptions::default()).unwrap();
                let copied = dir.join("native-tags.flac");
                fs::copy(&dest, &copied).unwrap();
                copy_tags(&dest, &copied).unwrap();
                let native = lofty::flac::FlacFile::read_from(&mut File::open(&copied).unwrap(), lofty::config::ParseOptions::new()).unwrap();
                assert_eq!(native.vorbis_comments().unwrap().get("BPM"), Some("123.45"));
                assert_eq!(native.vorbis_comments().unwrap().get("DJ_CUSTOM"), Some("keep this cue note"));
                copy_tags(&dest, &src).unwrap();
                let saved = lofty::read_from_path(&src).unwrap();
                let id3 = lofty::id3::v2::Id3v2Tag::from(saved.tag(lofty::tag::TagType::Id3v2).unwrap().clone());
                assert_eq!(id3.get_user_text("BPM"), Some("123.45"));
                assert_eq!(id3.get_user_text("DJ_CUSTOM"), Some("keep this cue note"));
                assert_eq!(id3.title().as_deref(), Some("Test Title"));
            }
        }

        // Replace with a backup: the backup is the original; a second run keeps that backup.
        let original = fs::read(&src).unwrap();
        let backup = dir.join("backup");
        let plan = Plan { root: dir.clone(), files: vec![src.clone()], mode: Mode::ReplaceWithBackup(backup.clone()), format: Format::Same, keep_tags: true };
        let second = dir.join("second");
        fs::create_dir(&second).unwrap();
        let other = second.join("song.wav");
        fs::copy(&src, &other).unwrap();
        let other_plan = Plan { root: second, files: vec![other.clone()], ..plan.clone() };
        let jobs = [(&plan, src.as_path()), (&other_plan, other.as_path())];
        assert!(validate(jobs.into_iter(), &cancel).is_err(), "two inputs must not share a backup");
        assert!(!backup.exists());
        assert!(process(&plan, &src, settings, &cancel, &quiet).is_ok());
        assert_eq!(fs::read(backup.join("song.wav")).unwrap(), original, "backup holds the original");
        assert_ne!(fs::read(&src).unwrap(), original, "the source was replaced");
        assert!(process(&plan, &src, settings, &cancel, &quiet).is_ok());
        assert_eq!(fs::read(backup.join("song.wav")).unwrap(), original, "an existing backup is never overwritten");
        let processed = fs::read(&src).unwrap();
        fs::write(backup.join("song.wav"), vec![0; original.len()]).unwrap();
        assert!(process(&plan, &src, settings, &cancel, &quiet).is_err(), "reject a changed backup of the same size");
        assert_eq!(fs::read(&src).unwrap(), processed);
        assert_eq!(title(&src).as_deref(), Some("Test Title"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The drive search lands within its tolerance, whether the audio is in memory or streamed, and
    /// the search's loudness matches what the file path writes.
    #[test]
    fn finds_the_drive_for_a_loudness_target() {
        let dir = std::env::temp_dir().join(format!("miniloud-target-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (src, _) = source(&dir, 24);
        let cancel = AtomicBool::new(false);
        let settings = Settings::default();
        let input = analyze(&src, &cancel, &|_| {}).unwrap();
        let target = input.integrated_lufs + 8.0; // needs real limiting: the tone peaks at -12 dBFS
        let found = find_drive(&src, settings, target, 0.05, &cancel, &|_, _| {}).unwrap();
        assert!(found.reached && (found.lufs - target).abs() <= 0.05, "{found:?} for {target}");
        let streamed = find_drive_within(0, &src, settings, target, 0.05, &cancel, &|_, _| {}).unwrap();
        assert_eq!(found, streamed, "memory and streamed searches agree");
        let out = dir.join("out");
        let plan = Plan { root: dir.clone(), files: vec![src.clone()], mode: Mode::Export(out), format: Format::Wav, keep_tags: false };
        let progress = Arc::new(Progress::default());
        start(plan.clone(), settings, Some(target), progress.clone()).join().unwrap();
        let FileState::Done(report) = progress.files.lock().unwrap()[0].clone() else { panic!("target batch failed") };
        assert_eq!(report.output, analyze(&destination(&plan, &src), &cancel, &|_| {}).unwrap());
        assert!((report.output.integrated_lufs - found.lufs).abs() < 0.02, "written {} vs searched {}", report.output.integrated_lufs, found.lufs);
        assert!(report.output.true_peak_db <= settings.output_db + 0.05, "true peak {}", report.output.true_peak_db);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A float WAV stays 32 bit float; a cancel leaves no temporary file behind.
    #[test]
    fn keeps_float_wav_and_cleans_up_a_cancel() {
        let dir = std::env::temp_dir().join(format!("miniloud-float-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("float.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 48000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut writer = hound::WavWriter::create(&src, spec).unwrap();
        for i in 0..48000 {
            let x = 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 48000.0).sin();
            writer.write_sample(x).unwrap();
            writer.write_sample(x).unwrap();
        }
        writer.finalize().unwrap();
        let out = dir.join("out");
        let plan = Plan { root: dir.clone(), files: vec![src.clone()], mode: Mode::Export(out.clone()), format: Format::Same, keep_tags: false };
        process(&plan, &src, Settings::default(), &AtomicBool::new(false), &|_| {}).unwrap();
        let written = hound::WavReader::open(out.join("float.wav")).unwrap().spec();
        let dest = destination(&plan, &src);
        fs::write(&dest, b"previous export").unwrap();
        assert!(process(&plan, &src, Settings::default(), &AtomicBool::new(false), &|_| {}).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"previous export");
        assert_eq!((written.sample_format, written.bits_per_sample), (hound::SampleFormat::Float, 32));
        // Cancelled between blocks: the problem says so and nothing is left in the output folder.
        let again = dir.join("again");
        let plan = Plan { mode: Mode::Export(again.clone()), ..plan };
        let cancel = AtomicBool::new(false);
        let result = process(&plan, &src, Settings::default(), &cancel, &|_| cancel.store(true, Ordering::Relaxed));
        assert_eq!(result, Err(Problem::Cancelled));
        assert_eq!(fs::read_dir(&again).unwrap().count(), 0, "no temporary file left");
        let _ = fs::remove_dir_all(&dir);
    }
}
