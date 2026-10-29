//! The editor's per-system pieces: the host's window handle and opening a link in the browser.
//! Windows is tested; macOS and Linux are written to their APIs but not yet built or tried.

use std::ffi::c_void;

use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};

/// A host's window, for the editor to open inside: an HWND on Windows, an NSView on macOS, an X11
/// window id on Linux (as the plugin formats hand them over).
pub struct Parent(pub *mut c_void);

unsafe impl HasRawWindowHandle for Parent {
    #[cfg(target_os = "windows")]
    fn raw_window_handle(&self) -> RawWindowHandle {
        let mut handle = raw_window_handle::Win32WindowHandle::empty();
        handle.hwnd = self.0;
        RawWindowHandle::Win32(handle)
    }

    #[cfg(target_os = "macos")]
    fn raw_window_handle(&self) -> RawWindowHandle {
        let mut handle = raw_window_handle::AppKitWindowHandle::empty();
        handle.ns_view = self.0;
        RawWindowHandle::AppKit(handle)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn raw_window_handle(&self) -> RawWindowHandle {
        let mut handle = raw_window_handle::XlibWindowHandle::empty();
        handle.window = self.0 as std::ffi::c_ulong;
        RawWindowHandle::Xlib(handle)
    }
}

/// Opens `url` in the default browser (without waiting for it).
pub fn open_url(url: &str) {
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let opener = "xdg-open";
    let _ = std::process::Command::new(opener).arg(url).spawn();
}
