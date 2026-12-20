//! Offline compatibility copies. FFmpeg with libsoxr must be available on PATH.
//! Conversion never edits a device library or source file; VirtualDJ must export the results again.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use miniloud_batch::{self as batch, FileState, Mode, Plan, Problem, Progress, Report};

fn fail(e: impl std::fmt::Display) -> Problem {
    Problem::Failed(e.to_string())
}

pub fn extension(source: &Path, keep_flac: bool) -> &'static str {
    if keep_flac && source.extension().is_some_and(|s| s.eq_ignore_ascii_case("flac")) {
        "flac"
    } else {
        "wav"
    }
}

fn ffmpeg(args: &[std::ffi::OsString], log: &Path, seconds: f64, cancel: &AtomicBool, progress: &(dyn Fn(f32) + Sync)) -> Result<(), Problem> {
    let mut command = Command::new("ffmpeg");
    command
        .args(["-hide_banner", "-nostdin", "-v", "error", "-nostats", "-n", "-progress", "pipe:1"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(File::create(log).map_err(fail)?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn().map_err(|e| fail(format!("FFmpeg with libsoxr must be installed and on PATH: {e}")))?;
    let stdout = child.stdout.take().unwrap();
    let result = thread::scope(|scope| {
        scope.spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(micros) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
                    progress((micros / 1e6 / seconds.max(0.001)).clamp(0.0, 1.0) as f32);
                }
            }
        });
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(Problem::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(Some(_)) => {
                    let text = fs::read_to_string(log).unwrap_or_default();
                    break Err(fail(format!("Conversion failed: {}", text.chars().take(1200).collect::<String>())));
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(fail(error));
                }
            }
        }
    });
    result
}

/// Convert one track through float PCM first, so resampling peaks cannot clip the integer output.
pub fn file(
    source: &Path,
    dest: &Path,
    rate: u32,
    keep_flac: bool,
    work: &Path,
    cancel: &AtomicBool,
    progress: &(dyn Fn(f32) + Sync),
) -> Result<Report, Problem> {
    if ![44100, 48000].contains(&rate) {
        return Err(fail("Choose 44.1 or 48 kHz."));
    }
    if dest.exists() {
        return Err(fail("Output already exists; no file was overwritten."));
    }
    let input = batch::analyze(source, cancel, &|share| progress(share * 0.15))?;
    let flac = extension(source, keep_flac) == "flac";
    if flac {
        let (source_rate, bits, channels) = crate::usb::flac_format(source)?;
        if [44100, 48000].contains(&source_rate) && [16, 24].contains(&bits) && (1..=2).contains(&channels) {
            let copied = work.join("copied.flac");
            let result = (|| {
                batch::verified_copy(source, &copied, cancel)?;
                if cancel.load(Ordering::Relaxed) {
                    return Err(Problem::Cancelled);
                }
                if dest.exists() {
                    return Err(fail("Output already exists; no file was overwritten."));
                }
                batch::publish_new(&copied, dest).map_err(fail)?;
                progress(1.0);
                Ok(Report { input, output: input, reduction_db: 0.0 })
            })();
            if copied.exists() {
                fs::remove_file(copied).map_err(fail)?;
            }
            return result;
        }
    }
    if input.seconds() * f64::from(rate) * input.channels as f64 * 3.0 > (u32::MAX as f64 - 1_048_576.0) {
        return Err(fail("The WAV would exceed the CDJ RIFF size limit; split this recording first."));
    }
    let float = work.join("resampled.wav");
    let written = work.join(if flac { "converted.flac" } else { "converted.wav" });
    let log = work.join("ffmpeg.log");
    let result = (|| {
        let filter = format!("aresample={rate}:resampler=soxr:precision=28");
        ffmpeg(
            &[
                "-i".into(),
                source.as_os_str().into(),
                "-map".into(),
                "0:a:0".into(),
                "-vn".into(),
                "-map_metadata".into(),
                "-1".into(),
                "-af".into(),
                filter.into(),
                "-c:a".into(),
                "pcm_f32le".into(),
                float.as_os_str().into(),
            ],
            &log,
            input.seconds(),
            cancel,
            &|share| progress(0.15 + share * 0.3),
        )?;
        let resampled = batch::analyze(&float, cancel, &|share| progress(0.45 + share * 0.15))?;
        let gain = (-0.1 - resampled.sample_peak_db).min(0.0);
        let filter = format!("volume={gain}dB,aresample=osf=s32:output_sample_bits=24:dither_method=triangular");
        let mut encode = vec![
            "-i".into(),
            float.as_os_str().into(),
            "-map".into(),
            "0:a:0".into(),
            "-map_metadata".into(),
            "-1".into(),
            "-af".into(),
            filter.into(),
            "-c:a".into(),
            if flac { "flac" } else { "pcm_s24le" }.into(),
        ];
        if flac {
            encode.extend(["-sample_fmt".into(), "s32".into(), "-bits_per_raw_sample".into(), "24".into(), "-compression_level".into(), "5".into()]);
        } else {
            encode.extend(["-rf64".into(), "never".into()]);
        }
        encode.push(written.as_os_str().into());
        ffmpeg(&encode, &log, resampled.seconds(), cancel, &|share| progress(0.6 + share * 0.2))?;
        batch::copy_tags(source, &written).map_err(fail)?;
        let output = batch::analyze(&written, cancel, &|share| progress(0.8 + share * 0.2))?;
        if output.rate != rate || output.channels != input.channels || output.frames != resampled.frames {
            return Err(fail("Converted output does not match the requested audio format or length."));
        }
        if output.sample_peak_db > 0.0 {
            return Err(fail("Converted output exceeds full scale."));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Problem::Cancelled);
        }
        if dest.exists() {
            return Err(fail("Output already exists; no file was overwritten."));
        }
        batch::publish_new(&written, dest).map_err(fail)?;
        Ok(Report { input, output, reduction_db: -gain })
    })();
    for path in [&float, &written, &log] {
        if path.exists() {
            fs::remove_file(path).map_err(fail)?;
        }
    }
    result
}

fn conversion_paths(plan: &Plan, source: &Path, keep_flac: bool) -> (PathBuf, PathBuf) {
    let dest = batch::destination(plan, source).with_extension(extension(source, keep_flac));
    let work = dest.with_file_name(".miniloud-convert-work");
    (dest, work)
}

pub fn start(plan: Plan, rate: u32, keep_flac: bool, progress: Arc<Progress>) -> JoinHandle<()> {
    progress.total.store(plan.files.len(), Ordering::Relaxed);
    *progress.files.lock().unwrap() = vec![FileState::Waiting; plan.files.len()];
    thread::spawn(move || {
        if !progress.prepare(&plan, |plan, src| conversion_paths(plan, src, keep_flac)) {
            return;
        }
        for (i, source) in plan.files.iter().enumerate() {
            if progress.cancel.load(Ordering::Relaxed) {
                break;
            }
            let result = (|| {
                let Mode::Export(root) = &plan.mode else {
                    return Err(fail("Compatibility conversion only writes new copies."));
                };
                let src_root = fs::canonicalize(&plan.root).map_err(fail)?;
                let out_root = fs::canonicalize(root).map_err(fail)?;
                if src_root.starts_with(&out_root) || out_root.starts_with(&src_root) {
                    return Err(fail("Choose an output folder outside the source."));
                }
                let (dest, work) = conversion_paths(&plan, source, keep_flac);
                fs::create_dir_all(dest.parent().unwrap()).map_err(fail)?;
                fs::create_dir(&work).map_err(|e| fail(format!("Conversion work folder: {e}")))?;
                progress.files.lock().unwrap()[i] = FileState::Working(0.0);
                let converted = file(source, &dest, rate, keep_flac, &work, &progress.cancel, &|share| {
                    progress.files.lock().unwrap()[i] = FileState::Working(share);
                });
                fs::remove_dir(&work).map_err(fail)?;
                converted
            })();
            let (state, counter) = match result {
                Ok(report) => (FileState::Done(report), &progress.done),
                Err(Problem::Skipped(reason)) => (FileState::Skipped(reason), &progress.skipped),
                Err(Problem::Cancelled) => (FileState::Skipped("cancelled".into()), &progress.skipped),
                Err(Problem::Failed(reason)) => (FileState::Failed(reason), &progress.failed),
            };
            progress.files.lock().unwrap()[i] = state;
            counter.fetch_add(1, Ordering::Relaxed);
        }
        progress.finished.store(true, Ordering::Relaxed);
    })
}
