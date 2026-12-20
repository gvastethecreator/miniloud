//! The "Process files" panel: pick a file or folder, see its files, choose where the results go,
//! start, and watch each file and the whole batch.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use miniloud_batch::{self as batch, FileState, Format, Mode, Plan, Progress};
use miniloud_core::engine::Shared;
use miniloud_core::params::ParamId;
use miniloud_ui::editor::ink;
use miniloud_ui::egui::text::{LayoutJob, TextFormat, TextWrapping};
use miniloud_ui::egui::{
    self, pos2, vec2, Align, Align2, Button, Color32, ComboBox, FontId, Frame, Id, Layout, Margin, Modal, Rect, RichText, ScrollArea, Sense, Stroke,
};
use crate::{convert, usb, waveform::Preview};

/// Width of the panel, height of one file row, and the width of a row's status column.
const WIDTH: f32 = 600.0;
const ROW: f32 = 22.0;
const STATUS: f32 = 190.0;
/// Rows shown before the list scrolls: while choosing, and while the batch runs.
const SETUP_ROWS: f32 = 5.0;
const RUN_ROWS: f32 = 11.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Export,
    Backup,
    Replace,
}

pub struct BatchPanel {
    pub open: bool,
    source: Option<PathBuf>,
    recursive: bool,
    files: Vec<PathBuf>,
    usb: bool,
    converting: bool,
    keep_flac: bool,
    rate: u32,
    scan_error: Option<String>,
    selected: Option<usize>,
    follow: bool,
    preview: Preview,
    choice: Choice,
    export_dir: Option<PathBuf>,
    backup_dir: Option<PathBuf>,
    format: Format,
    keep_tags: bool,
    match_loudness: bool,
    target_lufs: f32,
    /// The "Replace without backup" confirmation is showing.
    confirming: bool,
    run: Option<Run>,
}

struct Run {
    progress: Arc<Progress>,
    handle: JoinHandle<()>,
    /// The files as the list shows them (relative to the chosen folder).
    names: Vec<String>,
    target: Option<f32>,
    started: Instant,
    /// How long the batch took, once it finished.
    took: Option<Duration>,
    /// The row the list last scrolled to (it follows the first file in progress).
    followed: Option<usize>,
    usb_status: Option<Arc<Mutex<usb::Status>>>,
    converting: bool,
    keep_flac: bool,
}

impl Default for BatchPanel {
    fn default() -> Self {
        Self {
            open: false,
            source: None,
            recursive: true,
            files: Vec::new(),
            usb: false,
            converting: false,
            keep_flac: true,
            rate: 48000,
            scan_error: None,
            selected: None,
            follow: true,
            preview: Preview::default(),
            choice: Choice::Export,
            export_dir: None,
            backup_dir: None,
            format: Format::Same,
            keep_tags: true,
            match_loudness: false,
            target_lufs: -14.0,
            confirming: false,
            run: None,
        }
    }
}

/// A path cut in the middle to fit about `chars` characters.
fn short(path: &Path, chars: usize) -> String {
    let text = path.display().to_string();
    let count = text.chars().count();
    if count <= chars {
        return text;
    }
    let keep = chars.saturating_sub(3) / 2;
    let head: String = text.chars().take(keep).collect();
    let tail: String = text.chars().skip(count - keep).collect();
    format!("{head}...{tail}")
}

fn label(ui: &mut egui::Ui, text: impl Into<String>, color: Color32) {
    ui.label(RichText::new(text).color(color));
}

/// `0:42`, `12:05`.
fn clock(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// A file as the list shows it: its path under `root`, else its name.
fn display_name(root: Option<&Path>, file: &Path) -> String {
    root.and_then(|r| file.strip_prefix(r).ok())
        .filter(|rel| !rel.as_os_str().is_empty())
        .unwrap_or_else(|| file.file_name().map_or(file, Path::new))
        .display()
        .to_string()
}

/// One line of text, cut with an ellipsis to fit `width`.
fn line(ui: &egui::Ui, text: &str, size: f32, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(FontId::proportional(size), color));
    job.wrap = TextWrapping::truncate_at_width(width.max(10.0));
    ui.fonts_mut(|f| f.layout_job(job))
}

#[derive(Clone, Copy)]
enum Mark {
    Dot(Color32),
    Ring(Color32),
    Check,
    Cross,
}

/// One row of the file list: a status mark, the name (cut to fit) and the status column, drawn by
/// `status` into the rectangle it gets.
fn file_row(ui: &mut egui::Ui, index: usize, name: &str, selected: bool, mark: Mark, status: impl FnOnce(&egui::Ui, &egui::Painter, Rect)) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let painter = ui.painter_at(rect);
    if selected || index % 2 == 1 {
        painter.rect_filled(rect, 3.0, Color32::from_white_alpha(if selected { 18 } else { 5 }));
    }
    let centre = pos2(rect.left() + 11.0, rect.center().y);
    match mark {
        Mark::Dot(color) => {
            painter.circle_filled(centre, 2.5, color);
        }
        Mark::Ring(color) => {
            painter.circle_stroke(centre, 3.5, Stroke::new(1.5_f32, color));
        }
        Mark::Check => {
            let s = Stroke::new(1.6_f32, ink::GREEN);
            painter.line_segment([centre + vec2(-3.5, 0.0), centre + vec2(-1.0, 2.8)], s);
            painter.line_segment([centre + vec2(-1.0, 2.8), centre + vec2(4.0, -3.2)], s);
        }
        Mark::Cross => {
            let s = Stroke::new(1.6_f32, ink::RED);
            painter.line_segment([centre + vec2(-3.0, -3.0), centre + vec2(3.0, 3.0)], s);
            painter.line_segment([centre + vec2(-3.0, 3.0), centre + vec2(3.0, -3.0)], s);
        }
    }
    let status_rect = Rect::from_min_max(pos2(rect.right() - STATUS - 10.0, rect.top()), pos2(rect.right() - 10.0, rect.bottom()));
    let color = if matches!(mark, Mark::Dot(_)) { ink::SECONDARY } else { ink::TEXT };
    let galley = line(ui, name, 12.5, color, status_rect.left() - rect.left() - 36.0);
    painter.galley(pos2(rect.left() + 24.0, rect.center().y - galley.size().y * 0.5), galley, color);
    status(ui, &painter, status_rect);
    response
}

/// Text at the right edge of a row's status column.
fn status_text(ui: &egui::Ui, painter: &egui::Painter, rect: Rect, text: &str, color: Color32) {
    let galley = line(ui, text, 12.0, color, rect.width());
    painter.galley(pos2(rect.right() - galley.size().x, rect.center().y - galley.size().y * 0.5), galley, color);
}

/// The frame around the file list.
fn list_frame() -> Frame {
    Frame::NONE.fill(Color32::from_rgb(0x0C, 0x0C, 0x0C)).stroke(Stroke::new(1.0_f32, ink::SEPARATOR)).corner_radius(4).inner_margin(Margin::same(3))
}

/// Overview of the selected file. The cursor is processing progress, not playback or seeking.
fn waveform(ui: &mut egui::Ui, preview: &mut Preview, path: &Path, share: Option<f32>) {
    preview.select(path);
    preview.poll();
    ui.horizontal(|ui| {
        label(ui, short(path, 65), ink::SECONDARY);
        if let Some(share) = share { label(ui, format!("{:.0}% processed", share * 100.0), ink::ORANGE); }
    });
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 72.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, ink::RAIL);
    let Some(Ok(wave)) = &preview.result else {
        let text = match &preview.result { Some(Err(error)) => error.as_str(), _ => "Reading waveform..." };
        painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(12.0), ink::AUX);
        return;
    };
    let cursor = share.unwrap_or(0.0).clamp(0.0, 1.0);
    let gain = wave.peaks.iter().flat_map(|p| p.iter()).fold(1.0_f32, |a, b| a.max(b.abs()));
    let height = (rect.height() - 12.0) * 0.5 / gain;
    for (i, peak) in wave.peaks.iter().enumerate() {
        let position = (i as f64 * wave.bin_frames as f64 / wave.frames.max(1) as f64) as f32;
        let x = rect.left() + position * rect.width();
        let color = if share.is_some() && position <= cursor { ink::ORANGE } else { ink::SECONDARY };
        painter.line_segment([pos2(x, rect.center().y - peak[1] * height), pos2(x, rect.center().y - peak[0] * height)], Stroke::new(1.0_f32, color));
    }
    if share.is_some() {
        let x = rect.left() + cursor * rect.width();
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.5_f32, ink::TEXT));
    }
    let duration = wave.frames as f64 / f64::from(wave.rate.max(1));
    painter.rect_filled(Rect::from_min_max(rect.right_bottom() - vec2(112.0, 19.0), rect.right_bottom()), 2.0, Color32::from_black_alpha(225));
    painter.text(rect.right_bottom() - vec2(5.0, 3.0), Align2::RIGHT_BOTTOM,
        format!("{} / {}", clock(Duration::from_secs_f64(duration * f64::from(cursor))), clock(Duration::from_secs_f64(duration))),
        FontId::proportional(11.0), ink::TEXT);
    response.on_hover_text("File waveform. The line follows processing; this is not a playback control.");
}

impl BatchPanel {
    /// Cancels a running batch and waits for the files in progress (their temporary files are
    /// removed; the originals are untouched).
    pub fn stop(&mut self) {
        self.preview.cancel();
        if let Some(run) = self.run.take() {
            run.progress.cancel.store(true, Ordering::Relaxed);
            let _ = run.handle.join();
        }
    }

    pub fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.progress.finished.load(Ordering::Relaxed))
    }

    fn rescan(&mut self) {
        let skip: Vec<&Path> = [self.export_dir.as_deref(), self.backup_dir.as_deref()].into_iter().flatten().collect();
        self.scan_error = None;
        self.files = match self.source.as_deref() {
            Some(source) if self.usb => match usb::scan(source) {
                Ok(files) => files,
                Err(error) => { self.scan_error = Some(error.to_string()); Vec::new() }
            },
            Some(source) => batch::scan(source, self.recursive, &skip),
            None => Vec::new(),
        };
        self.selected = (!self.files.is_empty()).then_some(0);
        self.preview = Preview::default();
        self.confirming = false;
    }

    /// The folder outputs and backups keep paths relative to.
    fn root(&self) -> Option<PathBuf> {
        let source = self.source.as_ref()?;
        Some(if source.is_file() { source.parent()?.to_path_buf() } else { source.clone() })
    }

    /// Why the batch cannot start yet, if it cannot.
    fn blocker(&self) -> Option<&'static str> {
        let root = self.root()?;
        if self.files.is_empty() {
            return Some("No audio files there.");
        }
        match self.choice {
            Choice::Export => match &self.export_dir {
                None => Some("Choose the export folder."),
                Some(dir) if *dir == root => Some("The export folder must not be the source folder."),
                _ => None,
            },
            Choice::Backup => match &self.backup_dir {
                None => Some("Choose the backup folder."),
                Some(dir) if *dir == root => Some("The backup folder must not be the source folder."),
                _ => None,
            },
            Choice::Replace => None,
        }
    }

    fn target(&self) -> Option<f32> {
        (self.match_loudness && !self.usb && !self.converting).then_some(self.target_lufs)
    }

    fn start(&mut self, shared: &Shared) {
        let (Some(root), mode) = (self.root(), match self.choice {
            Choice::Export => self.export_dir.clone().map(Mode::Export),
            Choice::Backup => self.backup_dir.clone().map(Mode::ReplaceWithBackup),
            Choice::Replace => Some(Mode::Replace),
        }) else { return };
        let Some(mode) = mode else { return };
        let names = self.files.iter().map(|f| display_name(Some(&root), f)).collect();
        let plan = Plan { root, files: self.files.clone(), mode, format: self.format, keep_tags: self.keep_tags };
        let progress = Arc::new(Progress::default());
        let usb_status = (self.usb && !self.converting).then(|| Arc::new(Mutex::new(usb::Status::default())));
        let target = self.target();
        let handle = if self.converting { convert::start(plan, self.rate, self.keep_flac, progress.clone()) }
        else if let Some(status) = &usb_status {
            usb::start(plan, shared.params.settings(), progress.clone(), status.clone())
        } else { batch::start(plan, shared.params.settings(), target, progress.clone()) };
        self.follow = true;
        self.run = Some(Run { progress, handle, names, target, started: Instant::now(), took: None, followed: None, usb_status, converting: self.converting, keep_flac: self.keep_flac });
        self.confirming = false;
    }

    /// Draws the panel (a modal over the editor) while it is open.
    pub fn show(&mut self, ctx: &egui::Context, shared: &Shared) {
        if !self.open {
            return;
        }
        let frame = Frame::NONE.fill(ink::SURFACE).stroke(egui::Stroke::new(1.0_f32, ink::SEPARATOR)).inner_margin(Margin::same(18)).corner_radius(6);
        Modal::new(Id::unique("batch")).frame(frame).backdrop_color(egui::Color32::from_black_alpha(170)).show(ctx, |ui| {
            ui.set_width(WIDTH.min(ctx.content_rect().width() - 48.0).max(280.0));
            // An Area starts at 400 pt high; set the available body explicitly so its
            // scrolling content can use the window instead of inheriting that limit.
            ui.set_height((ctx.content_rect().height() - 96.0).max(160.0));
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Process files").strong().size(15.0).color(ink::TEXT));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.running() && ui.add(Button::new("Close").frame(false)).clicked() {
                        self.open = false;
                    }
                });
            });
            ScrollArea::vertical().id_salt("batch-body").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .max_height((ctx.content_rect().height() - 100.0).max(160.0)).show(ui, |ui| {
                if self.run.is_some() { self.progress(ui); }
                else { self.setup(ui, shared); }
            });
        });
        ctx.request_repaint_after(Duration::from_millis(33));
    }

    fn setup(&mut self, ui: &mut egui::Ui, shared: &Shared) {
        ui.horizontal(|ui| {
            let changed = ui.selectable_value(&mut self.converting, false, "Limit audio").changed()
                | ui.selectable_value(&mut self.converting, true, "Convert for CDJ / XDJ").changed();
            if changed { self.confirming = false; if self.converting { self.choice = Choice::Export; } }
        });
        // Source.
        ui.horizontal(|ui| {
            if ui.button("File...").clicked() {
                if let Some(path) = rfd::FileDialog::new().add_filter("Audio", &["flac", "wav", "aif", "aiff", "mp3", "m4a", "ogg", "aac"]).pick_file() {
                    self.usb = false;
                    self.source = Some(path);
                    self.rescan();
                }
            }
            if ui.button("Folder...").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    self.usb = false;
                    self.source = Some(path);
                    self.rescan();
                }
            }
            if ui.button("CDJ USB...").clicked() {
                if let Some(path) = rfd::FileDialog::new().set_title("Choose the exported USB root (PIONEER folder inside)").pick_folder() {
                    self.usb = true;
                    self.source = Some(path);
                    self.choice = Choice::Export;
                    self.rescan();
                }
            }
            match &self.source {
                Some(source) => label(ui, short(source, 46), ink::SECONDARY),
                None => label(ui, "Pick a file or a folder", ink::AUX),
            }
        });
        if self.source.as_ref().is_some_and(|s| s.is_dir()) {
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.usb, egui::Checkbox::new(&mut self.recursive, "Include subfolders")).changed() {
                    self.rescan();
                }
                let lossy = self.files.iter().filter(|f| !matches!(f.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("flac" | "wav" | "aif" | "aiff"))).count();
                label(ui, format!("{} audio files ({lossy} lossy)", self.files.len()), ink::AUX);
            });
        }
        if let Some(error) = &self.scan_error { label(ui, error, ink::RED); }
        if self.usb && !self.converting {
            let supported = self.files.iter().filter(|p| usb::supported(p)).count();
            label(ui, format!("CDJ export · {supported} lossless candidates · {} other files kept unchanged", self.files.len() - supported), ink::ORANGE);
        }
        self.file_list(ui);
        if let Some(path) = self.selected.and_then(|i| self.files.get(i)) { waveform(ui, &mut self.preview, path, None); }
        ui.separator();

        // Where the results go.
        let before = (self.export_dir.clone(), self.backup_dir.clone());
        ui.radio_value(&mut self.choice, Choice::Export, "Export to a folder (the originals stay as they are)");
        if self.choice == Choice::Export {
            if !self.usb || self.converting { ui.horizontal(|ui| {
                ui.add_space(24.0);
                if ui.button("Choose...").clicked() {
                    self.export_dir = rfd::FileDialog::new().pick_folder().or(self.export_dir.take());
                }
                label(ui, self.export_dir.as_deref().map_or("No folder yet".into(), |d| short(d, 40)), ink::SECONDARY);
            }); }
            if !self.usb && !self.converting { ui.horizontal(|ui| {
                ui.add_space(24.0);
                label(ui, "Format", ink::AUX);
                ComboBox::from_id_salt("batch-format").selected_text(self.format.label()).show_ui(ui, |ui| {
                    for format in Format::ALL {
                        ui.selectable_value(&mut self.format, format, format.label());
                    }
                });
                if self.format == Format::Same {
                    label(ui, "MP3, M4A and Ogg become FLAC", ink::AUX);
                }
            }); }
            if self.usb && !self.converting {
                ui.horizontal(|ui| {
                    if ui.button("Choose copy folder...").clicked() { self.export_dir = rfd::FileDialog::new().pick_folder().or(self.export_dir.take()); }
                    label(ui, self.export_dir.as_deref().map_or("Empty folder, outside the source export".into(), |d| short(d, 40)), ink::SECONDARY);
                });
            }
        }
        if !self.converting {
        ui.radio_value(&mut self.choice, Choice::Backup, if self.usb { "Back up and verify the whole export, then replace audio" } else { "Replace the originals, keeping a copy of each" });
        if self.choice == Choice::Backup {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                if ui.button("Choose...").clicked() {
                    self.backup_dir = rfd::FileDialog::new().pick_folder().or(self.backup_dir.take());
                }
                label(ui, self.backup_dir.as_deref().map_or("No backup folder yet".into(), |d| short(d, 40)), ink::SECONDARY);
            });
        }
        ui.radio_value(&mut self.choice, Choice::Replace, "Replace the originals (no way back)");
        if self.choice != Choice::Export {
            ui.horizontal(|ui| {
                ui.add_space(24.0);
                label(ui, if self.usb && self.choice == Choice::Backup { "Choose an empty backup folder outside the USB. Cancellation keeps completed replacements; the full original is in the backup." } else if self.usb { "No backup is made. Each audio file is replaced only after its temporary result is complete and validated." } else { "Only FLAC, WAV and AIFF are replaced (lossy files are skipped). VirtualDJ stems of replaced files need recalculating." }, ink::AUX);
            });
        }
        }
        if (self.export_dir.clone(), self.backup_dir.clone()) != before {
            self.rescan(); // an output folder inside the source is left out
        }
        if self.converting {
            ui.checkbox(&mut self.keep_flac, "Keep FLAC for XDJ-1000MK2 / NXS2 (original NXS needs WAV)");
            ui.horizontal(|ui| {
                label(ui, "Rate for converted files", ink::TEXT);
                ComboBox::from_id_salt("conversion-rate").selected_text(if self.rate == 48000 { "48 kHz" } else { "44.1 kHz" }).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.rate, 48000, "48 kHz");
                    ui.selectable_value(&mut self.rate, 44100, "44.1 kHz");
                });
            });
            label(ui, "Compatible FLAC (44.1/48 kHz, 16/24 bit) is copied byte for byte when Keep FLAC is on. Other FLAC is resampled to 24-bit FLAC; other formats become 24-bit WAV. Turn Keep FLAC off for original CDJ-2000NXS compatibility. Re-export converted files from VirtualDJ; playlists/cues are not reassigned. Tags and cover art are kept. Conversion uses FFmpeg/libsoxr and prevents sample clipping; no limiter settings apply.", ink::SECONDARY);
        } else if self.usb {
            label(ui, "Close VirtualDJ/rekordbox before starting. Libraries, paths, tags and timing are preserved. WAV/AIFF (16/24-bit) and FLAC are processed; MP3/M4A stay unchanged. Saved waveforms/gain analysis are not refreshed. FLAC requires NXS2 or newer; check on your player before a set.", ink::AUX);
        } else {
            ui.checkbox(&mut self.keep_tags, "Keep tags and cover art");
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.match_loudness, "Target loudness per file");
                if self.match_loudness {
                    ui.add(egui::DragValue::new(&mut self.target_lufs).range(-60.0..=0.0).speed(0.1).fixed_decimals(1).suffix(" LUFS"));
                }
            });
        }
        ui.separator();

        // The settings the files get (a snapshot at Start).
        if !self.converting {
        let p = &shared.params;
        let preset = p.preset().map_or("custom settings", |i| miniloud_core::params::PRESETS[i].name);
        label(
            ui,
            format!(
                "{}, ceiling {:.1} {}, {preset}. Listen, Match and Bypass do not apply.",
                if self.target().is_some() { "Auto drive (0 to +30 dB), one file at a time".to_owned() }
                else { format!("Drive {:+.1} dB", -p.plain(ParamId::Threshold) + 0.0) },
                p.plain(ParamId::Output),
                if p.on(ParamId::TruePeak) { "dBTP" } else { "dB" }
            ),
            ink::SECONDARY,
        );
        }

        // Start (with a confirmation for replacing without a backup).
        let blocker = self.blocker();
        ui.horizontal(|ui| {
            if self.confirming {
                label(ui, format!("Replace {} files? This cannot be undone.", self.files.len()), ink::RED);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Replace").clicked() {
                        self.start(shared);
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirming = false;
                    }
                });
            } else {
                if let Some(reason) = blocker {
                    label(ui, reason, ink::AUX);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(blocker.is_none() && self.source.is_some(), Button::new("Start")).clicked() {
                        if self.choice == Choice::Replace {
                            self.confirming = true;
                        } else {
                            self.start(shared);
                        }
                    }
                });
            }
        });
    }

    /// The files the batch would process, before it starts.
    fn file_list(&mut self, ui: &mut egui::Ui) {
        list_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.files.is_empty() {
                let text = if self.source.is_some() { "No audio files there." } else { "The files show here once you pick a file or a folder." };
                ui.add_sized(vec2(ui.available_width(), ROW * 2.0), egui::Label::new(RichText::new(text).color(ink::AUX)));
                return;
            }
            let root = self.root();
            let replacing = self.choice != Choice::Export;
            ScrollArea::vertical().max_height(ROW * SETUP_ROWS).auto_shrink([false, true]).show_rows(ui, ROW, self.files.len(), |ui, rows| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for i in rows {
                    let file = &self.files[i];
                    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase();
                    let text = if self.converting { if convert::extension(file, self.keep_flac) == "flac" { "FLAC · keep / resample".into() } else { format!("{ext} → WAV") } } else if self.usb && !usb::supported(file) { format!("{ext} · unchanged") } else { match (batch::is_lossless(file), replacing) {
                        (true, _) => ext,
                        (false, false) => format!("{ext} · lossy"),
                        (false, true) => format!("{ext} · lossy, skipped"),
                    } };
                    let response = file_row(ui, i, &display_name(root.as_deref(), file), self.selected == Some(i), Mark::Dot(ink::AUX), |ui, painter, rect| {
                        status_text(ui, painter, rect, &text, ink::AUX);
                    }).on_hover_text(file.display().to_string());
                    if response.clicked() { self.selected = Some(i); }
                }
            });
        });
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        let Some(run) = self.run.as_mut() else { return };
        let progress = run.progress.clone();
        let total = progress.total.load(Ordering::Relaxed).max(1);
        let (done, skipped, failed) = (progress.done.load(Ordering::Relaxed), progress.skipped.load(Ordering::Relaxed), progress.failed.load(Ordering::Relaxed));
        let finished = progress.finished.load(Ordering::Relaxed);
        let states = progress.files.lock().map(|f| f.clone()).unwrap_or_default();
        let count = done + skipped + failed;
        if finished && run.took.is_none() {
            run.took = Some(run.started.elapsed());
        }
        let elapsed = run.took.unwrap_or_else(|| run.started.elapsed());
        let mut job_failed = false;
        if let Some(reason) = progress.plan_error.lock().unwrap().as_deref() {
            job_failed = true;
            label(ui, format!("No files processed. {reason}"), ink::RED);
        }
        if let Some(status) = &run.usb_status {
            let status = status.lock().unwrap();
            job_failed = status.error;
            label(ui, &status.message, if status.error { ink::RED } else { ink::SECONDARY });
        }
        if let Some(target) = run.target {
            label(ui, format!("Target {target:.1} LUFS per file · Miss means the result is more than 0.05 LU from the target."), ink::SECONDARY);
        }
        if run.converting { label(ui, "Compatible FLAC is copied unchanged when enabled. Other files: analyze → resample → prevent clipping → write and verify. Re-export converted files from VirtualDJ before using them on a USB.", ink::SECONDARY); }
        // Files in progress count by their share written, so the bar and the estimate move smoothly.
        let work = count as f32 + states.iter().map(|s| if let FileState::Working(share) = s { *share } else { 0.0 }).sum::<f32>();

        // Counts on the left, time on the right.
        ui.horizontal(|ui| {
            label(ui, format!("{count} of {total}"), ink::TEXT);
            let mut parts = vec![format!("{done} done")];
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
            if failed > 0 {
                parts.push(format!("{failed} failed"));
            }
            label(ui, parts.join(" · "), if failed > 0 { ink::RED } else { ink::AUX });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let time = if finished {
                    format!("took {}", clock(elapsed))
                } else if work > 0.2 && elapsed.as_secs_f32() > 1.0 {
                    let left = elapsed.as_secs_f32() * (total as f32 - work).max(0.0) / work;
                    format!("{} · about {} left", clock(elapsed), clock(Duration::from_secs_f32(left + 0.5)))
                } else {
                    clock(elapsed)
                };
                label(ui, time, ink::AUX);
            });
        });

        // The whole batch.
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
        let share = (work / total as f32).clamp(0.0, 1.0);
        let fill = match (finished, failed > 0 || job_failed || progress.cancel.load(Ordering::Relaxed)) {
            (true, true) => ink::RED,
            (true, false) => ink::GREEN,
            _ => ink::ORANGE,
        };
        ui.painter().rect_filled(bar, 3.0, ink::RAIL);
        ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * share, bar.height())), 3.0, fill);

        // Every file with its state; the list follows the first file in progress.
        ui.checkbox(&mut self.follow, "Follow active file (click a row to inspect another)");
        let active = states.iter().position(|s| matches!(s, FileState::Working(_)));
        if self.follow && active.is_some() { self.selected = active; }
        if let Some(i) = self.selected {
            if let Some(path) = self.files.get(i) {
                let share = match states.get(i) { Some(FileState::Working(share)) => Some(*share), Some(FileState::Done(_)) => Some(1.0), _ => None };
                waveform(ui, &mut self.preview, path, share);
            }
        }
        let follow = active.filter(|&i| self.follow && run.followed != Some(i));
        if follow.is_some() {
            run.followed = follow;
        }
        let names = &run.names;
        list_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ScrollArea::vertical().max_height(ROW * RUN_ROWS).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, (name, state)) in names.iter().zip(&states).enumerate() {
                    let mark = match state {
                        FileState::Waiting => Mark::Dot(ink::TICK),
                        FileState::Working(_) => Mark::Ring(ink::ORANGE),
                        FileState::Done(_) => Mark::Check,
                        FileState::Skipped(_) => Mark::Dot(ink::AUX),
                        FileState::Failed(_) => Mark::Cross,
                    };
                    let response = file_row(ui, i, name, self.selected == Some(i), mark, |ui, painter, rect| match state {
                        FileState::Waiting => status_text(ui, painter, rect, if finished { "not processed" } else { "waiting" }, ink::AUX),
                        FileState::Working(_) if finished => status_text(ui, painter, rect, "not completed", ink::AUX),
                        FileState::Working(share) if *share > 0.0 => {
                            let rail = Rect::from_min_size(pos2(rect.left(), rect.center().y - 2.0), vec2(rect.width() - 44.0, 4.0));
                            painter.rect_filled(rail, 2.0, ink::RAIL);
                            painter.rect_filled(Rect::from_min_size(rail.min, vec2(rail.width() * share.clamp(0.0, 1.0), rail.height())), 2.0, ink::ORANGE);
                            painter.text(pos2(rect.right(), rect.center().y), Align2::RIGHT_CENTER, format!("{:.0}%", share * 100.0), FontId::proportional(12.0), ink::SECONDARY);
                        }
                        FileState::Working(_) => status_text(ui, painter, rect, "working", ink::ORANGE),
                        FileState::Done(report) => {
                            let text = if run.converting { format!("{} · {:.1} kHz", convert::extension(&self.files[i], run.keep_flac).to_ascii_uppercase(), f64::from(report.output.rate) / 1000.0) }
                                else { format!("{:.1} → {:.1} LUFS", report.input.integrated_lufs, report.output.integrated_lufs) };
                            let missed = run.target.is_some_and(|t| (report.output.integrated_lufs - t).abs() > batch::TARGET_TOLERANCE);
                            if missed {
                                status_text(ui, painter, rect, &format!("Miss · {:.2} LUFS", report.output.integrated_lufs), ink::ORANGE);
                            } else {
                                status_text(ui, painter, rect, &text, ink::SECONDARY);
                            }
                        }
                        FileState::Skipped(reason) => status_text(ui, painter, rect, reason, ink::AUX),
                        FileState::Failed(reason) => status_text(ui, painter, rect, reason, ink::RED),
                    });
                    if response.clicked() { self.selected = Some(i); self.follow = false; }
                    match state {
                        FileState::Skipped(reason) | FileState::Failed(reason) => {
                            response.on_hover_text(reason);
                        }
                        FileState::Done(report) => {
                            response.on_hover_text(format!(
                                "{:.1} LUFS to {:.1} LUFS, true peak {:.1} dBTP, up to {:.1} dB of reduction",
                                report.input.integrated_lufs, report.output.integrated_lufs, report.output.true_peak_db, report.reduction_db
                            ));
                        }
                        _ if follow == Some(i) => response.scroll_to_me(Some(Align::Center)),
                        _ => {}
                    }
                }
            });
        });

        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if finished {
                    if ui.button("Done").clicked() {
                        self.run = None;
                        self.rescan();
                    }
                } else if progress.cancel.load(Ordering::Relaxed) {
                    label(ui, "Cancelling; completed files remain processed...", ink::AUX);
                } else if ui.button("Cancel").clicked() {
                    progress.cancel.store(true, Ordering::Relaxed);
                }
            });
        });
    }
}
