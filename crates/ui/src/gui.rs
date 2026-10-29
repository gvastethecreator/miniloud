//! The editor window: egui on an OpenGL window (baseview), either a child of a host's window
//! (`Editor::open`) or a top-level window of its own (`run_window`, the standalone app).
//!
//! Sizes: the host deals in physical pixels, the editor in logical ones (physical / scale). Both
//! directions of resizing are supported: the host resizes through `set_size`, and dragging the
//! editor's corner asks the host through `EditorHost::request_resize`.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use baseview::gl::GlConfig;
use baseview::{PhySize, Size, WindowHandle, WindowOpenOptions, WindowScalePolicy};
use egui_baseview::{egui, EguiWindow};
use miniloud_core::engine::{Shared, EDITOR_HEIGHT, EDITOR_WIDTH};

use crate::editor::{self, EditorHost, GuiState, MIN_SCALE};
use crate::platform::Parent;

/// Moves the host callbacks into the window's frame closure. The closure runs on the host's UI
/// thread (the child window's messages go through the host's message loop), where the host
/// interfaces may be called.
struct UiThread<T>(T);
unsafe impl<T> Send for UiThread<T> {}

impl<T> UiThread<T> {
    fn get(&self) -> &T {
        &self.0
    }

    fn get_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

/// A physical size the host set, waiting for the next frame to apply it (0 = none).
#[derive(Default)]
struct PendingSize(AtomicU64);

impl PendingSize {
    fn set(&self, (w, h): (u32, u32)) {
        self.0.store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
    }

    fn take(&self) -> Option<(u32, u32)> {
        let v = self.0.swap(0, Ordering::Relaxed);
        (v != 0).then(|| ((v >> 32) as u32, v as u32))
    }
}

/// Clamps a logical size to the smallest the design allows.
pub fn constrain((w, h): (u32, u32)) -> (u32, u32) {
    let min_w = (EDITOR_WIDTH as f32 * MIN_SCALE).round() as u32;
    let min_h = (EDITOR_HEIGHT as f32 * MIN_SCALE).round() as u32;
    (w.max(min_w), h.max(min_h))
}

pub fn physical((w, h): (u32, u32), scale: f32) -> (u32, u32) {
    ((w as f32 * scale).round() as u32, (h as f32 * scale).round() as u32)
}

pub fn logical((w, h): (u32, u32), scale: f32) -> (u32, u32) {
    ((w as f32 / scale).round() as u32, (h as f32 / scale).round() as u32)
}

/// An open editor. Dropping it closes the window.
pub struct Editor {
    window: WindowHandle,
    shared: Arc<Shared>,
    pending: Arc<PendingSize>,
    scale: f32,
}

impl Editor {
    /// Opens the editor inside `parent` (the host's window: HWND, NSView or X11 window id) at the saved size.
    pub fn open(parent: *mut c_void, shared: Arc<Shared>, host: Box<dyn EditorHost>, scale: f32) -> Editor {
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let (w, h) = constrain(shared.editor.size());
        let pending = Arc::new(PendingSize::default());
        let options = WindowOpenOptions {
            title: "MINILOUD".into(),
            size: Size::new(f64::from(w), f64::from(h)),
            scale: WindowScalePolicy::ScaleFactor(f64::from(scale)),
            gl_config: Some(gl_config()),
        };
        let frame_shared = shared.clone();
        let frame_pending = pending.clone();
        let host = UiThread(host);
        let mut tick = 0u32;
        let window = EguiWindow::open_parented(
            &Parent(parent),
            options,
            Default::default(),
            GuiState::default(),
            |ctx, _queue, _gui| editor::setup(ctx),
            move |ctx, queue, gui| {
                let host = &**host.get();
                if let Some(size) = frame_pending.take() {
                    queue.resize(PhySize::new(size.0, size.1));
                }
                if let Some(wanted) = editor::frame(ctx, gui, &frame_shared, host) {
                    let wanted = constrain(wanted);
                    if wanted != frame_shared.editor.size() && host.request_resize(wanted.0, wanted.1) {
                        frame_shared.editor.set_size(wanted);
                        let (pw, ph) = physical(wanted, scale);
                        queue.resize(PhySize::new(pw, ph));
                    }
                }
                pace(ctx, &mut tick);
            },
        );
        shared.editor.open.store(true, Ordering::Relaxed);
        Editor { window, shared, pending, scale }
    }

    /// The host resized the window (physical pixels).
    pub fn set_size(&self, physical_size: (u32, u32)) {
        self.shared.editor.set_size(constrain(logical(physical_size, self.scale)));
        self.pending.set(physical_size);
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.shared.editor.open.store(false, Ordering::Relaxed);
        self.window.close();
    }
}

fn gl_config() -> GlConfig {
    GlConfig { version: (3, 2), red_bits: 8, green_bits: 8, blue_bits: 8, alpha_bits: 8, depth_bits: 24, stencil_bits: 8, samples: None, srgb: true, double_buffer: true, vsync: true, ..Default::default() }
}

/// baseview ticks every ~15.6 ms (about 64 Hz); drawing 3 ticks of 4 gives about 48 fps. Input is
/// still handled on every tick.
fn pace(ctx: &egui::Context, tick: &mut u32) {
    *tick = tick.wrapping_add(1);
    if *tick % 4 == 0 {
        ctx.request_repaint_after(Duration::from_millis(40));
    } else {
        ctx.request_repaint();
    }
}

/// Runs the editor in a top-level window of its own until the window closes (the standalone app).
/// `bar` draws the app's own controls every frame, in a panel `bar_height` logical pixels tall that
/// it adds itself (for example at the bottom); the editor fills the rest. The window follows the
/// monitor's scale, including when it moves to another monitor.
pub fn run_window(shared: Arc<Shared>, host: Box<dyn EditorHost>, bar_height: u32, bar: impl FnMut(&egui::Context) + 'static) {
    let (w, h) = constrain(shared.editor.size());
    let options = WindowOpenOptions {
        title: "MINILOUD".into(),
        size: Size::new(f64::from(w), f64::from(h + bar_height)),
        scale: WindowScalePolicy::SystemScaleFactor,
        gl_config: Some(gl_config()),
    };
    shared.editor.open.store(true, Ordering::Relaxed);
    let frame_shared = shared.clone();
    // `open_blocking` runs the window on this thread; the wrapper only satisfies its `Send` bound.
    let host = UiThread(host);
    let mut bar = UiThread(bar);
    let mut tick = 0u32;
    EguiWindow::open_blocking(
        options,
        Default::default(),
        GuiState::default(),
        |ctx, _queue, _gui| editor::setup(ctx),
        move |ctx, queue, gui| {
            (bar.get_mut())(ctx);
            if let Some(wanted) = editor::frame(ctx, gui, &frame_shared, &**host.get()) {
                // The window is its own: resize it directly (the editor plus the app's bar).
                let wanted = constrain(wanted);
                if wanted != frame_shared.editor.size() {
                    frame_shared.editor.set_size(wanted);
                    let (pw, ph) = physical((wanted.0, wanted.1 + bar_height), ctx.pixels_per_point());
                    queue.resize(PhySize::new(pw, ph));
                }
            }
            pace(ctx, &mut tick);
        },
    );
    shared.editor.open.store(false, Ordering::Relaxed);
}
