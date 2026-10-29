//! Where MINILOUD keeps its files: `%APPDATA%\MiniLoud` on Windows, `~/Library/Application Support/MiniLoud`
//! on macOS, `$XDG_CONFIG_HOME/MiniLoud` (or `~/.config/MiniLoud`) elsewhere. macOS and Linux are not yet tried.

use std::path::PathBuf;

/// MINILOUD's settings folder (not created here). The name stays `MiniLoud`: existing presets live there.
pub fn settings() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    base.map(|dir| dir.join("MiniLoud"))
}
