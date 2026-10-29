//! Terminal output: color only where it means something, a progress line that redraws in place
//! on a terminal, and the text helpers the commands share.

use std::io::{self, IsTerminal, Write};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorChoice {
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(ColorChoice::Auto),
            "always" => Some(ColorChoice::Always),
            "never" => Some(ColorChoice::Never),
            _ => None,
        }
    }
}

/// ANSI styling for stdout, on or off.
#[derive(Clone, Copy)]
pub struct Style {
    color: bool,
}

impl Style {
    /// As asked for stdout; `auto` colors a terminal unless `NO_COLOR` is set.
    pub fn for_stdout(choice: ColorChoice) -> Self {
        Self::new(choice, io::stdout().is_terminal())
    }

    /// The same for stderr, for the notes that go there.
    pub fn for_stderr(choice: ColorChoice) -> Self {
        Self::new(choice, io::stderr().is_terminal())
    }

    fn new(choice: ColorChoice, terminal: bool) -> Self {
        let color = match choice {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => terminal && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        };
        if color {
            enable_ansi();
        }
        Self { color }
    }

    fn wrap(&self, code: &str, text: &str) -> String {
        if self.color { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
    }

    /// The secondary tone: labels, units, paths.
    pub fn dim(&self, text: &str) -> String {
        self.wrap("2", text)
    }

    /// Done, within the target.
    pub fn green(&self, text: &str) -> String {
        self.wrap("32", text)
    }

    /// Close to a limit, or not done as asked.
    pub fn yellow(&self, text: &str) -> String {
        self.wrap("33", text)
    }

    /// Failed, or over the ceiling.
    pub fn red(&self, text: &str) -> String {
        self.wrap("31", text)
    }
}

/// A status line that redraws in place on stderr; silent when stderr is not a terminal.
pub struct ProgressLine {
    enabled: bool,
    /// Characters drawn by the last `set`, to wipe them.
    width: usize,
}

impl ProgressLine {
    /// Line length cap, so it stays on one row of a usual console.
    const MAX_CHARS: usize = 110;

    pub fn new() -> Self {
        let enabled = io::stderr().is_terminal();
        if enabled {
            enable_ansi();
        }
        Self { enabled, width: 0 }
    }

    pub fn set(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        let text: String = text.chars().take(Self::MAX_CHARS).collect();
        let shown = text.chars().count();
        let pad = " ".repeat(self.width.saturating_sub(shown));
        let mut err = io::stderr().lock();
        let _ = write!(err, "\r{text}{pad}");
        let _ = err.flush();
        self.width = shown;
    }

    pub fn clear(&mut self) {
        if self.width > 0 {
            let mut err = io::stderr().lock();
            let _ = write!(err, "\r{}\r", " ".repeat(self.width));
            let _ = err.flush();
            self.width = 0;
        }
    }
}

/// Lets the Windows console interpret the ANSI codes (Windows Terminal already does; the
/// classic console needs asking). Nothing to do elsewhere.
fn enable_ansi() {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(id: u32) -> *mut c_void;
            fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
            fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const STD_ERROR_HANDLE: u32 = -12i32 as u32;
        const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
        for id in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: plain Win32 calls on the process's own standard handles.
            unsafe {
                let handle = GetStdHandle(id);
                let mut mode = 0u32;
                if !handle.is_null() && GetConsoleMode(handle, &mut mode) != 0 {
                    SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
                }
            }
        }
    }
}

/// `text` cut in the middle to fit `chars` characters.
pub fn cut_middle(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    if count <= chars {
        return text.to_owned();
    }
    let keep = chars.saturating_sub(3) / 2;
    let head: String = text.chars().take(keep).collect();
    let tail: String = text.chars().skip(count - keep).collect();
    format!("{head}...{tail}")
}

/// `text` padded on the right to `chars` characters.
pub fn pad(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    format!("{text}{}", " ".repeat(chars.saturating_sub(count)))
}

/// Seconds as m:ss, or h:mm:ss from an hour.
pub fn clock(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A level with one decimal; silence reads "-inf".
pub fn db(value: f32) -> String {
    if value.is_finite() { format!("{value:.1}") } else { "-inf".to_owned() }
}

/// A drive with its sign ("+6.0", "0.0").
pub fn signed(value: f32) -> String {
    // + 0.0 turns -0.0 into 0.0, so no drive never reads "-0.0".
    format!("{:+.1}", value + 0.0)
}
