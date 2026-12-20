//! MINILOUD as a standalone app: audio from an input device goes through the limiter to an output
//! device, with the same editor as the plugins and a bar below it to pick the devices.
//!
//! Settings (parameters, editor size, devices) are kept in `standalone.txt` in the settings folder
//! and saved when the devices change and when the window closes.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod batch_ui;
mod convert;
mod usb;
mod waveform;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use miniloud_core::engine::{LoudnessWorker, Shared};
use miniloud_core::folders;
use miniloud_core::params::ParamId;
use miniloud_ui::editor::{ink, EditorHost};
use miniloud_ui::egui::{self, Align, ComboBox, Frame, Layout, Margin, RichText, Panel};
use miniloud_ui::gui;

use audio::{Audio, Status};
use batch_ui::BatchPanel;

/// Height of the device bar below the editor (logical pixels).
const BAR_HEIGHT: u32 = 40;
const SETTINGS_FILE: &str = "standalone.txt";
/// Keys for the devices in the settings file (next to the parameters' keys, so not "input" / "output":
/// "output" is the ceiling).
const INPUT_KEY: &str = "input_device";
const OUTPUT_KEY: &str = "output_device";
/// Width of each device list, and the longest device name it shows in full.
const LIST_WIDTH: f32 = 170.0;
const NAME_CHARS: usize = 24;

/// The editor needs nothing from its host here: edits already reach the parameters, and the window
/// resizes itself.
struct Host;

impl EditorHost for Host {
    fn begin_edit(&self, _id: ParamId) {}
    fn perform_edit(&self, _id: ParamId, _normalized: f32) {}
    fn end_edit(&self, _id: ParamId) {}
    fn request_resize(&self, _width: u32, _height: u32) -> bool {
        true
    }
}

struct App {
    shared: Arc<Shared>,
    worker: LoudnessWorker,
    status: Arc<Status>,
    audio: Option<Audio>,
    /// The devices asked for (None: the system default).
    input: Option<String>,
    output: Option<String>,
    /// Device lists, read at start and whenever a list is opened.
    inputs: Vec<String>,
    outputs: Vec<String>,
    /// The "Process files" panel.
    batch: BatchPanel,
}

impl App {
    /// (Re)starts audio on the chosen devices; a failure is shown in the bar.
    fn restart(&mut self) {
        self.audio = None; // stop the old streams before opening the devices again
        self.status.dropouts.store(0, Ordering::Relaxed);
        self.status.overflow.store(0, Ordering::Relaxed);
        self.status.trimmed.store(0, Ordering::Relaxed);
        let result = audio::start(&self.shared, self.worker.thread(), self.input.as_deref(), self.output.as_deref(), &self.status);
        let error = match result {
            Ok(audio) => {
                self.audio = Some(audio);
                None
            }
            Err(message) => Some(message),
        };
        if let Ok(mut slot) = self.status.error.lock() {
            *slot = error;
        }
    }

    fn save(&self) {
        let Some(dir) = folders::settings() else { return };
        let mut text = self.shared.save_state();
        for (key, device) in [(INPUT_KEY, &self.input), (OUTPUT_KEY, &self.output)] {
            if let Some(name) = device {
                text.push_str(&format!("{key}={name}\n"));
            }
        }
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(SETTINGS_FILE), text);
    }

    /// The bar below the editor: input and output devices, then the sample rate or the problem.
    fn bar(&mut self, ui: &mut egui::Ui) {
        self.batch.show(ui.ctx(), &self.shared);
        let frame = Frame::NONE.fill(ink::SURFACE).inner_margin(Margin::symmetric(14, 0));
        Panel::bottom("audio").exact_size(BAR_HEIGHT as f32).frame(frame).show_separator_line(false).show(ui, |ui| {
            ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().top(), egui::Stroke::new(1.0_f32, ink::SEPARATOR));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let mut changed = false;
                changed |= device_list(ui, "Input", &mut self.input, &mut self.inputs, audio::input_names, self.audio.as_ref().map(|a| a.input.as_str()));
                ui.add_space(12.0);
                changed |= device_list(ui, "Output", &mut self.output, &mut self.outputs, audio::output_names, self.audio.as_ref().map(|a| a.output.as_str()));
                if changed {
                    self.restart();
                    self.save();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Process files...").on_hover_text("Run audio files through MINILOUD with the current settings").clicked() {
                        self.batch.open = true;
                    }
                    ui.add_space(8.0);
                    let error = self.status.error.lock().ok().and_then(|e| e.clone());
                    match (&error, &self.audio) {
                        (Some(message), _) => {
                            ui.label(RichText::new("Audio stopped").color(ink::RED)).on_hover_text(message.as_str());
                        }
                        (None, Some(audio)) => {
                            let dropouts = self.status.dropouts.load(Ordering::Relaxed);
                            ui.label(RichText::new(format!("{} kHz", f64::from(audio.sample_rate) / 1000.0)).color(ink::AUX));
                            let overflow = self.status.overflow.load(Ordering::Relaxed);
                            let trimmed = self.status.trimmed.load(Ordering::Relaxed);
                            let total = u64::from(dropouts) + u64::from(overflow) + u64::from(trimmed);
                            if total > 0 {
                                ui.label(RichText::new(if total == 1 { "1 dropout".to_owned() } else { format!("{total} dropouts") }).color(ink::AUX))
                                    .on_hover_text(format!("{dropouts} missing input blocks or device errors\n{overflow} full input buffers\n{trimmed} queue trims to keep latency down\nTry using the same device for input and output."));
                            }
                        }
                        (None, None) => {}
                    }
                });
            });
        });
    }
}

/// A labelled device list. Returns true when the choice changed. `current` is the device in use,
/// shown when the choice is the system default.
fn device_list(ui: &mut egui::Ui, label: &str, choice: &mut Option<String>, names: &mut Vec<String>, list: fn() -> Vec<String>, current: Option<&str>) -> bool {
    ui.label(RichText::new(label).color(ink::AUX));
    let shown = short_name(choice.as_deref().or(current).unwrap_or("None"));
    let mut picked = None;
    let response = ComboBox::from_id_salt(label).width(LIST_WIDTH).selected_text(shown).show_ui(ui, |ui| {
        for name in names.iter() {
            if ui.selectable_label(Some(name.as_str()) == choice.as_deref().or(current), name).clicked() {
                picked = Some(name.clone());
            }
        }
    });
    // Read the devices again when the list opens (one may have been plugged in).
    if response.response.clicked() {
        *names = list();
    }
    match picked {
        Some(name) if choice.as_deref() != Some(name.as_str()) => {
            *choice = Some(name);
            true
        }
        _ => false,
    }
}

/// A device name cut to fit its list.
fn short_name(name: &str) -> String {
    if name.chars().count() <= NAME_CHARS {
        name.to_owned()
    } else {
        name.chars().take(NAME_CHARS - 3).collect::<String>().trim_end().to_owned() + "..."
    }
}

fn settings_path() -> Option<PathBuf> {
    folders::settings().map(|dir| dir.join(SETTINGS_FILE))
}

fn main() {
    // SAFETY: this executable owns its only window backend. Never set process DPI from a plugin.
    unsafe { baseview::assume_standalone_in_process() };

    let shared = Arc::new(Shared::default());
    let (mut input, mut output) = (None, None);
    if let Some(text) = settings_path().and_then(|path| std::fs::read_to_string(path).ok()) {
        shared.load_state(&text);
        for line in text.lines() {
            match line.split_once('=') {
                Some((INPUT_KEY, name)) => input = Some(name.to_owned()),
                Some((OUTPUT_KEY, name)) => output = Some(name.to_owned()),
                _ => {}
            }
        }
    }
    let worker = LoudnessWorker::start(shared.clone());
    let app = Rc::new(RefCell::new(App {
        shared: shared.clone(),
        worker,
        status: Arc::new(Status::default()),
        audio: None,
        input,
        output,
        inputs: audio::input_names(),
        outputs: audio::output_names(),
        batch: BatchPanel::default(),
    }));
    app.borrow_mut().restart();

    let bar_app = app.clone();
    gui::run_window(shared, Box::new(Host), BAR_HEIGHT, move |ui| bar_app.borrow_mut().bar(ui));

    let mut app = app.borrow_mut();
    app.batch.stop();
    app.save();
    app.audio = None;
}
