//! The editor window: egui on an OpenGL window (baseview), either a child of a host's window
//! (`Editor::open`) or a top-level window of its own (`run_window`, the standalone app).
//!
//! Sizes: the host deals in physical pixels, the editor in logical ones (physical / scale). Both
//! directions of resizing are supported: the host resizes through `set_size`, and dragging the
//! editor's corner asks the host through `EditorHost::request_resize`.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use egui_baseview::baseview::{self, dpi::{LogicalSize, PhysicalSize}, Window};
use egui_baseview::{App, EguiWindow, EguiWindowSettings, Frame};
use miniloud_core::engine::{Shared, EDITOR_HEIGHT, EDITOR_WIDTH};

use crate::editor::{self, EditorHost, GuiState, MIN_SCALE};
use crate::platform::Parent;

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

struct EditorApp {
    shared: Arc<Shared>,
    host: Box<dyn EditorHost>,
    gui: GuiState,
    bar: Option<Box<dyn FnMut(&mut egui::Ui)>>,
    bar_height: u32,
    host_scale: Option<f32>,
}

// SAFETY: baseview requires Send but runs these callbacks on the creating UI thread
// on Windows. Host interfaces and the standalone bar must stay on that thread.
unsafe impl Send for EditorApp {}

impl App for EditorApp {
    fn build(&mut self, ctx: egui::Context, frame: &mut Frame) -> Result<(), baseview::HandlerError> {
        if let Some(scale) = self.host_scale {
            ctx.set_zoom_factor(scale / frame.baseview_window().size().scale_factor as f32);
        }
        editor::setup(&ctx);
        Ok(())
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut Frame) {
        if let Some(bar) = &mut self.bar {
            bar(ui);
        }
        if let Some(wanted) = editor::frame(ui, &mut self.gui, &self.shared, &*self.host) {
            let (w, h) = constrain(wanted);
            if (w, h) != self.shared.editor.size() && (self.host_scale.is_none() || self.host.request_resize(w, h)) {
                let scale = self.host_scale.unwrap_or_else(|| ui.ctx().pixels_per_point());
                let (pw, ph) = physical((w, h + self.bar_height), scale);
                if frame.baseview_window().resize(PhysicalSize::new(pw, ph)).is_ok() {
                    self.shared.editor.set_size((w, h));
                }
            }
        }
        ui.ctx().request_repaint_after(Duration::from_secs_f32(1.0 / 48.0));
    }
}

/// An open editor. Dropping the window closes it.
pub struct Editor {
    window: Window,
    shared: Arc<Shared>,
    scale: f32,
}

impl Editor {
    /// Opens a child of the host window at the saved size.
    pub fn open(parent: *mut c_void, shared: Arc<Shared>, host: Box<dyn EditorHost>, scale: f32) -> Option<Self> {
        let editor = Self::create(parent, shared, host, scale)?;
        editor.set_visible(true).then_some(editor)
    }

    /// CLAP attaches its editor before asking the plugin to show it.
    pub fn create(parent: *mut c_void, shared: Arc<Shared>, host: Box<dyn EditorHost>, scale: f32) -> Option<Self> {
        if parent.is_null() {
            return None;
        }
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let (w, h) = physical(constrain(shared.editor.size()), scale);
        let options = EguiWindowSettings::new()
            .with_title("MINILOUD")
            .with_parent(&Parent(parent))
            .with_size(PhysicalSize::new(w, h))
            .with_fallback_scale_factor(f64::from(scale));
        let app = EditorApp {
            shared: shared.clone(), host, gui: GuiState::default(), bar: None, bar_height: 0, host_scale: Some(scale),
        };
        let window = EguiWindow::create(options, app).ok()?;
        Some(Editor { window, shared, scale })
    }

    pub fn set_visible(&self, visible: bool) -> bool {
        let result = if visible { self.window.show() } else { self.window.hide() };
        if result.is_ok() {
            self.shared.editor.open.store(visible, Ordering::Relaxed);
        }
        result.is_ok()
    }

    /// The host resized the window (physical pixels).
    pub fn set_size(&self, (w, h): (u32, u32)) {
        if self.window.resize(PhysicalSize::new(w, h)).is_ok() {
            self.shared.editor.set_size(constrain(logical((w, h), self.scale)));
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.shared.editor.open.store(false, Ordering::Relaxed);
    }
}

/// Runs the standalone editor and its bottom bar until the window closes.
pub fn run_window(shared: Arc<Shared>, host: Box<dyn EditorHost>, bar_height: u32, bar: impl FnMut(&mut egui::Ui) + 'static) {
    let (w, h) = constrain(shared.editor.size());
    let options = EguiWindowSettings::new()
        .with_title("MINILOUD")
        .with_size(LogicalSize::new(f64::from(w), f64::from(h + bar_height)));
    let app = EditorApp {
        shared: shared.clone(), host, gui: GuiState::default(), bar: Some(Box::new(bar)), bar_height, host_scale: None,
    };
    shared.editor.open.store(true, Ordering::Relaxed);
    let result = EguiWindow::create(options, app).and_then(Window::run_until_closed);
    shared.editor.open.store(false, Ordering::Relaxed);
    if let Err(error) = result {
        eprintln!("Could not run the MINILOUD window: {error}");
    }
}
