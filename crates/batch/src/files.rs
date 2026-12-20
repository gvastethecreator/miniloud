//! Checks shared by regular batches, USB copies and compatibility conversion.
use super::{backup, destination, failed as fail, is_lossless, Mode, Plan, Problem};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

type Result<T> = std::result::Result<T, Problem>;

pub(super) fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Problem::Cancelled) } else { Ok(()) }
}

/// Reject symbolic links and Windows junctions before walking or copying an entry.
pub fn plain(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path).map_err(fail)?;
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let link = meta.file_type().is_symlink();
    if link {
        return Err(fail(format!("Links are not allowed for audio processing: {}", path.display())));
    }
    Ok(meta)
}

/// Copy without overwriting, then read back and compare. Detect source changes during copying.
pub fn verified_copy(src: &Path, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let output = File::create_new(dest).map_err(fail)?;
    let result = copy_and_compare(src, dest, output, cancel);
    if result.is_err() { let _ = fs::remove_file(dest); }
    result
}

fn copy_and_compare(src: &Path, dest: &Path, mut output: File, cancel: &AtomicBool) -> Result<()> {
    let before = plain(src)?;
    let mut input = File::open(src).map_err(fail)?;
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
        return Err(fail("Source changed while copying. Close other programs using the source and retry."));
    }
    Ok(())
}

/// Publish a completed sibling without replacing an existing path, including a racing writer.
/// Windows USB volumes can be FAT or exFAT and need not support hard links.
pub fn publish_new(temp: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(temp), wide(dest));
        // Both paths were opened or constructed from file names. Keep their buffers alive for the call.
        if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(temp, dest)?;
        fs::remove_file(temp)
    }
}

// Resolve aliases even when an output directory has not been created yet.
fn key(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path).map_err(fail)?;
    let mut parent = path.as_path();
    while !parent.try_exists().map_err(fail)? {
        parent = parent.parent().ok_or_else(|| fail("Cannot resolve folder"))?;
    }
    if parent != path && !parent.is_dir() {
        return Err(fail(format!("Expected a folder at {}", parent.display())));
    }
    let mut resolved = parent.canonicalize().map_err(fail)?;
    if parent != path { resolved.push(path.strip_prefix(parent).unwrap()); }
    #[cfg(windows)]
    let resolved = PathBuf::from(resolved.to_string_lossy().to_lowercase());
    Ok(resolved)
}

/// Validate all roots as one job, including CLI dry runs. Never start workers on a partial plan.
pub fn validate<'a>(jobs: impl Iterator<Item = (&'a Plan, &'a Path)>, cancel: &AtomicBool) -> Result<()> {
    validate_with(jobs, cancel, render_paths)
}

fn temp_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_stem().unwrap_or_default().to_owned();
    name.push(super::TEMP_MARK);
    name.push(".");
    name.push(dest.extension().unwrap_or_default());
    dest.with_file_name(name)
}

pub(super) fn render_paths(plan: &Plan, src: &Path) -> (PathBuf, PathBuf) {
    let dest = destination(plan, src);
    let temp = temp_path(&dest);
    (dest, temp)
}

pub(super) fn validate_with<'a>(
    jobs: impl Iterator<Item = (&'a Plan, &'a Path)>,
    cancel: &AtomicBool,
    paths_for: impl Fn(&Plan, &Path) -> (PathBuf, PathBuf),
) -> Result<()> {
    let mut paths = HashMap::new();
    for (plan, src) in jobs {
        check(cancel)?;
        let mut reserve = |path: &Path| -> Result<()> {
            if let Some(other) = paths.insert(key(path)?, src) {
                return Err(fail(format!("Path conflict at {} for {} and {}", path.display(), other.display(), src.display())));
            }
            Ok(())
        };
        plain(src)?;
        reserve(src)?;
        if !matches!(plan.mode, Mode::Export(_)) && !is_lossless(src) { continue; }
        let (dest, work) = paths_for(plan, src);
        if work.try_exists().map_err(fail)? {
            return Err(fail(format!("Temporary path already exists: {}", work.display())));
        }
        if matches!(plan.mode, Mode::Export(_)) {
            reserve(&dest)?;
            if dest.try_exists().map_err(fail)? {
                return Err(fail(format!("Output already exists: {}", dest.display())));
            }
        } else if let Some(path) = backup(plan, src) {
            reserve(&path)?;
            verify_existing(src, &path, cancel)?;
        }
    }
    Ok(())
}

// Receipts identify the oldest copy and the last render at this source path.
// CRCs detect accidental changes. New copies are also compared byte for byte.
fn checksum(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let meta = plain(path)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(fail(format!("Empty or invalid file: {}", path.display())));
    }
    let mut hash = crc32fast::Hasher::new();
    let mut file = File::open(path).map_err(fail)?;
    let mut data = vec![0; 256 * 1024];
    loop {
        check(cancel)?;
        let n = file.read(&mut data).map_err(fail)?;
        if n == 0 { break; }
        hash.update(&data[..n]);
    }
    Ok(format!("{}:{:08x}", meta.len(), hash.finalize()))
}

fn receipt(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".miniloud");
    name.into()
}

fn record(src: &Path, original: &str, rendered: &str) -> Result<String> {
    Ok(format!("MINILOUD 1\n{}\n{original}\n{rendered}\n", src.canonicalize().map_err(fail)?.display()))
}

fn verify_existing(src: &Path, path: &Path, cancel: &AtomicBool) -> Result<Option<String>> {
    let note = receipt(path);
    let conflict = || fail(format!("Cannot verify backup {}. Choose a new backup folder.", path.display()));
    if note.with_added_extension("tmp").try_exists().map_err(fail)? { return Err(conflict()); }
    if !path.try_exists().map_err(fail)? {
        return if note.try_exists().map_err(fail)? { Err(conflict()) } else { Ok(None) };
    }
    let meta = plain(&note).map_err(|_| conflict())?;
    if !meta.is_file() || meta.len() > 128 * 1024 { return Err(conflict()); }
    let original = checksum(path, cancel)?;
    let expected = record(src, &original, &checksum(src, cancel)?)?;
    if fs::read_to_string(note).map_err(fail)? != expected { return Err(conflict()); }
    Ok(Some(original))
}

pub(super) fn keep_backup(src: &Path, path: &Path, output: &Path, cancel: &AtomicBool) -> Result<()> {
    let note = receipt(path);
    let previous = verify_existing(src, path, cancel)?;
    let updating = previous.is_some();
    let original = match previous {
        Some(sum) => sum,
        None => {
            if let Some(dir) = path.parent() { fs::create_dir_all(dir).map_err(fail)?; }
            verified_copy(src, path, cancel)?;
            checksum(path, cancel)?
        }
    };
    let text = record(src, &original, &checksum(output, cancel)?)?;
    let temp = note.with_added_extension("tmp");
    let mut file = File::create_new(&temp).map_err(fail)?;
    let result = (|| {
        file.write_all(text.as_bytes()).map_err(fail)?;
        file.sync_all().map_err(fail)?;
        drop(file);
        check(cancel)?;
        if updating { fs::rename(&temp, &note) } else { publish_new(&temp, &note) }.map_err(fail)
    })();
    if result.is_err() { let _ = fs::remove_file(temp); }
    result
}
