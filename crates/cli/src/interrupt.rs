//! Ctrl+C: the first press sets `CANCEL`, which the engine reads between blocks (the file in
//! progress is dropped and its temporary file deleted; originals are never touched). The second
//! press quits at once, which can leave a `.miniloud-tmp` file behind.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Set by the first Ctrl+C; every file command passes it to the engine.
pub static CANCEL: AtomicBool = AtomicBool::new(false);
static PRESSES: AtomicUsize = AtomicUsize::new(0);

/// Exit code after a Ctrl+C (128 + SIGINT).
pub const EXIT_CODE: i32 = 130;

fn pressed() {
    if PRESSES.fetch_add(1, Ordering::Relaxed) == 0 {
        CANCEL.store(true, Ordering::Relaxed);
    } else {
        quit();
    }
}

/// Starts listening for Ctrl+C (and Ctrl+Break on Windows).
#[cfg(windows)]
pub fn install() {
    type Handler = unsafe extern "system" fn(u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
    }
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    /// Runs on a thread Windows starts for the event; 1 says it was handled.
    unsafe extern "system" fn on_event(kind: u32) -> i32 {
        if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
            pressed();
            1
        } else {
            0
        }
    }
    // SAFETY: registers a handler that only touches atomics and ends the process.
    unsafe {
        SetConsoleCtrlHandler(Some(on_event), 1);
    }
}

#[cfg(windows)]
fn quit() -> ! {
    #[link(name = "kernel32")]
    extern "system" {
        fn ExitProcess(code: u32) -> !;
    }
    // SAFETY: plain Win32 call; no Rust state is touched (a lock held by the main thread stays put).
    unsafe { ExitProcess(EXIT_CODE as u32) }
}

/// Starts listening for SIGINT.
#[cfg(not(windows))]
pub fn install() {
    extern "C" {
        fn signal(signal: i32, handler: extern "C" fn(i32)) -> usize;
    }
    const SIGINT: i32 = 2;
    extern "C" fn on_signal(_: i32) {
        pressed();
    }
    // SAFETY: the handler only touches atomics and calls `_exit`, which are async-signal-safe.
    unsafe {
        signal(SIGINT, on_signal);
    }
}

#[cfg(not(windows))]
fn quit() -> ! {
    extern "C" {
        fn _exit(code: i32) -> !;
    }
    // SAFETY: `_exit` ends the process without running any Rust code.
    unsafe { _exit(EXIT_CODE) }
}
