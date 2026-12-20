//! The editor's per-system pieces: the host's window handle and opening a link in the browser.
//! Windows is tested; macOS and Linux are written to their APIs but not yet built or tried.

use std::ffi::c_void;

use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};

/// The host keeps the parent alive until it removes the editor.
pub struct Parent(pub *mut c_void);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        #[cfg(target_os = "windows")]
        let raw = RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(
            std::num::NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?,
        ));
        #[cfg(target_os = "macos")]
        let raw = RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(
            std::ptr::NonNull::new(self.0).ok_or(HandleError::Unavailable)?,
        ));
        #[cfg(all(unix, not(target_os = "macos")))]
        let raw = RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(self.0 as std::ffi::c_ulong));
        // SAFETY: the host supplies this native handle on the UI thread for the editor's lifetime.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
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
