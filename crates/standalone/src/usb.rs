//! CDJ export processing. Preserve device libraries and embedded DJ metadata.
//! WAV/AIFF keep their container; FLAC keeps metadata except obsolete codec seek offsets.
//! MP3/M4A and other containers stay unchanged. Analysis files are never rewritten here.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use miniloud_batch::{self as batch, FileState, Format, Mode, Plan, Problem, Progress};
use miniloud_dsp::Settings;

type Result<T> = std::result::Result<T, Problem>;

#[derive(Default)]
pub struct Status {
    pub message: String,
    pub error: bool,
}

fn fail(e: impl std::fmt::Display) -> Problem {
    Problem::Failed(e.to_string())
}
fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Problem::Cancelled)
    } else {
        Ok(())
    }
}

fn plain(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(fail)?;
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let link = meta.file_type().is_symlink();
    if link {
        return Err(fail(format!("Links are not allowed in a USB export: {}", path.display())));
    }
    Ok(meta)
}

/// Relative paths, including empty directories. Never follow a junction or symbolic link.
fn inventory(root: &Path, cancel: &AtomicBool) -> Result<Vec<(PathBuf, bool)>> {
    plain(root)?;
    let library = root.join("PIONEER/rekordbox");
    if !library.join("export.pdb").is_file() && !library.join("exportLibrary.db").is_file() {
        return Err(fail("Choose the export root containing PIONEER/rekordbox and its device library."));
    }
    let mut result = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        check(cancel)?;
        for entry in fs::read_dir(root.join(&relative)).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if relative.as_os_str().is_empty()
                && ["system volume information", "$recycle.bin", ".spotlight-v100", ".trashes", ".fseventsd"].contains(&name.as_str())
            {
                continue;
            }
            if name.starts_with(".miniloud-usb-") {
                return Err(fail("This export contains an unfinished MINILOUD USB job. Inspect it before continuing."));
            }
            let rel = relative.join(entry.file_name());
            let meta = plain(&entry.path())?;
            if !meta.is_file() && !meta.is_dir() {
                return Err(fail("Unsupported entry in USB export"));
            }
            result.push((rel.clone(), meta.is_dir()));
            if meta.is_dir() {
                pending.push(rel);
            }
        }
    }
    result.sort();
    Ok(result)
}

pub fn scan(root: &Path) -> Result<Vec<PathBuf>> {
    Ok(inventory(root, &AtomicBool::new(false))?
        .into_iter()
        .filter_map(|(rel, dir)| {
            let library = rel.components().next().is_some_and(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("PIONEER"));
            (!dir && !library && batch::is_audio(&rel)).then(|| root.join(rel))
        })
        .collect())
}

pub fn supported(path: &Path) -> bool {
    matches!(path.extension().and_then(|s| s.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("wav" | "aif" | "aiff" | "flac"))
}

/// Copy and backup destinations must be empty, separate directories, including after resolving links.
pub fn destination_check(root: &Path, dest: &Path) -> Result<()> {
    plain(dest)?;
    let root = fs::canonicalize(root).map_err(fail)?;
    let dest = fs::canonicalize(dest).map_err(fail)?;
    if dest.starts_with(&root) || root.starts_with(&dest) {
        return Err(fail("Choose an empty folder outside the source export."));
    }
    if fs::read_dir(dest).map_err(fail)?.next().is_some() {
        return Err(fail("The copy or backup folder must be empty."));
    }
    Ok(())
}

/// Copy without overwriting, then read back and compare. Detect source changes during copying.
pub(crate) fn verified_copy(src: &Path, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let before = plain(src)?;
    let mut input = File::open(src).map_err(fail)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(dest).map_err(fail)?;
    let mut data = vec![0u8; 256 * 1024];
    loop {
        check(cancel)?;
        let n = input.read(&mut data).map_err(fail)?;
        if n == 0 {
            break;
        }
        output.write_all(&data[..n]).map_err(fail)?;
    }
    output.sync_all().map_err(fail)?;
    drop(output);
    let mut copy = File::open(dest).map_err(fail)?;
    input.seek(SeekFrom::Start(0)).map_err(fail)?;
    let mut other = vec![0u8; data.len()];
    loop {
        check(cancel)?;
        let n = input.read(&mut data).map_err(fail)?;
        if n == 0 {
            break;
        }
        copy.read_exact(&mut other[..n]).map_err(fail)?;
        if data[..n] != other[..n] {
            return Err(fail("Copy verification failed; the source has not been processed."));
        }
    }
    let after = plain(src)?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() || copy.metadata().map_err(fail)?.len() != after.len() {
        return Err(fail("Source changed while copying. Close VirtualDJ/rekordbox and export again."));
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
struct Pcm {
    offset: u64,
    bytes: u64,
    format: Vec<u8>,
}

/// Delimit the payload, rejecting unsupported or ambiguous layouts rather than rebuilding metadata.
fn pcm(path: &Path) -> Result<Pcm> {
    let mut file = File::open(path).map_err(fail)?;
    let length = file.metadata().map_err(fail)?.len();
    let mut header = [0; 12];
    file.read_exact(&mut header).map_err(fail)?;
    let wav = &header[..4] == b"RIFF" && &header[8..] == b"WAVE";
    let aiff = &header[..4] == b"FORM" && &header[8..] == b"AIFF";
    if !wav && !aiff {
        return Err(Problem::Skipped("USB mode supports PCM WAV and AIFF; this container is kept unchanged.".into()));
    }
    let number = |bytes: [u8; 4]| if wav { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) };
    let end = number(header[4..8].try_into().unwrap()) as u64 + 8;
    if end > length || end < 12 {
        return Err(fail("Invalid PCM container length"));
    }
    let mut format = None;
    let mut audio = None;
    let mut at = 12u64;
    while at + 8 <= end {
        file.seek(SeekFrom::Start(at)).map_err(fail)?;
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk).map_err(fail)?;
        let size = number(chunk[4..].try_into().unwrap()) as u64;
        let next = at + 8 + size + (size & 1);
        if next > end {
            return Err(fail("PCM chunk exceeds its container"));
        }
        if (wav && &chunk[..4] == b"fmt ") || (aiff && &chunk[..4] == b"COMM") {
            if format.is_some() || !(16..=64).contains(&size) {
                return Err(fail("Unsupported PCM format chunk"));
            }
            let mut bytes = vec![0; size as usize];
            file.read_exact(&mut bytes).map_err(fail)?;
            if wav {
                let mut code = u16::from_le_bytes(bytes[..2].try_into().unwrap());
                let bits = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
                if code == 0xfffe
                    && bytes.len() >= 40
                    && bytes[24..40] == [1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]
                    && u16::from_le_bytes(bytes[18..20].try_into().unwrap()) == bits
                {
                    code = 1;
                    bytes[..2].copy_from_slice(&1u16.to_le_bytes());
                }
                if code != 1 || ![16, 24].contains(&bits) {
                    return Err(Problem::Skipped("USB mode preserves 16/24-bit integer PCM only.".into()));
                }
                bytes.truncate(16); // cbSize/padding stay in the original container.
            } else if size != 18 || ![16, 24].contains(&u16::from_be_bytes(bytes[6..8].try_into().unwrap())) {
                return Err(Problem::Skipped("USB mode preserves 16/24-bit AIFF PCM only.".into()));
            }
            format = Some(bytes);
        } else if (wav && &chunk[..4] == b"data") || (aiff && &chunk[..4] == b"SSND") {
            if audio.is_some() {
                return Err(fail("Multiple audio chunks are not supported"));
            }
            if wav {
                audio = Some((at + 8, size));
            } else {
                if size < 8 {
                    return Err(fail("Invalid AIFF sound chunk"));
                }
                let mut sound = [0; 8];
                file.read_exact(&mut sound).map_err(fail)?;
                let offset = u32::from_be_bytes(sound[..4].try_into().unwrap()) as u64;
                if offset > size - 8 {
                    return Err(fail("Invalid AIFF audio offset"));
                }
                audio = Some((at + 16 + offset, size - 8 - offset));
            }
        }
        at = next;
    }
    let (offset, bytes) = audio.ok_or_else(|| fail("No PCM audio chunk"))?;
    Ok(Pcm { offset, bytes, format: format.ok_or_else(|| fail("No PCM format chunk"))? })
}

/// Build a replacement with the original container, including unknown chunks and DJ tags.
fn transplant(original: &Path, rendered: &Path, joined: &Path, cancel: &AtomicBool) -> Result<()> {
    if original.extension().is_some_and(|s| s.eq_ignore_ascii_case("flac")) {
        return transplant_flac(original, rendered, joined, cancel);
    }
    let before = pcm(original)?;
    let after = pcm(rendered)?;
    if before.format != after.format || before.bytes != after.bytes {
        return Err(fail("Audio format or frame count changed; the original was kept."));
    }
    verified_copy(original, joined, cancel)?;
    let mut input = File::open(rendered).map_err(fail)?;
    let mut output = OpenOptions::new().write(true).open(joined).map_err(fail)?;
    input.seek(SeekFrom::Start(after.offset)).map_err(fail)?;
    output.seek(SeekFrom::Start(before.offset)).map_err(fail)?;
    let mut remaining = before.bytes;
    let mut data = vec![0; 256 * 1024];
    while remaining > 0 {
        check(cancel)?;
        let n = remaining.min(data.len() as u64) as usize;
        input.read_exact(&mut data[..n]).map_err(fail)?;
        output.write_all(&data[..n]).map_err(fail)?;
        remaining -= n as u64;
    }
    output.sync_all().map_err(fail)?;
    Ok(())
}

struct Flac {
    blocks: Vec<(u8, u64, u32)>,
    audio: u64,
    info: [u8; 34],
}

pub(crate) fn flac_format(path: &Path) -> Result<(u32, u32, usize)> {
    let packed = u64::from_be_bytes(flac(path)?.info[10..18].try_into().unwrap());
    Ok(((packed >> 44) as u32, ((packed >> 36) & 31) as u32 + 1, ((packed >> 41) & 7) as usize + 1))
}

fn flac(path: &Path) -> Result<Flac> {
    let mut file = File::open(path).map_err(fail)?;
    let size = file.metadata().map_err(fail)?.len();
    let mut magic = [0; 4];
    file.read_exact(&mut magic).map_err(fail)?;
    if &magic != b"fLaC" {
        return Err(Problem::Skipped("USB mode requires a native FLAC container.".into()));
    }
    let mut blocks = Vec::new();
    let mut info = [0; 34];
    loop {
        if blocks.len() >= 4096 {
            return Err(fail("Too many FLAC metadata blocks"));
        }
        let mut header = [0; 4];
        file.read_exact(&mut header).map_err(fail)?;
        let kind = header[0] & 0x7f;
        let length = u32::from_be_bytes([0, header[1], header[2], header[3]]);
        let at = file.stream_position().map_err(fail)?;
        if at + u64::from(length) > size || kind == 127 {
            return Err(fail("Invalid FLAC metadata block"));
        }
        if blocks.is_empty() {
            if kind != 0 || length != 34 {
                return Err(fail("Invalid FLAC stream information"));
            }
            file.read_exact(&mut info).map_err(fail)?;
        } else if kind == 0 {
            return Err(fail("Duplicate FLAC stream information"));
        }
        blocks.push((kind, at, length));
        file.seek(SeekFrom::Start(at + u64::from(length))).map_err(fail)?;
        if header[0] & 0x80 != 0 {
            return Ok(Flac { blocks, audio: at + u64::from(length), info });
        }
    }
}

fn copy_range(input: &mut File, output: &mut File, start: u64, bytes: u64, cancel: &AtomicBool) -> Result<()> {
    input.seek(SeekFrom::Start(start)).map_err(fail)?;
    let mut remaining = bytes;
    let mut buffer = vec![0; 256 * 1024];
    while remaining > 0 {
        check(cancel)?;
        let n = remaining.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n]).map_err(fail)?;
        output.write_all(&buffer[..n]).map_err(fail)?;
        remaining -= n as u64;
    }
    Ok(())
}

fn transplant_flac(original: &Path, rendered: &Path, joined: &Path, cancel: &AtomicBool) -> Result<()> {
    let before = flac(original)?;
    let after = flac(rendered)?;
    // Packed sample rate, channels, bit depth and total samples: time-based cues keep their positions.
    if before.info[10..18] != after.info[10..18] {
        return Err(fail("FLAC sample format or length changed; the original was kept."));
    }
    let mut source = File::open(original).map_err(fail)?;
    let mut audio = File::open(rendered).map_err(fail)?;
    let mut output = OpenOptions::new().write(true).create_new(true).open(joined).map_err(fail)?;
    output.write_all(b"fLaC").map_err(fail)?;
    // STREAMINFO must describe the new encoded frames/MD5; old SEEKTABLE byte offsets are invalid.
    // Comments, pictures, cuesheets, application blocks and padding retain their exact payload bytes.
    let metadata: Vec<_> = before.blocks.iter().filter(|(kind, _, _)| *kind != 0 && *kind != 3).collect();
    output.write_all(&[if metadata.is_empty() { 0x80 } else { 0 }, 0, 0, 34]).map_err(fail)?;
    output.write_all(&after.info).map_err(fail)?;
    for (i, &&(kind, at, size)) in metadata.iter().enumerate() {
        let bytes = size.to_be_bytes();
        output.write_all(&[kind | if i + 1 == metadata.len() { 0x80 } else { 0 }, bytes[1], bytes[2], bytes[3]]).map_err(fail)?;
        copy_range(&mut source, &mut output, at, u64::from(size), cancel)?;
    }
    let length = audio.metadata().map_err(fail)?.len();
    copy_range(&mut audio, &mut output, after.audio, length - after.audio, cancel)?;
    output.sync_all().map_err(fail)?;
    Ok(())
}

pub fn start(plan: Plan, settings: Settings, progress: Arc<Progress>, status: Arc<Mutex<Status>>) -> JoinHandle<()> {
    progress.total.store(plan.files.len(), Ordering::Relaxed);
    *progress.files.lock().unwrap() = vec![FileState::Waiting; plan.files.len()];
    thread::spawn(move || {
        let result = run(&plan, settings, &progress, &status);
        let mut state = status.lock().unwrap();
        match result {
            Ok(()) => {
                state.message =
                    "Finished. Review the results and check the copy on your CDJ; saved waveforms and gain analysis still describe the original audio.".into()
            }
            Err(error) => {
                state.message = format!("{} — completed replacements remain; the remaining files were not processed.", error);
                state.error = true;
            }
        }
        progress.finished.store(true, Ordering::Relaxed);
    })
}

fn run(plan: &Plan, settings: Settings, progress: &Progress, status: &Mutex<Status>) -> Result<()> {
    let entries = inventory(&plan.root, &progress.cancel)?;
    let copying = match &plan.mode {
        Mode::Export(p) | Mode::ReplaceWithBackup(p) => Some(p),
        Mode::Replace => None,
    };
    if let Some(dest) = copying {
        destination_check(&plan.root, dest)?;
        let snapshot: Vec<_> = entries
            .iter()
            .filter(|(_, directory)| !directory)
            .map(|(relative, _)| {
                let meta = plain(&plan.root.join(relative))?;
                Ok((relative.clone(), meta.len(), meta.modified().map_err(fail)?))
            })
            .collect::<Result<_>>()?;
        let marker = dest.join(".miniloud-usb-incomplete.txt");
        let mut marker_file = OpenOptions::new().write(true).create_new(true).open(&marker).map_err(fail)?;
        marker_file.write_all(b"Incomplete USB copy. Do not use for a performance. Original export has not been processed yet.\n").map_err(fail)?;
        for (i, (relative, directory)) in entries.iter().enumerate() {
            check(&progress.cancel)?;
            status.lock().unwrap().message = format!("Copying and verifying {}/{}: {}", i + 1, entries.len(), relative.display());
            let target = dest.join(relative);
            if *directory {
                fs::create_dir(&target).map_err(fail)?;
            } else {
                verified_copy(&plan.root.join(relative), &target, &progress.cancel)?;
            }
        }
        if inventory(&plan.root, &progress.cancel)? != entries {
            return Err(fail("The export changed during copying. Close VirtualDJ/rekordbox and retry into an empty folder."));
        }
        for (relative, bytes, modified) in snapshot {
            let meta = plain(&plan.root.join(relative))?;
            if meta.len() != bytes || meta.modified().map_err(fail)? != modified {
                return Err(fail("The export changed during copying; no audio was processed. Close VirtualDJ/rekordbox first."));
            }
        }
        drop(marker_file);
        fs::remove_file(marker).map_err(fail)?;
    }
    let root = if let Mode::Export(dest) = &plan.mode { dest } else { &plan.root };
    let work = root.join(".miniloud-usb-work");
    fs::create_dir(&work).map_err(fail)?;
    let result = (|| {
        for (i, source) in plan.files.iter().enumerate() {
            check(&progress.cancel)?;
            let relative = source.strip_prefix(&plan.root).map_err(fail)?;
            let file = root.join(relative);
            status.lock().unwrap().message = format!("Processing {}", relative.display());
            progress.files.lock().unwrap()[i] = FileState::Working(0.0);
            let rendered = work.join(file.file_name().ok_or_else(|| fail("Missing audio filename"))?);
            let joined = work.join("replacement.tmp");
            let output = (|| {
                if !supported(&file) {
                    return Err(Problem::Skipped("Kept unchanged: MP3/M4A need conversion before a new VirtualDJ export.".into()));
                }
                if file.extension().is_some_and(|s| s.eq_ignore_ascii_case("flac")) {
                    flac(&file)?;
                } else {
                    pcm(&file)?;
                } // Reject unsupported layouts before rendering.
                let export = Plan {
                    root: file.parent().unwrap().into(),
                    files: vec![file.clone()],
                    mode: Mode::Export(work.clone()),
                    format: Format::Same,
                    keep_tags: false,
                };
                let report = batch::process(&export, &file, settings, &progress.cancel, &|share| {
                    progress.files.lock().unwrap()[i] = FileState::Working(share);
                })?;
                transplant(&file, &rendered, &joined, &progress.cancel)?;
                check(&progress.cancel)?;
                fs::rename(&joined, &file).map_err(fail)?;
                Ok(report)
            })();
            // Only these two task-owned temporary files may be removed.
            for temporary in [&rendered, &joined] {
                if temporary.exists() {
                    fs::remove_file(temporary).map_err(fail)?;
                }
            }
            let (state, counter) = match output {
                Ok(report) => (FileState::Done(report), &progress.done),
                Err(Problem::Skipped(reason)) => (FileState::Skipped(reason), &progress.skipped),
                Err(Problem::Cancelled) => return Err(Problem::Cancelled),
                Err(Problem::Failed(reason)) => (FileState::Failed(reason), &progress.failed),
            };
            progress.files.lock().unwrap()[i] = state;
            counter.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    })();
    // Refuse to remove a nonempty work directory after any unexpected failure.
    let cleanup = fs::remove_dir(&work).map_err(fail);
    result.and(cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_precedes_replacement_and_preserves_library_and_unknown_pcm_metadata() {
        let base = std::env::temp_dir().join(format!("miniloud-usb-{}", std::process::id()));
        // create_dir refuses to reuse a previous failed run's evidence.
        fs::create_dir(&base).unwrap();
        let source = base.join("source");
        let backup = base.join("backup");
        fs::create_dir_all(source.join("PIONEER/rekordbox")).unwrap();
        fs::create_dir(source.join("Contents")).unwrap();
        fs::create_dir(&backup).unwrap();
        fs::write(source.join("PIONEER/rekordbox/export.pdb"), b"classic library and cues").unwrap();
        fs::write(source.join("PIONEER/rekordbox/exportLibrary.db"), b"OneLibrary and cues").unwrap();
        let file = source.join("Contents/test.wav");
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\xbb\0\0\0\x77\x01\0\x02\0\x10\0data".to_vec();
        let samples = 12_000u32;
        wav.extend((samples * 2).to_le_bytes());
        for i in 0..samples {
            wav.extend((((f64::from(i) * 0.03).sin() * 4000.0) as i16).to_le_bytes());
        }
        wav.extend(b"djmd\x06\0\0\0CUE123");
        let size = wav.len() as u32 - 8;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        fs::write(&file, &wav).unwrap();
        // Build AIFF/FLAC fixtures through the existing encoder, then add opaque DJ metadata.
        let mut audio_files = vec![file.clone()];
        for format in [Format::Aiff, Format::Flac] {
            let export =
                Plan { root: source.join("Contents"), files: vec![file.clone()], mode: Mode::Export(source.join("Contents")), format, keep_tags: false };
            batch::process(&export, &file, Settings::default(), &AtomicBool::new(false), &|_| {}).unwrap();
            let path = batch::destination(&export, &file);
            let mut bytes = fs::read(&path).unwrap();
            if format == Format::Aiff {
                bytes.extend(b"djmd\0\0\0\x06CUE123");
                let size = bytes.len() as u32 - 8;
                bytes[4..8].copy_from_slice(&size.to_be_bytes());
            } else {
                let layout = flac(&path).unwrap();
                let (_, at, _) = layout.blocks.last().unwrap();
                bytes[*at as usize - 4] &= 0x7f;
                // Application block and an old seek table; only the obsolete seek table is removed.
                let mut tail = vec![2, 0, 0, 6];
                tail.extend(b"CUE123");
                tail.extend([0x83, 0, 0, 18]);
                tail.extend([0u8; 18]);
                bytes.splice(layout.audio as usize..layout.audio as usize, tail);
            }
            fs::write(&path, bytes).unwrap();
            audio_files.push(path);
        }
        let compressed = source.join("Contents/unchanged.mp3");
        fs::write(&compressed, b"opaque compressed original").unwrap();
        let progress = Arc::new(Progress::default());
        let status = Arc::new(Mutex::new(Status::default()));
        let originals: Vec<_> = audio_files.iter().map(|path| fs::read(path).unwrap()).collect();
        let mut files = audio_files.clone();
        files.push(compressed.clone());
        let plan = Plan { root: source.clone(), files, mode: Mode::ReplaceWithBackup(backup.clone()), format: Format::Same, keep_tags: true };
        start(plan.clone(), Settings { threshold_db: -6.0, ..Settings::default() }, progress.clone(), status.clone()).join().unwrap();
        {
            let state = status.lock().unwrap();
            assert!(!state.error, "{}", state.message);
        }
        assert_eq!(progress.done.load(Ordering::Relaxed), 3, "{:?}", progress.files.lock().unwrap());
        assert_eq!(progress.skipped.load(Ordering::Relaxed), 1);
        assert_eq!(fs::read(backup.join("Contents/test.wav")).unwrap(), wav);
        let processed = fs::read(&file).unwrap();
        let region = pcm(&file).unwrap();
        assert_eq!(processed.len(), wav.len());
        assert_eq!(&processed[..region.offset as usize], &wav[..region.offset as usize]);
        assert_eq!(&processed[(region.offset + region.bytes) as usize..], &wav[(region.offset + region.bytes) as usize..]);
        assert_ne!(
            &processed[region.offset as usize..(region.offset + region.bytes) as usize],
            &wav[region.offset as usize..(region.offset + region.bytes) as usize]
        );
        for (path, original) in audio_files.iter().zip(&originals) {
            assert_eq!(fs::read(backup.join(path.strip_prefix(&source).unwrap())).unwrap(), *original);
            let bytes = fs::read(path).unwrap();
            assert_ne!(bytes, *original);
            if path.extension().unwrap() == "flac" {
                let layout = flac(path).unwrap();
                assert!(!layout.blocks.iter().any(|b| b.0 == 3));
                let (_, at, count) = layout.blocks.iter().find(|b| b.0 == 2).unwrap();
                assert_eq!(&bytes[*at as usize..*at as usize + *count as usize], b"CUE123");
            } else {
                let region = pcm(path).unwrap();
                assert_eq!(&bytes[..region.offset as usize], &original[..region.offset as usize]);
                assert_eq!(&bytes[(region.offset + region.bytes) as usize..], &original[(region.offset + region.bytes) as usize..]);
            }
        }
        for relative in ["PIONEER/rekordbox/export.pdb", "PIONEER/rekordbox/exportLibrary.db", "Contents/unchanged.mp3"] {
            assert_eq!(fs::read(source.join(relative)).unwrap(), fs::read(backup.join(relative)).unwrap());
        }
        // An occupied backup must fail before touching source audio.
        let progress = Arc::new(Progress::default());
        let status = Arc::new(Mutex::new(Status::default()));
        start(plan, Settings::default(), progress, status.clone()).join().unwrap();
        assert!(status.lock().unwrap().error);
        assert_eq!(fs::read(&file).unwrap(), processed);
        assert!(destination_check(&source, &source.join("Contents")).is_err());
        let direct = Plan { root: source.clone(), files: vec![file.clone()], mode: Mode::Replace, format: Format::Same, keep_tags: true };
        let cancelled = Arc::new(Progress::default());
        cancelled.cancel.store(true, Ordering::Relaxed);
        start(direct.clone(), Settings::default(), cancelled, Arc::new(Mutex::new(Status::default()))).join().unwrap();
        assert_eq!(fs::read(&file).unwrap(), processed, "cancel before start keeps every source byte");
        let direct_progress = Arc::new(Progress::default());
        start(direct, Settings::default(), direct_progress.clone(), Arc::new(Mutex::new(Status::default()))).join().unwrap();
        assert_eq!(direct_progress.done.load(Ordering::Relaxed), 1);
        assert_ne!(fs::read(&file).unwrap(), processed);
        assert_eq!(fs::read(backup.join("Contents/test.wav")).unwrap(), wav, "direct replacement does not touch the older backup");
        assert!(base.starts_with(std::env::temp_dir()));
        fs::remove_dir_all(base).unwrap();
    }
}
