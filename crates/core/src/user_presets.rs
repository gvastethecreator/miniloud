//! User presets: one text file per preset in `Presets` in the settings folder (`folders`), in the same
//! `key=value` format as the plugin state.

use std::fs;
use std::io;
use std::path::PathBuf;

const EXTENSION: &str = "txt";
/// The list shows at most this many user presets.
pub const MAX_SHOWN: usize = 12;

fn folder() -> Option<PathBuf> {
    crate::folders::settings().map(|dir| dir.join("Presets"))
}

/// Keeps a name safe as a file name: letters, digits, spaces, dashes and underscores, 32 at most.
pub fn clean_name(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_')).take(32).collect::<String>().trim().to_owned()
}

/// Preset names, sorted, without extension.
pub fn list() -> Vec<String> {
    let Some(dir) = folder() else { return Vec::new() };
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == EXTENSION))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

pub fn save(name: &str, text: &str) -> io::Result<()> {
    let dir = folder().ok_or_else(|| io::Error::other("no settings folder"))?;
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(format!("{name}.{EXTENSION}")), text)
}

pub fn load(name: &str) -> Option<String> {
    fs::read_to_string(folder()?.join(format!("{name}.{EXTENSION}"))).ok()
}

pub fn delete(name: &str) -> io::Result<()> {
    let dir = folder().ok_or_else(|| io::Error::other("no settings folder"))?;
    fs::remove_file(dir.join(format!("{name}.{EXTENSION}")))
}
