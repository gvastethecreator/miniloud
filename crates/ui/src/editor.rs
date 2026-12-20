//! MiniLoud editor, compact layout (after the "Compacta" proposal): 700 x 496, dark surface,
//! sentence-case labels, one sans family (Inter) with tabular figures.
//!
//! Three zones share one grid. Left: short-term loudness in large type over the momentary scale,
//! then integrated, peak (true peak) and PLR. Centre: the two controls used most, Drive and
//! Ceiling, as vertical faders. Right: input / output meters and the gain-reduction history.
//! Below: Release, Lookahead and Guard as small horizontal sliders; the footer holds the switches
//! and the latency. Color stays information: the meters' level zones only.
//!
//! Everything is laid out on the base size and drawn through `Grid`, which scales and centers the
//! design to the window. Every value can be typed: click it, type, Enter applies, Esc cancels.
//! The window itself (host embedding, sizing) lives in `gui.rs`; this file only draws and edits.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use egui::{
    self, pos2, vec2, Align, Align2, Area, CentralPanel, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Id, Key, Mesh, Modifiers, Order, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    TextEdit, TextStyle, Ui, Vec2,
};

use miniloud_core::engine::{meter_fraction, Meters, Shared, EDITOR_HEIGHT as HEIGHT, EDITOR_WIDTH as WIDTH, METER_SCALE};
use miniloud_core::params::{preset_values, ParamId, Params, Values, PRESETS};
use miniloud_core::user_presets;

/// Smallest window, as a fraction of the base size.
pub const MIN_SCALE: f32 = 0.75;

/// What the editor needs from the plugin format: tell the host about edits and ask it to resize.
pub trait EditorHost {
    fn begin_edit(&self, id: ParamId);
    fn perform_edit(&self, id: ParamId, normalized: f32);
    fn end_edit(&self, id: ParamId);
    /// Asks the host for a new window size (logical pixels). True when the host accepted.
    fn request_resize(&self, width: u32, height: u32) -> bool;
    /// A host with its own on / off for the effect (VirtualDJ) returns its state; the power icon then
    /// shows and switches that instead of the bypass parameter.
    fn power(&self) -> Option<bool> {
        None
    }
    fn toggle_power(&self) {}
}

/// Applies edits to the shared parameters right away (every host, even one that never sends the
/// change back, sees the control move and hears it) and reports them to the host for automation.
pub struct Setter<'a> {
    params: &'a Params,
    host: &'a dyn EditorHost,
    /// Set when an edit gesture ends, so the frame records an undo step.
    committed: Cell<bool>,
}

impl Setter<'_> {
    fn begin(&self, id: ParamId) {
        self.host.begin_edit(id);
    }

    fn set(&self, id: ParamId, normalized: f32) {
        self.params.set_normalized(id, normalized);
        self.host.perform_edit(id, self.params.normalized(id));
    }

    fn end(&self, id: ParamId) {
        self.host.end_edit(id);
        self.committed.set(true);
    }

    /// One complete edit (begin, set, end), for clicks and typed values.
    fn edit(&self, id: ParamId, normalized: f32) {
        self.begin(id);
        self.set(id, normalized);
        self.end(id);
    }
}

// ------------------------------------------------------------------ geometry (base px)

const LEFT: f32 = 32.0;
const RIGHT: f32 = 668.0;
const HEADER_Y: f32 = 33.0;
const RULE_TOP: f32 = 66.0;
/// Left column: loudness and its statistics.
const COLUMN_END: f32 = 212.0;
const SHORT_TERM_LABEL: f32 = 102.0;
const MOMENTARY_Y: f32 = 198.0;
const STATS_Y: [f32; 3] = [258.0, 290.0, 322.0];
/// Centre: the two main faders.
const DRIVE_X: f32 = 272.0;
const CEILING_X: f32 = 358.0;
const FADER_LABEL: f32 = 102.0;
const TRACK_TOP: f32 = 132.0;
const TRACK_BOTTOM: f32 = 268.0;
const FADER_VALUE: f32 = 300.0;
const DIVIDER_X: f32 = 418.0;
/// Right column: meters and the gain-reduction history.
const MONITOR_X: f32 = 444.0;
const METER_X0: f32 = 474.0;
const METER_X1: f32 = 626.0;
const IN_Y: f32 = 100.0;
const OUT_Y: f32 = 131.0;
const SCALE_Y: f32 = 164.0;
const GR_LABEL: f32 = 210.0;
const TRACE_TOP: f32 = 235.0;
const TRACE_BOTTOM: f32 = 300.0;
const TRACE_RIGHT: f32 = 646.0;
const RULE_MIDDLE: f32 = 356.0;
/// The three secondary controls: (left, right) of each column.
const SECONDARY: [(f32, f32); 3] = [(32.0, 212.0), (260.0, 440.0), (488.0, 668.0)];
const SECONDARY_LABEL: f32 = 388.0;
const SLIDER_Y: f32 = 420.0;
const RULE_BOTTOM: f32 = 450.0;
const FOOTER_Y: f32 = 474.0;
/// Footer switches (left edges of their boxes).
const SWITCHES_X: [f32; 4] = [32.0, 150.0, 262.0, 358.0];

/// Frames of gain-reduction history (about 6 s at 48 fps).
const TRACE_FRAMES: usize = 288;
/// Depths the trace scale picks from: the smallest that holds the whole visible history.
const TRACE_RANGES_DB: [f32; 4] = [12.0, 18.0, 24.0, 36.0];
/// The trace follows the reduction with meter ballistics: instant rise, this fall rate.
const TRACE_FALL_DB_PER_S: f32 = 12.0;

/// The editor's colors, also for controls a host draws next to it (the standalone app's bar).
pub mod ink {
    use super::Color32;
    pub const SURFACE: Color32 = Color32::from_rgb(0x08, 0x08, 0x08);
    pub const TEXT: Color32 = Color32::from_rgb(0xE5, 0xE5, 0xE5);
    pub const SECONDARY: Color32 = Color32::from_rgb(0xAD, 0xAD, 0xAD);
    pub const AUX: Color32 = Color32::from_rgb(0x80, 0x80, 0x80);
    pub const SEPARATOR: Color32 = Color32::from_rgb(0x20, 0x20, 0x20);
    pub const RAIL: Color32 = Color32::from_rgb(0x19, 0x19, 0x19);
    pub const RAIL_FILL: Color32 = Color32::from_rgb(0x4A, 0x4A, 0x4A);
    pub const CAP: Color32 = Color32::from_rgb(0x36, 0x36, 0x36);
    pub const CAP_EDGE: Color32 = Color32::from_rgb(0x5C, 0x5C, 0x5C);
    pub const MARK: Color32 = Color32::from_rgb(0xD2, 0xD2, 0xD2);
    pub const TICK: Color32 = Color32::from_rgb(0x3A, 0x3A, 0x3A);
    pub const GREEN: Color32 = Color32::from_rgb(0x54, 0xC8, 0x7D);
    pub const GREEN_HOVER: Color32 = Color32::from_rgb(0x7B, 0xE0, 0x9D);
    pub const YELLOW: Color32 = Color32::from_rgb(0xD5, 0xCD, 0x53);
    pub const ORANGE: Color32 = Color32::from_rgb(0xD9, 0x97, 0x52);
    pub const RED: Color32 = Color32::from_rgb(0xD6, 0x5D, 0x54);
}

const PEAK_HOLD_S: f32 = 1.5;
const METER_FALL_DB_PER_S: f32 = 20.0;

#[derive(Clone, Copy)]
struct Bar {
    value: f32,
    peak: f32,
    age: f32,
}

impl Bar {
    fn new(floor: f32) -> Self {
        Self { value: floor, peak: floor, age: 0.0 }
    }

    /// Rise instantly, fall at the meter ballistics; hold the peak for `PEAK_HOLD_S`.
    fn update(&mut self, input: f32, dt: f32) {
        self.value = input.max(self.value - METER_FALL_DB_PER_S * dt);
        if input >= self.peak || self.age > PEAK_HOLD_S {
            self.peak = input.max(self.value);
            self.age = 0.0;
        } else {
            self.age += dt;
        }
    }
}

/// A value being typed.
struct Entry {
    id: ParamId,
    text: String,
    /// Focus the field on its first frame.
    fresh: bool,
}

pub struct GuiState {
    input: [Bar; 2],
    output: [Bar; 2],
    reduction: Bar,
    true_peak: Bar,
    loudness: Bar,
    trace: VecDeque<f32>,
    entry: Option<Entry>,
    preset_menu: bool,
    /// Undo history of editor edits: the values before each edit, and the ones undone.
    undo: Vec<Values>,
    redo: Vec<Values>,
    /// The values after the last recorded step (follows host changes between edits).
    last: Option<Values>,
    /// User presets as listed when the preset list opened.
    user_presets: Vec<String>,
    /// The user preset last loaded or saved, with its values (its name shows while they match).
    user_current: Option<(String, Values)>,
    /// Name being typed for "Save as", and whether its field still needs focus.
    naming: Option<(String, bool)>,
    /// A user preset whose delete button was clicked once (the second click deletes).
    confirm_delete: Option<String>,
    /// The logo and the mascot's two faces (neutral, surprised), uploaded on first use.
    logo: Option<egui::TextureHandle>,
    icon: Option<[egui::TextureHandle; 2]>,
    /// The about page replaces the controls while open.
    about: bool,
    /// The mascot's motion on the about page.
    mascot: Mascot,
}

/// The mascot on the about page. Silent, it stands still. With sound, each beat squashes it and it
/// springs back like jelly, its base fixed on the floor, while the gain reduction flows into its ear.
#[derive(Default)]
struct Mascot {
    /// 0 when silent, 1 while sound plays (smoothed, so the line fades between the two).
    active: f32,
    /// Input peak of this frame (dB), unsmoothed so beats stand out, and how long no audio block
    /// arrived (s): frames without a block hold the last peak for a while instead of reading silence.
    frame_db: f32,
    empty_s: f32,
    /// Slow average of the input peak level (dB), to find beats above it.
    average_db: f32,
    /// Time since the last beat (s).
    since_beat: f32,
    /// Stretch of the body: 0 at rest, below 0 squashed, above 0 stretched; and its speed (1/s).
    stretch: f32,
    speed: f32,
    /// Gain reduction of recent frames (dB), oldest first.
    history: VecDeque<f32>,
}

impl Default for GuiState {
    fn default() -> Self {
        Self {
            input: [Bar::new(-60.0); 2],
            output: [Bar::new(-60.0); 2],
            reduction: Bar::new(0.0),
            true_peak: Bar::new(-120.0),
            loudness: Bar::new(-60.0),
            trace: VecDeque::from(vec![0.0; TRACE_FRAMES]),
            entry: None,
            preset_menu: false,
            undo: Vec::new(),
            redo: Vec::new(),
            last: None,
            user_presets: Vec::new(),
            user_current: None,
            naming: None,
            confirm_delete: None,
            logo: None,
            icon: None,
            about: false,
            mascot: Mascot::default(),
        }
    }
}

const UNDO_STEPS: usize = 64;

/// Applies saved values (all but bypass, which presets and undo leave alone).
fn restore(setter: &Setter, to: &Values) {
    for (&id, &value) in ParamId::ALL.iter().zip(to) {
        if id != ParamId::Bypass && setter.params.normalized(id) != value {
            setter.edit(id, value);
        }
    }
}

/// Values equal apart from bypass.
fn same_values(a: &Values, b: &Values) -> bool {
    ParamId::ALL.iter().zip(a.iter().zip(b)).all(|(&id, (x, y))| id == ParamId::Bypass || (x - y).abs() < 1e-5)
}

/// Records an undo step after an editor edit and applies Ctrl+Z / Ctrl+Shift+Z (or Ctrl+Y).
/// Host changes between edits are absorbed, not recorded.
fn undo_redo(ctx: &egui::Context, setter: &Setter, gui: &mut GuiState) {
    let now = setter.params.values();
    let last = *gui.last.get_or_insert(now);
    if setter.committed.get() {
        if now != last {
            gui.undo.push(last);
            if gui.undo.len() > UNDO_STEPS {
                gui.undo.remove(0);
            }
            gui.redo.clear();
        }
        gui.last = Some(now);
    } else if gui.entry.is_none() && !ctx.egui_is_using_pointer() {
        gui.last = Some(now);
    }
    let (undo, redo) = ctx.input_mut(|i| {
        let redo = i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || i.consume_key(Modifiers::COMMAND, Key::Y);
        (i.consume_key(Modifiers::COMMAND, Key::Z), redo)
    });
    let (from, to) = if undo {
        (&mut gui.undo, &mut gui.redo)
    } else if redo {
        (&mut gui.redo, &mut gui.undo)
    } else {
        return;
    };
    if let Some(target) = from.pop() {
        to.push(setter.params.values());
        restore(setter, &target);
        gui.last = Some(setter.params.values());
    }
}

/// Maps base-grid coordinates to the window: uniform scale `k`, centered at origin `o`.
#[derive(Clone, Copy)]
struct Grid {
    o: Pos2,
    k: f32,
}

impl Grid {
    fn fit(rect: Rect) -> Self {
        let k = (rect.width() / WIDTH as f32).min(rect.height() / HEIGHT as f32);
        let used = vec2(WIDTH as f32, HEIGHT as f32) * k;
        Self { o: rect.min + (rect.size() - used) * 0.5, k }
    }

    fn p(&self, x: f32, y: f32) -> Pos2 {
        self.o + vec2(x, y) * self.k
    }

    fn v(&self, x: f32, y: f32) -> Vec2 {
        vec2(x, y) * self.k
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(self.p(x0, y0), self.p(x1, y1))
    }

    fn font(&self, face: &str, size: f32) -> FontId {
        FontId::new(size * self.k, FontFamily::Name(face.into()))
    }

    /// Stroke of `width` base px; hairlines never drop below one physical-ish pixel.
    fn stroke(&self, width: f32, color: Color32) -> Stroke {
        Stroke::new((width * self.k).max(1.0), color)
    }

    fn line(&self, painter: &Painter, a: (f32, f32), b: (f32, f32), width: f32, color: Color32) {
        painter.line_segment([self.p(a.0, a.1), self.p(b.0, b.1)], self.stroke(width, color));
    }

    fn hrule(&self, painter: &Painter, y: f32) {
        self.line(painter, (LEFT, y), (RIGHT, y), 1.0, ink::SEPARATOR);
    }

    fn text(&self, painter: &Painter, x: f32, y: f32, anchor: Align2, text: impl ToString, face: &str, size: f32, color: Color32) -> Rect {
        painter.text(self.p(x, y), anchor, text, self.font(face, size), color)
    }

    /// Converts window-space coordinates back to the base grid.
    fn base_x(&self, x: f32) -> f32 {
        (x - self.o.x) / self.k
    }

    fn base_y(&self, y: f32) -> f32 {
        (y - self.o.y) / self.k
    }
}

fn gain_db(gain: f32) -> f32 {
    if gain > 1e-6 { 20.0 * gain.log10() } else { -120.0 }
}

/// One editor frame. Returns a new window size (logical pixels) while the user drags the resize corner.
pub fn frame(root: &mut Ui, gui: &mut GuiState, shared: &Shared, host: &dyn EditorHost) -> Option<(u32, u32)> {
    let meters = &shared.meters;
    let ctx = root.ctx().clone();
    let params = &shared.params;
    let setter = &Setter { params, host, committed: Cell::new(false) };
    let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.1);
    let mut frame_db = -120.0_f32;
    for ch in 0..2 {
        let peak = gain_db(meters.input_peak[ch].take());
        frame_db = frame_db.max(peak);
        gui.input[ch].update(peak, dt);
        gui.output[ch].update(gain_db(meters.output_peak[ch].take()), dt);
    }
    gui.mascot.feed(frame_db, dt);
    // Below 0.05 dB is rounding in the gain path, not limiting.
    let reduction = meters.reduction_db.take();
    let reduction = if reduction < 0.05 { 0.0 } else { reduction };
    gui.reduction.update(reduction, dt);
    let last = gui.trace.back().copied().unwrap_or(0.0);
    gui.trace.pop_front();
    gui.trace.push_back(reduction.max(last - TRACE_FALL_DB_PER_S * dt));
    let sample_peak = gui.output[0].value.max(gui.output[1].value);
    gui.true_peak.update(gain_db(meters.output_true_peak.take()).max(sample_peak), dt);
    let momentary = meters.momentary.load();
    gui.loudness.update(if momentary.is_finite() { momentary } else { -60.0 }, dt);

    let mut resize = None;
    CentralPanel::default().frame(egui::Frame::NONE.fill(ink::SURFACE)).show(root, |ui| {
        let full = ui.max_rect();
        let g = Grid::fit(full);
        let painter = ui.painter().clone();
        if logo(ui, &g, gui) {
            gui.about = !gui.about;
            gui.preset_menu = false;
        }
        if gui.about {
            about(ui, &g, gui, dt);
            return;
        }
        g.hrule(&painter, RULE_TOP);
        g.hrule(&painter, RULE_MIDDLE);
        g.hrule(&painter, RULE_BOTTOM);
        g.line(&painter, (DIVIDER_X, 90.0), (DIVIDER_X, 330.0), 1.0, ink::SEPARATOR);

        presets(ui, &g, setter, gui);
        bypass(ui, &g, setter);
        reading(ui, &g, params, meters, gui);
        main_fader(ui, &g, setter, gui, ParamId::Threshold, "Drive", DRIVE_X, TIP_DRIVE);
        main_fader(ui, &g, setter, gui, ParamId::Output, "Ceiling", CEILING_X, TIP_CEILING);
        guard_note(&g, &painter, meters);
        level_meters(&g, &painter, gui, params.plain(ParamId::Output));
        trace(&g, &painter, gui);
        for (i, (id, name, tip)) in [(ParamId::Release, "Release", TIP_RELEASE), (ParamId::Lookahead, "Lookahead", TIP_LOOKAHEAD), (ParamId::MaxReduction, "Guard", TIP_GUARD)].into_iter().enumerate() {
            slider(ui, &g, setter, gui, id, name, SECONDARY[i], tip);
        }
        footer(ui, &g, setter, shared);
        resize = resize_corner(ui, full);
        if gui.preset_menu {
            preset_menu(&ctx, &g, setter, gui);
        }
    });
    undo_redo(&ctx, setter, gui);
    resize
}

/// A small hatch in the bottom-right corner; dragging it asks for a new window size.
fn resize_corner(ui: &mut Ui, full: Rect) -> Option<(u32, u32)> {
    let size = 14.0;
    let corner = Rect::from_min_max(full.max - vec2(size, size), full.max);
    let response = ui.interact(corner, ui.scope_id().with("resize-corner"), Sense::drag());
    let color = if response.hovered() || response.dragged() { ink::SECONDARY } else { ink::TICK };
    let painter = ui.painter();
    for k in [4.0, 8.0] {
        painter.line_segment([pos2(full.max.x - k, full.max.y - 2.0), pos2(full.max.x - 2.0, full.max.y - k)], Stroke::new(1.0_f32, color));
    }
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
    }
    let pointer = response.interact_pointer_pos().filter(|_| response.dragged())?;
    let min = vec2(WIDTH as f32, HEIGHT as f32) * MIN_SCALE;
    let wanted = (pointer - full.min + vec2(size, size) * 0.5).max(min);
    Some((wanted.x.round() as u32, wanted.y.round() as u32))
}

pub fn setup(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let faces: [(&str, &'static [u8]); 3] = [
        ("regular", include_bytes!("../assets/fonts/Inter-Regular-subset.ttf")),
        ("medium", include_bytes!("../assets/fonts/Inter-Medium-subset.ttf")),
        ("semibold", include_bytes!("../assets/fonts/Inter-SemiBold-subset.ttf")),
    ];
    for (name, bytes) in faces {
        fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
        fonts.families.insert(FontFamily::Name(name.into()), vec![name.to_owned()]);
    }
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "regular".to_owned());
    ctx.set_fonts(fonts);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = ink::SURFACE;
    visuals.extreme_bg_color = ink::SURFACE;
    visuals.selection.bg_fill = Color32::from_rgb(0x3A, 0x3A, 0x3A);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, ink::TEXT);
    // Tooltips and the preset list: a dark card, faint outline, no shadow.
    visuals.window_fill = Color32::from_rgb(0x12, 0x12, 0x12);
    visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x2C, 0x2C, 0x2C));
    visuals.window_corner_radius = CornerRadius::same(4);
    visuals.popup_shadow = Default::default();
    visuals.override_text_color = Some(ink::SECONDARY);
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|style| {
        style.text_styles.insert(TextStyle::Body, FontId::new(12.0, FontFamily::Proportional));
        style.spacing.tooltip_width = 240.0;
        // Tooltips wait for a still pointer, so they never pop up while working.
        style.interaction.tooltip_delay = 1.0;
    });
}

// ------------------------------------------------------------------ texts

const TIP_DRIVE: &str = "How hard the signal is pushed into the limiter: more drive, more loudness and more gain reduction. Double-click to reset.";
const TIP_CEILING: &str = "The highest level that leaves the plugin (true peak when True Peak is on).";
const TIP_RELEASE: &str = "How fast the gain recovers after a peak. Shorter is louder and denser, longer is cleaner.";
const TIP_LOOKAHEAD: &str = "How far ahead the limiter sees peaks. Longer attacks are smoother but add latency.";
const TIP_GUARD: &str = "Caps the average gain reduction: when it stays above this limit, the drive is lowered slowly until it does not. Off at the right end.";
const TIP_TRUE_PEAK: &str = "Also catches peaks between samples, so the output stays under the ceiling after conversion.";
const TIP_ADAPTIVE: &str = "A slower second release and a hold for steady bass: less distortion at the same loudness.";
const TIP_LISTEN: &str = "Hear only what the limiter removes. If you can hear the music itself, lower the drive.";
const TIP_MATCH: &str = "Play the result at the input's level, so switching the power icon compares the sound, not the loudness. Turn it off for the final output.";
const TIP_BYPASS: &str = "MINILOUD is on. Click to bypass: the unprocessed signal, with the same delay, to compare.";
const TIP_BYPASSED: &str = "Bypassed: the unprocessed signal, with the same delay. Click to turn MINILOUD back on.";
const TIP_POWER_ON: &str = "MINILOUD is on. Click to turn it off.";
const TIP_POWER_OFF: &str = "MINILOUD is off. Click to turn it on.";
const TIP_PRESET: &str = "Factory presets set ceiling, release, lookahead and the switches; drive and guard stay. Your own presets (Save as) keep everything.";
const TIP_VALUE: &str = "Click to type a value. Enter applies, Esc cancels.";

fn fmt_signed(v: f32, decimals: usize, plus: bool) -> String {
    let v = if v.abs() < 0.5 * 10f32.powi(-(decimals as i32)) { 0.0 } else { v };
    let s = format!("{:.*}", decimals, v.abs());
    if v < 0.0 {
        format!("\u{2212}{s}")
    } else if plus && v > 0.0 {
        format!("+{s}")
    } else {
        s
    }
}

fn fmt_lufs(v: f32) -> String {
    if v.is_finite() && v > -70.0 { fmt_signed(v, 1, false) } else { "\u{2212}\u{2212}.\u{2212}".to_owned() }
}

fn fmt_peak(v: f32) -> String {
    if v > -100.0 { fmt_signed(v, 1, false) } else { "\u{2212}\u{221e}".to_owned() }
}

/// Flat bar split at the zone bounds, from `lo` to `value`; `rect_of(a, b)` is the bar between two meter values.
fn zoned_fill(painter: &Painter, zones: &[(f32, Color32)], lo: f32, value: f32, rect_of: impl Fn(f32, f32) -> Rect) {
    let mut from = lo;
    for &(bound, c) in zones {
        let to = value.min(bound);
        if to > from {
            painter.rect_filled(rect_of(from, to), 0.0, c);
        }
        from = from.max(bound);
        if from >= value {
            break;
        }
    }
}

/// A number with its unit after it, smaller; `anchor` places the pair. Returns the number's rect.
fn number(g: &Grid, painter: &Painter, x: f32, y: f32, anchor: Align2, value: &str, unit: &str, size: f32, color: Color32) -> Rect {
    let value_galley = painter.layout_no_wrap(value.to_owned(), g.font("medium", size), color);
    let unit_size = (size * 0.55).max(9.5);
    let unit_galley = painter.layout_no_wrap(unit.to_owned(), g.font("regular", unit_size), ink::AUX);
    let gap = if unit.is_empty() { 0.0 } else { 4.0 * g.k };
    let total = vec2(value_galley.size().x + gap + unit_galley.size().x, value_galley.size().y);
    let rect = anchor.anchor_size(g.p(x, y), total);
    let value_rect = Rect::from_min_size(rect.min, value_galley.size());
    // Units sit on the number's baseline.
    let unit_pos = pos2(value_rect.max.x + gap, value_rect.max.y - unit_galley.size().y - size * 0.1 * g.k);
    painter.galley(value_rect.min, value_galley, color);
    painter.galley(unit_pos, unit_galley, ink::AUX);
    value_rect
}

// ------------------------------------------------------------------ header

const LOGO: &[u8] = include_bytes!("../assets/logo.png");
/// Logo height on the base grid (the PNG is rendered 192 px tall, sharp up to about 6x).
const LOGO_HEIGHT: f32 = 30.0;

/// The logo, left-aligned on the header line. Clicking it opens or closes the about page.
fn logo(ui: &mut Ui, g: &Grid, gui: &mut GuiState) -> bool {
    let texture = gui.logo.get_or_insert_with(|| ui.ctx().load_texture("logo", decode_png(LOGO), SMOOTH));
    let [w, h] = texture.size();
    let width = LOGO_HEIGHT * w as f32 / h as f32;
    let rect = g.rect(LEFT, HEADER_Y - LOGO_HEIGHT * 0.5, LEFT + width, HEADER_Y + LOGO_HEIGHT * 0.5);
    let response = ui.interact(rect, ui.scope_id().with("logo"), Sense::click());
    let tint = if response.hovered() { Color32::from_gray(200) } else { Color32::WHITE };
    ui.painter().image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let clicked = response.clicked();
    response.on_hover_text(if gui.about { "Back to the controls" } else { "About MINILOUD" });
    clicked
}

/// Images are drawn well below their size: mipmaps keep their edges soft instead of aliased.
const SMOOTH: egui::TextureOptions = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));

/// Decodes an embedded 8-bit RGBA PNG.
fn decode_png(bytes: &[u8]) -> egui::ColorImage {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("embedded PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("embedded PNG size")];
    let info = reader.next_frame(&mut pixels).expect("embedded PNG");
    assert_eq!((info.color_type, info.bit_depth), (png::ColorType::Rgba, png::BitDepth::Eight));
    egui::ColorImage::from_rgba_unmultiplied([info.width as usize, info.height as usize], &pixels[..info.buffer_size()])
}

// ------------------------------------------------------------------ about page

/// The mascot's faces: neutral while silent, surprised while sound plays.
const ICON: &[u8] = include_bytes!("../assets/icon.png");
const ICON_NEUTRAL: &[u8] = include_bytes!("../assets/icon-neutral.png");
const GITHUB: &str = "https://github.com/gvastethecreator";
const INSTAGRAM: &str = "https://instagram.com/gvastethecreator";
/// About page: the icon and credits on the left, a short guide on the right.
const ABOUT_SPLIT: f32 = 272.0;
/// The mascot and its waves, as one group centred in the left column.
const ICON_CENTER: (f32, f32) = (107.0, 178.0);
const ICON_HEIGHT: f32 = 104.0;
const GUIDE_X: f32 = 302.0;
const GUIDE_TEXT_X: f32 = 388.0;
const GUIDE_TOP: f32 = 110.0;
const GUIDE_ROW: f32 = 33.0;
const GUIDE: [(&str, &str); 10] = [
    ("Drive", "Pushes the signal in. More drive, more loudness."),
    ("Ceiling", "The highest level that leaves the plugin."),
    ("Release", "How fast the gain comes back. Shorter is denser."),
    ("Lookahead", "How early peaks are seen. Longer is smoother."),
    ("Guard", "Caps the average reduction by easing the drive."),
    ("True Peak", "Also catches the peaks between samples."),
    ("Adaptive", "A slower release on steady bass: less distortion."),
    ("Listen", "Hear only what the limiter takes away."),
    ("Match", "Plays the result at the input's level, to compare fairly."),
    ("Power", "Grey is bypass: the dry signal, same delay, to compare."),
];

fn about(ui: &mut Ui, g: &Grid, gui: &mut GuiState, dt: f32) {
    let painter = ui.painter().clone();
    g.hrule(&painter, RULE_TOP);
    g.line(&painter, (ABOUT_SPLIT, 90.0), (ABOUT_SPLIT, FOOTER_Y + 8.0), 1.0, ink::SEPARATOR);

    // Close, top right (Esc too).
    let hit = g.rect(RIGHT - 70.0, HEADER_Y - 13.0, RIGHT + 4.0, HEADER_Y + 13.0);
    let response = ui.interact(hit, ui.scope_id().with("about-close"), Sense::click());
    let color = if response.hovered() { ink::TEXT } else { ink::SECONDARY };
    g.text(&painter, RIGHT, HEADER_Y, Align2::RIGHT_CENTER, "Close", "medium", 12.0, color);
    let cross = RIGHT - 50.0;
    g.line(&painter, (cross - 4.0, HEADER_Y - 4.0), (cross + 4.0, HEADER_Y + 4.0), 1.4, color);
    g.line(&painter, (cross - 4.0, HEADER_Y + 4.0), (cross + 4.0, HEADER_Y - 4.0), 1.4, color);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() || ui.ctx().input(|i| i.key_pressed(Key::Escape)) {
        gui.about = false;
    }

    icon(ui, g, gui, dt);
    let cx = ABOUT_SPLIT / 2.0 + LEFT / 2.0;
    g.text(&painter, cx, 300.0, Align2::CENTER_CENTER, "MINILOUD", "semibold", 16.0, ink::TEXT);
    g.text(&painter, cx, 322.0, Align2::CENTER_CENTER, format!("True-peak limiter, version {}", env!("CARGO_PKG_VERSION")), "regular", 11.0, ink::AUX);
    g.text(&painter, cx, 362.0, Align2::CENTER_CENTER, "Made by", "regular", 10.5, ink::AUX);
    g.text(&painter, cx, 381.0, Align2::CENTER_CENTER, "GVASTE", "semibold", 13.0, ink::TEXT);
    link(ui, g, cx - 46.0, 422.0, "GitHub", GITHUB);
    link(ui, g, cx + 46.0, 422.0, "Instagram", INSTAGRAM);
    g.text(&painter, cx, FOOTER_Y, Align2::CENTER_CENTER, "Inter typeface, SIL Open Font License", "regular", 10.0, ink::AUX);

    // Guide: one row per control.
    g.text(&painter, GUIDE_X, 88.0, Align2::LEFT_CENTER, "How it works", "semibold", 12.0, ink::TEXT);
    for (i, (name, text)) in GUIDE.iter().enumerate() {
        let y = GUIDE_TOP + GUIDE_ROW * i as f32;
        g.text(&painter, GUIDE_X, y + 7.0, Align2::LEFT_CENTER, name, "medium", 12.0, ink::TEXT);
        let galley = painter.layout(text.to_string(), g.font("regular", 11.5), ink::SECONDARY, (RIGHT - GUIDE_TEXT_X) * g.k);
        painter.galley(g.p(GUIDE_TEXT_X, y), galley, ink::SECONDARY);
    }
    g.text(&painter, GUIDE_X, FOOTER_Y, Align2::LEFT_CENTER, "Click a value to type it. Ctrl+Z undoes. Drag the corner to resize.", "regular", 10.5, ink::AUX);
}

/// Level above which the plugin counts as playing (input peak, dBFS).
const SOUND_DB: f32 = -50.0;
/// A beat: the input peak jumps this far above its recent average (dB), at most every BEAT_GAP_S.
const BEAT_DB: f32 = 4.0;
const BEAT_GAP_S: f32 = 0.12;
/// The body's spring: how fast it wobbles (Hz) and how quickly the wobble dies (damping ratio).
const SPRING_HZ: f32 = 6.0;
const SPRING_DAMPING: f32 = 0.3;
/// The ear hole, as a fraction of the icon's width and height: the graph narrows onto it like a funnel
/// over FUNNEL_WIDTH (base px), and the reduction line ends there. The line runs LINE_LIFT above the
/// floor, above the input area, and rises LINE_RANGE at full reduction.
const EAR_HOLE: (f32, f32) = (0.6, 0.66);
const FUNNEL_WIDTH: f32 = 70.0;
const LINE_LIFT: f32 = 34.0;
const LINE_RANGE: f32 = 30.0;
/// Frames in the line (about 2 s at 48 fps), how far it reaches right of the mascot (base px), and
/// the reduction that lifts it fully (dB).
const GRAPH_FRAMES: usize = 96;
const GRAPH_WIDTH: f32 = 84.0;
const GRAPH_REDUCTION_DB: f32 = 12.0;

/// Frames without an audio block keep the last peak this long (s) before counting as silence.
const EMPTY_HOLD_S: f32 = 0.2;

impl Mascot {
    fn feed(&mut self, peak_db: f32, dt: f32) {
        if peak_db > -119.0 {
            self.frame_db = peak_db;
            self.empty_s = 0.0;
        } else {
            self.empty_s += dt;
            if self.empty_s > EMPTY_HOLD_S {
                self.frame_db = peak_db;
            }
        }
    }

    fn update(&mut self, input_db: f32, reduction_db: f32, dt: f32) {
        let playing = input_db > SOUND_DB;
        self.active += (f32::from(u8::from(playing)) - self.active) * (dt * 3.0).min(1.0);
        let above = input_db - self.average_db;
        self.average_db += (input_db - self.average_db) * (dt * 2.5).min(1.0);
        self.since_beat += dt;
        if playing && above > BEAT_DB && self.since_beat > BEAT_GAP_S {
            // Stronger beats squash harder.
            let strength = ((above - BEAT_DB) / 6.0).clamp(0.35, 1.0);
            self.speed -= 5.5 * strength;
            self.since_beat = 0.0;
        }
        // Damped spring back to rest, in small steps so it stays stable at any frame rate.
        let omega = std::f32::consts::TAU * SPRING_HZ;
        let steps = 4;
        let h = dt / steps as f32;
        for _ in 0..steps {
            self.speed += (-omega * omega * self.stretch - 2.0 * SPRING_DAMPING * omega * self.speed) * h;
            self.stretch = (self.stretch + self.speed * h).clamp(-0.22, 0.22);
        }
        self.history.push_back(reduction_db);
        while self.history.len() > GRAPH_FRAMES {
            self.history.pop_front();
        }
    }
}

/// The mascot: still when silent; with sound it bounces to the beat on a fixed base.
fn icon(ui: &Ui, g: &Grid, gui: &mut GuiState, dt: f32) {
    gui.mascot.update(gui.mascot.frame_db, gui.reduction.value, dt);
    let faces = gui.icon.get_or_insert_with(|| {
        [ui.ctx().load_texture("icon-neutral", decode_png(ICON_NEUTRAL), SMOOTH), ui.ctx().load_texture("icon", decode_png(ICON), SMOOTH)]
    });
    let m = &gui.mascot;
    let texture = &faces[usize::from(m.active > 0.5)];
    let painter = ui.painter();
    let (cx, cy) = ICON_CENTER;
    let [w, h] = texture.size();
    let rest_width = ICON_HEIGHT * w as f32 / h as f32;
    // Squash and stretch keep about the same area; the bottom edge never moves.
    let height = ICON_HEIGHT * (1.0 + m.stretch);
    let width = rest_width * (1.0 - 0.6 * m.stretch);
    let floor = cy + ICON_HEIGHT * 0.5;
    let rect = g.rect(cx - width * 0.5, floor - height, cx + width * 0.5, floor);

    // Soft shadow under the base; it widens as the body squashes.
    for i in 0..5 {
        let grow = i as f32 / 4.0;
        let radius = g.v((26.0 + 20.0 * grow) * width / rest_width, 2.0 + 2.5 * grow);
        painter.add(Shape::ellipse_filled(g.p(cx, floor + 8.0), radius, Color32::from_white_alpha(2)));
    }

    // The gain reduction as a white line scrolling left into the ear: it narrows onto the hole like a
    // funnel, passes over the mascot and is gone at the hole.
    let smooth = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t) * m.active
    };
    let x1 = cx + rest_width * 0.5 + GRAPH_WIDTH;
    let step = (x1 - cx) / GRAPH_FRAMES as f32;
    let x_of = |i: usize| x1 - step * (m.history.len() - 1 - i) as f32;
    let hole = (cx + (EAR_HOLE.0 - 0.5) * width, floor - height * (1.0 - EAR_HOLE.1));
    // Funnel: near the ear the line narrows onto the hole.
    let funnel = |x: f32, y: f32| {
        let t = ((x - hole.0) / FUNNEL_WIDTH).clamp(0.0, 1.0);
        let t = t * t * (3.0 - 2.0 * t);
        g.p(x, hole.1 + (y - hole.1) * t)
    };
    let line: Vec<(Pos2, f32)> = m.history.iter().enumerate()
        .map(|(i, &reduction)| {
            let x = x_of(i);
            let y = floor - LINE_LIFT - LINE_RANGE * (reduction / GRAPH_REDUCTION_DB).clamp(0.0, 1.0);
            (funnel(x, y), smooth((x - hole.0) / 28.0))
        })
        .collect();
    painter.image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);

    for pair in line.windows(2).filter(|pair| pair[1].1 > 0.0) {
        let color = Color32::from_white_alpha((230.0 * pair[1].1) as u8);
        painter.line_segment([pair[0].0, pair[1].0], g.stroke(2.5, color));
    }
}

/// A small outlined button that opens `url` in the default browser.
fn link(ui: &mut Ui, g: &Grid, x: f32, y: f32, text: &str, url: &str) {
    let painter = ui.painter().clone();
    let font = g.font("medium", 12.0);
    let width = painter.layout_no_wrap(text.to_owned(), font.clone(), ink::TEXT).rect.width();
    let rect = Rect::from_center_size(g.p(x, y), vec2(width, 0.0) + g.v(20.0, 26.0));
    let response = ui.interact(rect, ui.scope_id().with(url), Sense::click());
    let hovered = response.hovered();
    painter.rect_stroke(rect, 4.0 * g.k, g.stroke(1.0, if hovered { ink::CAP_EDGE } else { ink::TICK }), StrokeKind::Inside);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font, if hovered { ink::TEXT } else { ink::SECONDARY });
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        crate::platform::open_url(url);
    }
    response.on_hover_text(url);
}

/// Chevron pointing left (-1) or right (+1).
fn chevron(g: &Grid, painter: &Painter, x: f32, y: f32, dir: f32, color: Color32) {
    g.line(painter, (x - 2.5 * dir, y - 5.0), (x + 2.5 * dir, y), 1.4, color);
    g.line(painter, (x + 2.5 * dir, y), (x - 2.5 * dir, y + 5.0), 1.4, color);
}

const PRESET_CENTER: f32 = 476.0;

/// Preset selector: arrows step through the factory presets; the name opens the full list.
fn presets(ui: &mut Ui, g: &Grid, setter: &Setter, gui: &mut GuiState) {
    let painter = ui.painter().clone();
    let y = HEADER_Y;
    let current = setter.params.preset();
    let values = setter.params.values();
    let user = gui.user_current.as_ref().filter(|(_, v)| same_values(v, &values)).map(|(n, _)| n.clone());
    let name = current.map(|i| PRESETS[i].name.to_owned()).or(user).unwrap_or_else(|| "Custom".to_owned());
    let field = g.rect(PRESET_CENTER - 52.0, y - 13.0, PRESET_CENTER + 52.0, y + 13.0);
    let response = ui.interact(field, ui.scope_id().with("preset-name"), Sense::click());
    let lit = response.hovered() || gui.preset_menu;
    let shown = g.text(&painter, PRESET_CENTER, y, Align2::CENTER_CENTER, &name, "medium", 13.5, if lit || name != "Custom" { ink::TEXT } else { ink::SECONDARY });
    if lit {
        painter.line_segment([pos2(shown.min.x, shown.max.y + 2.0 * g.k), pos2(shown.max.x, shown.max.y + 2.0 * g.k)], g.stroke(1.0, ink::AUX));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.clicked() {
        gui.preset_menu = !gui.preset_menu;
        if gui.preset_menu {
            gui.user_presets = user_presets::list();
            gui.naming = None;
            gui.confirm_delete = None;
        }
    }
    response.on_hover_text(TIP_PRESET);
    for (x, step, id) in [(PRESET_CENTER - 72.0, -1isize, "preset-prev"), (PRESET_CENTER + 72.0, 1, "preset-next")] {
        let response = ui.interact(g.rect(x - 13.0, y - 13.0, x + 13.0, y + 13.0), ui.scope_id().with(id), Sense::click());
        chevron(g, &painter, x, y, step as f32, if response.hovered() { ink::TEXT } else { ink::AUX });
        if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.clicked() {
            let count = PRESETS.len() as isize;
            let next = match current {
                Some(i) => (i as isize + step).rem_euclid(count),
                None => 0,
            } as usize;
            for (id, value) in preset_values(&PRESETS[next]) {
                setter.edit(id, value);
            }
        }
    }
}

/// Power icon at the right end of the header, as in the VirtualDJ skin: green while MINILOUD
/// processes, grey while bypassed. In a host with its own on / off (VirtualDJ) it is that switch.
fn bypass(ui: &mut Ui, g: &Grid, setter: &Setter) {
    let painter = ui.painter().clone();
    let (x, y, r) = (RIGHT - 8.0, HEADER_Y, 7.0);
    let response = ui.interact(g.rect(x - 14.0, y - 14.0, x + 14.0, y + 14.0), ui.scope_id().with("bypass"), Sense::click());
    let host_power = setter.host.power();
    if response.clicked() {
        match host_power {
            Some(_) => setter.host.toggle_power(),
            None => setter.edit(ParamId::Bypass, if setter.params.on(ParamId::Bypass) { 0.0 } else { 1.0 }),
        }
    }
    let bypassed = match host_power {
        Some(on) => on == response.clicked(),
        None => setter.params.on(ParamId::Bypass),
    };
    let hovered = response.hovered();
    let color = match (bypassed, hovered) {
        (false, false) => ink::GREEN,
        (false, true) => ink::GREEN_HOVER,
        (true, false) => ink::AUX,
        (true, true) => ink::TEXT,
    };
    // A ring open at the top (from 40 degrees right of the top, clockwise, to 40 degrees left of
    // it) and a stroke down through the gap.
    let (from, to) = (-50f32.to_radians(), 230f32.to_radians());
    let ring: Vec<Pos2> = (0..=32).map(|k| from + (to - from) * k as f32 / 32.0).map(|a| g.p(x + r * a.cos(), y + r * a.sin())).collect();
    painter.add(Shape::line(ring, g.stroke(1.6, color)));
    g.line(&painter, (x, y - r - 1.5), (x, y - 1.0), 1.6, color);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.on_hover_text(match (host_power.is_some(), bypassed) {
        (true, false) => TIP_POWER_ON,
        (true, true) => TIP_POWER_OFF,
        (false, false) => TIP_BYPASS,
        (false, true) => TIP_BYPASSED,
    });
}

// ------------------------------------------------------------------ loudness (left column)

fn reading(ui: &mut Ui, g: &Grid, params: &Params, meters: &Meters, gui: &GuiState) {
    let painter = ui.painter().clone();
    let short_term = meters.short_term.load();
    g.text(&painter, LEFT, SHORT_TERM_LABEL, Align2::LEFT_CENTER, "Short-term", "regular", 12.5, ink::AUX);
    let big = g.text(&painter, LEFT - 2.0, 118.0, Align2::LEFT_TOP, fmt_lufs(short_term), "regular", 60.0, ink::TEXT);
    g.text(&painter, g.base_x(big.max.x) + 6.0, g.base_y(big.max.y) - 10.0, Align2::LEFT_BOTTOM, "LUFS", "regular", 10.5, ink::AUX);

    // Momentary scale: a thin zoned bar with its held peak.
    let (lo, hi) = (-36.0, 0.0);
    let x_of = |v: f32| LEFT + (COLUMN_END - LEFT) * ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    painter.rect_filled(g.rect(LEFT, MOMENTARY_Y, COLUMN_END, MOMENTARY_Y + 4.0), 0.0, ink::RAIL);
    let zones = [(-18.0, ink::GREEN), (-12.0, ink::YELLOW), (-8.0, ink::ORANGE), (0.0, ink::RED)];
    zoned_fill(&painter, &zones, lo, gui.loudness.value, |a, b| g.rect(x_of(a), MOMENTARY_Y, x_of(b), MOMENTARY_Y + 4.0));
    if gui.loudness.peak > lo {
        let x = x_of(gui.loudness.peak);
        g.line(&painter, (x, MOMENTARY_Y - 4.0), (x, MOMENTARY_Y + 8.0), 1.5, ink::TEXT);
    }
    g.text(&painter, LEFT, MOMENTARY_Y + 18.0, Align2::LEFT_CENTER, "Momentary", "regular", 10.5, ink::AUX);
    g.text(&painter, COLUMN_END, MOMENTARY_Y + 18.0, Align2::RIGHT_CENTER, "\u{2212}36 \u{2192} 0", "regular", 10.5, ink::AUX);

    // Integrated (click resets), peak (true peak, red over the ceiling), PLR.
    let integrated = meters.integrated.load();
    let peak = gui.true_peak.peak;
    let plr = (short_term.is_finite() && short_term > -70.0 && peak > -100.0).then(|| peak - short_term);
    let over = peak > params.plain(ParamId::Output) + 0.05 && !params.on(ParamId::Bypass);
    let rows: [(&str, String, &str, Color32, &str); 3] = [
        ("Integrated", fmt_lufs(integrated), "LUFS", ink::TEXT, "Integrated loudness since the last reset. Click to reset."),
        ("Peak", fmt_peak(peak), if params.on(ParamId::TruePeak) { "dBTP" } else { "dBFS" }, if over { ink::RED } else { ink::TEXT }, "Output true peak, held 1.5 s. Red if it went over the ceiling."),
        ("PLR", plr.map_or("\u{2212}\u{2212}.\u{2212}".to_owned(), |v| fmt_signed(v, 1, false)), "dB", ink::TEXT, "Peak to loudness ratio: output peak minus short-term loudness. Lower means denser."),
    ];
    for (i, (name, value, unit, color, tip)) in rows.into_iter().enumerate() {
        let y = STATS_Y[i];
        g.text(&painter, LEFT, y, Align2::LEFT_CENTER, name, "regular", 12.5, ink::SECONDARY);
        let v = number(g, &painter, COLUMN_END, y, Align2::RIGHT_CENTER, &value, unit, 16.0, color);
        let sense = if i == 0 { Sense::click() } else { Sense::hover() };
        let response = ui.interact(g.rect(LEFT - 4.0, y - 11.0, COLUMN_END + 4.0, y + 11.0), ui.scope_id().with(("stat", i)), sense);
        if i == 0 {
            if response.clicked() {
                meters.reset_loudness.store(true, Ordering::Relaxed);
            }
            if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                painter.line_segment([pos2(v.min.x, v.max.y + g.k), pos2(v.max.x, v.max.y + g.k)], g.stroke(1.0, ink::AUX));
            }
        }
        response.on_hover_text(tip);
    }
}

// ------------------------------------------------------------------ values

/// The value of a parameter and its unit, as shown.
fn value_parts(params: &Params, id: ParamId) -> (String, &'static str) {
    let plain = params.plain(id);
    match id {
        ParamId::Threshold => (fmt_signed(-plain, 1, true), "dB"),
        ParamId::Output => (fmt_signed(plain, 1, false), if params.on(ParamId::TruePeak) { "dBTP" } else { "dB" }),
        ParamId::Release if plain < 10.0 => (format!("{plain:.1}"), "ms"),
        ParamId::Release => (format!("{plain:.0}"), "ms"),
        ParamId::Lookahead if plain < 2.0 => (format!("{plain:.2}"), "ms"),
        ParamId::Lookahead => (format!("{plain:.1}"), "ms"),
        ParamId::MaxReduction if id.def().is_off(params.normalized(id)) => ("Off".to_owned(), ""),
        ParamId::MaxReduction => (format!("{plain:.0}"), "dB"),
        _ => (id.def().text(params.normalized(id)), ""),
    }
}

/// The number a typed entry starts with (no unit).
fn entry_text(params: &Params, id: ParamId) -> String {
    let plain = params.plain(id);
    match id {
        ParamId::Threshold => format!("{:.1}", -plain),
        ParamId::MaxReduction if id.def().is_off(params.normalized(id)) => "off".to_owned(),
        _ => id.def().text(params.normalized(id)),
    }
}

/// Reads a typed value. Drive is typed as the drive ("12" = +12 dB) and the ceiling may be typed
/// without its minus sign; units, a comma decimal and a unicode minus are accepted.
fn parse_entry(id: ParamId, text: &str) -> Option<f32> {
    let def = id.def();
    let cleaned: String = text.trim().replace('\u{2212}', "-").replace(',', ".").to_ascii_lowercase().trim_end_matches("dbtp").trim_end_matches("db").trim_end_matches("ms").trim().to_owned();
    match id {
        ParamId::Threshold => cleaned.trim_start_matches('+').parse::<f32>().ok().map(|drive| def.to_normalized(-drive.abs())),
        ParamId::Output => cleaned.parse::<f32>().ok().map(|db| def.to_normalized(-db.abs())),
        _ => def.parse(&cleaned),
    }
}

/// A value that can be typed: click it, type, Enter applies, Esc or clicking away cancels.
fn value_field(ui: &mut Ui, g: &Grid, setter: &Setter, gui: &mut GuiState, id: ParamId, x: f32, y: f32, anchor: Align2, size: f32) {
    let painter = ui.painter().clone();
    if let Some(entry) = gui.entry.as_mut().filter(|e| e.id == id) {
        let width = 76.0;
        let x0 = match anchor.x() {
            Align::Min => x,
            Align::Center => x - width / 2.0,
            Align::Max => x - width,
        };
        let field = g.rect(x0, y - size * 0.7, x0 + width, y + size * 0.7);
        let edit = TextEdit::singleline(&mut entry.text)
            .font(g.font("medium", size))
            .text_color(ink::TEXT)
            .frame(egui::Frame::NONE)
            .align(Align2([anchor.x(), Align::Min]))
            .char_limit(12)
            .margin(vec2(0.0, 0.0));
        let response = ui.put(field, edit);
        if entry.fresh {
            response.request_focus();
            entry.fresh = false;
        }
        painter.line_segment([pos2(field.min.x, field.max.y), pos2(field.max.x, field.max.y)], g.stroke(1.0, ink::TEXT));
        if response.lost_focus() {
            if ui.input(|i| i.key_pressed(Key::Enter)) {
                if let Some(normalized) = parse_entry(id, &entry.text) {
                    setter.edit(id, normalized);
                }
            }
            gui.entry = None;
        }
        return;
    }
    let (value, unit) = value_parts(setter.params, id);
    let shown = number(g, &painter, x, y, anchor, &value, unit, size, ink::TEXT);
    let response = ui.interact(shown.expand(4.0 * g.k), ui.scope_id().with(("value", id.host_id())), Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
        painter.line_segment([pos2(shown.min.x, shown.max.y + g.k), pos2(shown.max.x, shown.max.y + g.k)], g.stroke(1.0, ink::AUX));
    }
    if response.clicked() {
        gui.entry = Some(Entry { id, text: entry_text(setter.params, id), fresh: true });
    }
    response.on_hover_text(TIP_VALUE);
}

/// The solid grey cap shared by faders and sliders: a light top edge, a short shadow and a
/// centre mark along (`horizontal`) or across the travel.
fn cap(g: &Grid, painter: &Painter, center: Pos2, size: Vec2, mark_horizontal: bool, active: bool) {
    let rect = Rect::from_center_size(center, size * g.k);
    painter.rect_filled(rect.translate(vec2(0.0, 2.0 * g.k)), 3.0 * g.k, Color32::from_black_alpha(150));
    painter.rect_filled(rect, 3.0 * g.k, if active { Color32::from_rgb(0x42, 0x42, 0x42) } else { ink::CAP });
    painter.line_segment([rect.left_top() + vec2(2.0 * g.k, 0.5 * g.k), rect.right_top() + vec2(-2.0 * g.k, 0.5 * g.k)], g.stroke(1.0, ink::CAP_EDGE));
    painter.rect_stroke(rect, 3.0 * g.k, g.stroke(1.0, Color32::from_rgb(0x1E, 0x1E, 0x1E)), StrokeKind::Outside);
    let half = if mark_horizontal { vec2(size.x * 0.28, 0.0) } else { vec2(0.0, size.y * 0.28) } * g.k;
    painter.line_segment([center - half, center + half], g.stroke(1.0, ink::MARK));
}

/// Shared drag / wheel / double-click handling; `delta` maps a drag to a change in normalized value.
fn drag_control(ui: &Ui, setter: &Setter, id: ParamId, response: &Response, drag_to_change: impl Fn(Vec2) -> f32) {
    let fine = ui.input(|i| i.modifiers.shift);
    let scale = if fine { 0.1 } else { 1.0 };
    if response.drag_started() {
        setter.begin(id);
    }
    if response.dragged() {
        setter.set(id, setter.params.normalized(id) + drag_to_change(response.drag_delta()) * scale);
    }
    if response.drag_stopped() {
        setter.end(id);
    }
    if response.double_clicked() {
        setter.edit(id, id.def().default_normalized());
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            setter.begin(id);
            setter.set(id, setter.params.normalized(id) + scroll / 400.0 * scale);
            setter.end(id);
        }
    }
}

// ------------------------------------------------------------------ main faders (centre)

/// A vertical fader with its name above and its value below. Drive runs upward as the threshold
/// falls, so its normalized value is inverted.
fn main_fader(ui: &mut Ui, g: &Grid, setter: &Setter, gui: &mut GuiState, id: ParamId, name: &str, cx: f32, tip: &str) {
    let invert = id == ParamId::Threshold;
    let travel = TRACK_BOTTOM - TRACK_TOP;
    let response = ui.interact(g.rect(cx - 26.0, TRACK_TOP - 10.0, cx + 26.0, TRACK_BOTTOM + 10.0), ui.scope_id().with(name), Sense::click_and_drag());
    let sign = if invert { 1.0 } else { -1.0 };
    drag_control(ui, setter, id, &response, |d| sign * d.y / (travel * g.k));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
    }

    let painter = ui.painter().clone();
    let active = response.hovered() || response.dragged();
    g.text(&painter, cx, FADER_LABEL, Align2::CENTER_CENTER, name, "medium", 13.0, ink::TEXT);
    let n = setter.params.normalized(id);
    let position = if invert { 1.0 - n } else { n };
    let y = TRACK_BOTTOM - travel * position;
    for k in 0..5 {
        let ty = TRACK_BOTTOM - travel * k as f32 / 4.0;
        g.line(&painter, (cx - 13.0, ty), (cx - 8.0, ty), 1.0, ink::TICK);
        g.line(&painter, (cx + 8.0, ty), (cx + 13.0, ty), 1.0, ink::TICK);
    }
    painter.rect_filled(g.rect(cx - 1.5, TRACK_TOP, cx + 1.5, TRACK_BOTTOM), 1.5 * g.k, ink::RAIL);
    painter.rect_filled(g.rect(cx - 1.5, y, cx + 1.5, TRACK_BOTTOM), 1.5 * g.k, ink::RAIL_FILL);
    cap(g, &painter, g.p(cx, y), vec2(34.0, 14.0), true, active);
    if !response.dragged() {
        response.on_hover_text(tip);
    }
    value_field(ui, g, setter, gui, id, cx, FADER_VALUE, Align2::CENTER_CENTER, 17.0);
}

/// Under the drive value: how much the guard is taking off, while it acts.
fn guard_note(g: &Grid, painter: &Painter, meters: &Meters) {
    let guard = meters.guard_db.load();
    if guard > 0.05 {
        g.text(painter, DRIVE_X, FADER_VALUE + 22.0, Align2::CENTER_CENTER, format!("Guard \u{2212}{guard:.1} dB"), "regular", 10.5, ink::SECONDARY);
    }
}

// ------------------------------------------------------------------ secondary sliders

/// A horizontal slider: name and value above, the rail below. Clicking the rail jumps there.
fn slider(ui: &mut Ui, g: &Grid, setter: &Setter, gui: &mut GuiState, id: ParamId, name: &str, (x0, x1): (f32, f32), tip: &str) {
    let painter = ui.painter().clone();
    g.text(&painter, x0, SECONDARY_LABEL, Align2::LEFT_CENTER, name, "regular", 12.5, ink::SECONDARY);
    value_field(ui, g, setter, gui, id, x1, SECONDARY_LABEL - 1.0, Align2::RIGHT_CENTER, 18.0);

    let (r0, r1) = (x0 + 6.0, x1 - 5.0);
    let width = r1 - r0;
    let response = ui.interact(g.rect(r0 - 8.0, SLIDER_Y - 11.0, r1 + 8.0, SLIDER_Y + 11.0), ui.scope_id().with(("slider", name)), Sense::click_and_drag());
    drag_control(ui, setter, id, &response, |d| d.x / (width * g.k));
    if response.clicked() && !response.double_clicked() {
        if let Some(p) = response.interact_pointer_pos() {
            setter.edit(id, ((g.base_x(p.x) - r0) / width).clamp(0.0, 1.0));
        }
    }
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    let x = r0 + width * setter.params.normalized(id);
    painter.rect_filled(g.rect(r0, SLIDER_Y - 1.5, r1, SLIDER_Y + 1.5), 1.5 * g.k, ink::RAIL);
    painter.rect_filled(g.rect(r0, SLIDER_Y - 1.5, x, SLIDER_Y + 1.5), 1.5 * g.k, ink::RAIL_FILL);
    cap(g, &painter, g.p(x, SLIDER_Y), vec2(22.0, 16.0), false, response.hovered() || response.dragged());
    if !response.dragged() {
        response.on_hover_text(tip);
    }
}

// ------------------------------------------------------------------ meters and trace (right column)

/// Level-meter scale: (dBFS, width fraction) breakpoints. A maximizer works in the last 12 dB, so
/// they get 40 % of the bar; below -24 dB only presence matters.


fn meter_x(db: f32) -> f32 {
    METER_X0 + (METER_X1 - METER_X0) * meter_fraction(db)
}

/// A thin horizontal bar with a flat zoned fill and a held-peak tick.
fn meter(g: &Grid, painter: &Painter, y: f32, bar: &Bar, zones: &[(f32, Color32)]) {
    let lo = METER_SCALE[0].0;
    painter.rect_filled(g.rect(METER_X0, y, METER_X1, y + 4.0), 0.0, ink::RAIL);
    zoned_fill(painter, zones, lo, bar.value, |a, b| g.rect(meter_x(a), y, meter_x(b), y + 4.0));
    if bar.peak > lo + 0.05 {
        g.line(painter, (meter_x(bar.peak), y - 1.0), (meter_x(bar.peak), y + 5.0), 1.5, ink::TEXT);
    }
}

fn level_meters(g: &Grid, painter: &Painter, gui: &GuiState, ceiling: f32) {
    let level = [(-12.0, ink::GREEN), (-6.0, ink::YELLOW), (-1.0, ink::ORANGE), (0.0, ink::RED)];
    let output = [(-12.0, ink::GREEN), (-6.0, ink::YELLOW), (ceiling.min(-0.1), ink::ORANGE), (0.0, ink::RED)];
    for (y, name, pair, zones) in [(IN_Y, "IN", &gui.input, &level[..]), (OUT_Y, "OUT", &gui.output, &output[..])] {
        g.text(painter, MONITOR_X, y + 4.5, Align2::LEFT_CENTER, name, "regular", 11.5, ink::SECONDARY);
        meter(g, painter, y, &pair[0], zones);
        meter(g, painter, y + 8.0, &pair[1], zones);
        g.text(painter, RIGHT, y + 5.0, Align2::RIGHT_CENTER, fmt_peak(pair[0].peak.max(pair[1].peak)), "medium", 13.5, ink::TEXT);
    }
    // The ceiling on the output bars.
    let cx = meter_x(ceiling);
    g.line(painter, (cx, OUT_Y - 3.0), (cx, OUT_Y + 15.0), 1.5, ink::TEXT);
    g.text(painter, MONITOR_X, SCALE_Y, Align2::LEFT_CENTER, "dBFS", "regular", 10.0, ink::AUX);
    for db in [-24.0f32, -12.0, -6.0, 0.0] {
        let x = meter_x(db);
        g.line(painter, (x, SCALE_Y - 9.0), (x, SCALE_Y - 6.0), 1.0, ink::AUX);
        g.text(painter, x, SCALE_Y, Align2::CENTER_CENTER, if db == 0.0 { "0".to_owned() } else { fmt_signed(db, 0, false) }, "regular", 10.0, ink::AUX);
    }
}

/// Gain reduction over the last 6 s, hanging from the 0 dB line.
fn trace(g: &Grid, painter: &Painter, gui: &GuiState) {
    let (x0, x1) = (MONITOR_X, TRACE_RIGHT);
    let (top, bottom) = (TRACE_TOP, TRACE_BOTTOM);
    g.text(painter, MONITOR_X, GR_LABEL, Align2::LEFT_CENTER, "Gain reduction", "regular", 12.5, ink::SECONDARY);
    number(g, painter, RIGHT, GR_LABEL - 2.0, Align2::RIGHT_CENTER, &fmt_signed(gui.reduction.peak, 1, false), "dB", 22.0, ink::TEXT);

    let deepest = gui.trace.iter().fold(0.0f32, |m, v| m.max(*v));
    let range = TRACE_RANGES_DB.into_iter().find(|r| deepest <= *r).unwrap_or(TRACE_RANGES_DB[3]);
    let y_of = |db: f32| top + (bottom - top) * (db / range).clamp(0.0, 1.0);
    painter.rect_filled(g.rect(x0, top, x1, bottom), 0.0, Color32::from_rgb(0x0C, 0x0C, 0x0C));
    // Dotted grid at 0, half and full range.
    for (db, label) in [(0.0, "0".to_owned()), (range / 2.0, format!("{:.0}", range / 2.0)), (range, format!("{range:.0}"))] {
        let y = y_of(db);
        let mut x = x0;
        while x < x1 {
            g.line(painter, (x, y), ((x + 2.0).min(x1), y), 1.0, Color32::from_rgb(0x2A, 0x2A, 0x2A));
            x += 5.0;
        }
        g.text(painter, RIGHT - 4.0, y, Align2::CENTER_CENTER, label, "regular", 10.0, ink::AUX);
    }
    g.text(painter, x0, bottom + 16.0, Align2::LEFT_CENTER, "\u{2212}6 s", "regular", 10.0, ink::AUX);
    g.text(painter, x1, bottom + 16.0, Align2::RIGHT_CENTER, "now", "regular", 10.0, ink::AUX);

    // The trace: a clear line with a barely visible fill that follows it, and a dot at "now".
    let n = gui.trace.len();
    let points: Vec<Pos2> = gui.trace.iter().enumerate().map(|(i, &db)| g.p(x0 + (x1 - x0) * i as f32 / (n - 1) as f32, y_of(db))).collect();
    let mut mesh = Mesh::default();
    for (i, p) in points.iter().enumerate() {
        mesh.colored_vertex(pos2(p.x, g.p(0.0, top).y), Color32::from_white_alpha(0));
        mesh.colored_vertex(*p, Color32::from_white_alpha(5));
        if i > 0 {
            let k = (i as u32) * 2;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k + 1, k);
        }
    }
    painter.add(Shape::mesh(mesh));
    let end = *points.last().expect("history is never empty");
    painter.add(Shape::line(points, g.stroke(1.3, Color32::from_rgb(0xD8, 0xD8, 0xD8))));
    painter.circle_filled(end, 2.5 * g.k, ink::TEXT);
}

// ------------------------------------------------------------------ footer

/// A checkbox: a rounded square, filled with a check mark when on, and its name.
fn checkbox(ui: &mut Ui, g: &Grid, on: bool, x: f32, name: &str, tip: &str) -> bool {
    let painter = ui.painter().clone();
    let y = FOOTER_Y;
    let label = painter.layout_no_wrap(name.to_owned(), g.font("regular", 13.0), ink::TEXT);
    let width = 14.0 + 8.0 + label.size().x / g.k;
    let response = ui.interact(g.rect(x - 3.0, y - 11.0, x + width + 3.0, y + 11.0), ui.scope_id().with(("check", name)), Sense::click());
    let clicked = response.clicked();
    let on = on != clicked;
    let square = g.rect(x, y - 7.0, x + 14.0, y + 7.0);
    if on {
        painter.rect_filled(square, 3.0 * g.k, Color32::from_rgb(0xCC, 0xCC, 0xCC));
        let tick = [g.p(x + 3.5, y + 0.2), g.p(x + 6.2, y + 3.0), g.p(x + 10.8, y - 3.2)];
        painter.add(Shape::line(tick.to_vec(), g.stroke(1.6, Color32::from_rgb(0x16, 0x16, 0x16))));
    } else {
        painter.rect_stroke(square, 3.0 * g.k, g.stroke(1.2, if response.hovered() { ink::SECONDARY } else { ink::AUX }), StrokeKind::Inside);
    }
    let color = if on || response.hovered() { ink::TEXT } else { ink::SECONDARY };
    painter.galley(g.p(x + 22.0, y) - vec2(0.0, label.size().y / 2.0), label, color);
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response.on_hover_text(tip);
    clicked
}

fn footer(ui: &mut Ui, g: &Grid, setter: &Setter, shared: &Shared) {
    for (x, id, name, tip) in [(SWITCHES_X[0], ParamId::TruePeak, "True Peak", TIP_TRUE_PEAK), (SWITCHES_X[1], ParamId::Adaptive, "Adaptive", TIP_ADAPTIVE)] {
        if checkbox(ui, g, setter.params.on(id), x, name, tip) {
            setter.edit(id, if setter.params.on(id) { 0.0 } else { 1.0 });
        }
    }
    // Listen (delta) and Match (level matching) are monitoring: not saved, not automated.
    for (x, flag, name, tip) in [(SWITCHES_X[2], &shared.delta, "Listen", TIP_LISTEN), (SWITCHES_X[3], &shared.level_match, "Match", TIP_MATCH)] {
        let on = flag.load(Ordering::Relaxed);
        if checkbox(ui, g, on, x, name, tip) {
            flag.store(!on, Ordering::Relaxed);
        }
    }
    let painter = ui.painter().clone();
    let latency = shared.meters.latency_ms.load();
    let value = g.text(&painter, RIGHT, FOOTER_Y, Align2::RIGHT_CENTER, format!("{latency:.2} ms"), "regular", 12.5, ink::SECONDARY);
    g.text(&painter, g.base_x(value.min.x) - 8.0, FOOTER_Y, Align2::RIGHT_CENTER, "Latency", "regular", 12.5, ink::AUX);
}

// ------------------------------------------------------------------ preset list

const MENU_X0: f32 = PRESET_CENTER - 92.0;
const MENU_X1: f32 = PRESET_CENTER + 92.0;
const MENU_TOP: f32 = 53.0;
const MENU_ROW: f32 = 24.0;
const MENU_GAP: f32 = 9.0;

/// The preset list under the preset name: factory presets, then user presets, then "Save as".
/// Clicking a name applies it; clicking elsewhere or Esc closes.
fn preset_menu(ctx: &egui::Context, g: &Grid, setter: &Setter, gui: &mut GuiState) {
    let (x0, x1, top, row) = (MENU_X0, MENU_X1, MENU_TOP, MENU_ROW);
    let users: Vec<String> = gui.user_presets.iter().take(user_presets::MAX_SHOWN).cloned().collect();
    let gap = if users.is_empty() { 0.0 } else { MENU_GAP };
    let rows = PRESETS.len() + users.len() + 1;
    let height = row * rows as f32 + gap + 8.0;
    let current = setter.params.preset();
    let values = setter.params.values();
    let mut close = false;
    let area = Area::new(Id::unique("preset-menu")).order(Order::Foreground).fixed_pos(g.p(x0, top)).show(ctx, |ui| {
        ui.set_min_size(g.v(x1 - x0, height));
        let painter = ui.painter().clone();
        let frame = g.rect(x0, top, x1, top + height);
        painter.rect_filled(frame.translate(vec2(0.0, 3.0 * g.k)), 5.0 * g.k, Color32::from_black_alpha(160));
        painter.rect_filled(frame, 5.0 * g.k, Color32::from_rgb(0x12, 0x12, 0x12));
        painter.rect_stroke(frame, 5.0 * g.k, g.stroke(1.0, Color32::from_rgb(0x2C, 0x2C, 0x2C)), StrokeKind::Inside);
        let item = |ui: &mut Ui, key: (&str, usize), text: &str, selected: bool, y: f32| -> (Response, Rect) {
            let rect = g.rect(x0 + 4.0, y, x1 - 4.0, y + row);
            let response = ui.interact(rect, ui.scope_id().with(key), Sense::click());
            if response.hovered() {
                painter.rect_filled(rect, 3.0 * g.k, Color32::from_rgb(0x20, 0x20, 0x20));
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let color = if selected || response.hovered() { ink::TEXT } else { ink::SECONDARY };
            g.text(&painter, x0 + 26.0, y + row / 2.0, Align2::LEFT_CENTER, text, if selected { "medium" } else { "regular" }, 13.0, color);
            if selected {
                let tick = [g.p(x0 + 11.0, y + row / 2.0), g.p(x0 + 13.5, y + row / 2.0 + 2.5), g.p(x0 + 18.0, y + row / 2.0 - 3.0)];
                painter.add(Shape::line(tick.to_vec(), g.stroke(1.4, ink::TEXT)));
            }
            (response, rect)
        };
        let row_y = |i: usize, after_gap: bool| top + 4.0 + row * i as f32 + if after_gap { gap } else { 0.0 };
        for (i, preset) in PRESETS.iter().enumerate() {
            if item(ui, ("factory", i), preset.name, current == Some(i), row_y(i, false)).0.clicked() {
                for (id, value) in preset_values(preset) {
                    setter.edit(id, value);
                }
                close = true;
            }
        }
        if !users.is_empty() {
            let line_y = row_y(PRESETS.len(), false) + gap / 2.0;
            g.line(&painter, (x0 + 10.0, line_y), (x1 - 10.0, line_y), 1.0, ink::SEPARATOR);
        }
        for (i, name) in users.iter().enumerate() {
            let selected = gui.user_current.as_ref().is_some_and(|(n, v)| n == name && same_values(v, &values));
            let (response, rect) = item(ui, ("user", i), name, selected, row_y(PRESETS.len() + i, true));
            // Delete: "x" on hover; the first click asks, the second deletes.
            let confirming = gui.confirm_delete.as_deref() == Some(name.as_str());
            let width = if confirming { 52.0 } else { 18.0 };
            let del = Rect::from_min_max(pos2(rect.max.x - (width + 4.0) * g.k, rect.min.y), pos2(rect.max.x - 4.0 * g.k, rect.max.y));
            let del_response = ui.interact(del, ui.scope_id().with(("delete", i)), Sense::click());
            if response.hovered() || del_response.hovered() || confirming {
                if confirming {
                    g.text(&painter, g.base_x(del.max.x), g.base_y(rect.center().y), Align2::RIGHT_CENTER, "Delete?", "medium", 11.5, ink::RED);
                } else {
                    let c = if del_response.hovered() { ink::TEXT } else { ink::AUX };
                    let (cx, cy) = (g.base_x(del.center().x), g.base_y(del.center().y));
                    g.line(&painter, (cx - 3.5, cy - 3.5), (cx + 3.5, cy + 3.5), 1.3, c);
                    g.line(&painter, (cx - 3.5, cy + 3.5), (cx + 3.5, cy - 3.5), 1.3, c);
                }
            }
            if del_response.clicked() {
                if confirming {
                    let _ = user_presets::delete(name);
                    gui.user_presets = user_presets::list();
                    gui.confirm_delete = None;
                } else {
                    gui.confirm_delete = Some(name.clone());
                }
            } else if response.clicked() {
                if let Some(text) = user_presets::load(name) {
                    restore(setter, &Params::values_from_text(&text));
                    gui.user_current = Some((name.clone(), setter.params.values()));
                }
                close = true;
            }
        }
        // Save the current settings under a new name.
        let y = row_y(PRESETS.len() + users.len(), !users.is_empty());
        match gui.naming.as_mut() {
            Some((text, fresh)) => {
                let rect = g.rect(x0 + 26.0, y + 3.0, x1 - 12.0, y + row - 3.0);
                let field = TextEdit::singleline(text).font(g.font("regular", 13.0)).text_color(ink::TEXT).frame(egui::Frame::NONE).char_limit(32).hint_text("Name, then Enter");
                let response = ui.put(rect, field);
                painter.line_segment([pos2(rect.min.x, rect.max.y), pos2(rect.max.x, rect.max.y)], g.stroke(1.0, ink::AUX));
                if *fresh {
                    response.request_focus();
                    *fresh = false;
                }
                if response.lost_focus() {
                    let name = user_presets::clean_name(text);
                    if ui.input(|i| i.key_pressed(Key::Enter)) && !name.is_empty() && user_presets::save(&name, &setter.params.save((0, 0))).is_ok() {
                        gui.user_presets = user_presets::list();
                        gui.user_current = Some((name, setter.params.values()));
                    }
                    gui.naming = None;
                }
            }
            None => {
                if item(ui, ("save", 0), "Save as\u{2026}", false, y).0.clicked() {
                    gui.naming = Some((String::new(), true));
                }
            }
        }
    });
    // A click outside the list (the name itself toggles it) closes it; Esc cancels naming first.
    let clicked_outside = ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p)));
    let on_name = ctx.input(|i| i.pointer.interact_pos().is_some_and(|p| g.rect(PRESET_CENTER - 52.0, HEADER_Y - 13.0, PRESET_CENTER + 52.0, HEADER_Y + 13.0).contains(p)));
    let escape = ctx.input(|i| i.key_pressed(Key::Escape));
    if close || (clicked_outside && !on_name) || (escape && gui.naming.is_none()) {
        gui.preset_menu = false;
        gui.naming = None;
        gui.confirm_delete = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoHost;

    impl EditorHost for NoHost {
        fn begin_edit(&self, _id: ParamId) {}
        fn perform_edit(&self, _id: ParamId, _normalized: f32) {}
        fn end_edit(&self, _id: ParamId) {}
        fn request_resize(&self, _width: u32, _height: u32) -> bool {
            false
        }
    }

    /// Runs editor frames headless; each step is one frame's input events.
    fn run(steps: Vec<Vec<egui::Event>>) -> (Shared, GuiState) {
        let ctx = egui::Context::default();
        setup(&ctx);
        let shared = Shared::default();
        let mut gui = GuiState::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(WIDTH as f32, HEIGHT as f32));
        for events in steps {
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            // These interaction tests have no GPU consuming texture uploads.
            ctx.run_ui(input, |ui| {
                frame(ui, &mut gui, &shared, &NoHost);
            }).textures_delta.clear();
        }
        (shared, gui)
    }

    /// Frames that move to `at`, press and release there.
    fn click(at: Pos2) -> Vec<Vec<egui::Event>> {
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        vec![vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![]]
    }

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn typed(text: &str) -> Vec<Vec<egui::Event>> {
        vec![(0..8).map(|_| key(Key::Backspace, Modifiers::NONE)).collect(), vec![egui::Event::Text(text.into())], vec![key(Key::Enter, Modifiers::NONE)], vec![]]
    }

    const DRIVE_VALUE: Pos2 = pos2(DRIVE_X, FADER_VALUE);

    #[test]
    fn logo_opens_about_and_escape_closes_it() {
        let logo = pos2(LEFT + 40.0, HEADER_Y);
        let (_, gui) = run(click(logo));
        assert!(gui.about);
        let (_, gui) = run([click(logo), vec![vec![key(Key::Escape, Modifiers::NONE)], vec![]]].concat());
        assert!(!gui.about);
    }
    const PRESET_NAME: Pos2 = pos2(PRESET_CENTER, HEADER_Y);

    fn menu_row(i: usize, gap: f32) -> Pos2 {
        pos2((MENU_X0 + MENU_X1) / 2.0, MENU_TOP + 4.0 + MENU_ROW * i as f32 + gap + MENU_ROW / 2.0)
    }

    #[test]
    fn typing_a_value_sets_it() {
        let (shared, gui) = run([click(DRIVE_VALUE), typed("18")].concat());
        assert!(gui.entry.is_none(), "the field closes on Enter");
        assert!((shared.params.plain(ParamId::Threshold) + 18.0).abs() < 0.01, "drive {}", -shared.params.plain(ParamId::Threshold));
        // A secondary value (release, right-aligned above its slider), with a comma decimal.
        let release = pos2(SECONDARY[0].1 - 20.0, SECONDARY_LABEL - 1.0);
        let (shared, _) = run([click(release), typed("120,5")].concat());
        assert!((shared.params.plain(ParamId::Release) - 120.5).abs() < 0.05, "release {}", shared.params.plain(ParamId::Release));
    }

    #[test]
    fn undo_restores_the_value_before_an_edit() {
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        let ctrl_shift = Modifiers { shift: true, ..ctrl };
        let (shared, _) = run([click(DRIVE_VALUE), typed("9"), vec![vec![key(Key::Z, ctrl)], vec![]]].concat());
        assert_eq!(shared.params.plain(ParamId::Threshold), 0.0, "undo returns to the default drive");
        let (shared, _) = run([click(DRIVE_VALUE), typed("9"), vec![vec![key(Key::Z, ctrl)], vec![], vec![key(Key::Z, ctrl_shift)], vec![]]].concat());
        assert!((shared.params.plain(ParamId::Threshold) + 9.0).abs() < 0.01, "redo applies +9 dB again");
    }

    #[test]
    fn preset_list_opens_and_applies_a_preset() {
        let loud = PRESETS.iter().position(|p| p.name == "Loud").unwrap();
        let (shared, gui) = run([click(PRESET_NAME), click(menu_row(loud, 0.0))].concat());
        assert_eq!(shared.params.preset(), Some(loud));
        assert!(!gui.preset_menu, "the list closes after a choice");
    }

    #[test]
    fn user_preset_saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("miniloud-test-{}", std::process::id()));
        std::env::set_var("APPDATA", &dir);
        // Set +7 dB, save as "Mine"; then +2 dB; then load "Mine" (first user row, after the gap).
        let steps = [click(DRIVE_VALUE), typed("7"), click(PRESET_NAME), click(menu_row(PRESETS.len(), 0.0)), typed("Mine"), click(DRIVE_VALUE), typed("2"), click(PRESET_NAME), click(menu_row(PRESETS.len(), MENU_GAP))].concat();
        let (shared, gui) = run(steps);
        assert!(dir.join("MiniLoud").join("Presets").join("Mine.txt").exists(), "preset file written");
        assert!((shared.params.plain(ParamId::Threshold) + 7.0).abs() < 0.01, "loading restores +7 dB");
        assert_eq!(gui.user_current.map(|(n, _)| n), Some("Mine".to_owned()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn footer_switches_and_bypass_toggle() {
        let (shared, _) = run([click(pos2(SWITCHES_X[0] + 7.0, FOOTER_Y)), click(pos2(SWITCHES_X[2] + 7.0, FOOTER_Y)), click(pos2(RIGHT - 20.0, HEADER_Y))].concat());
        assert!(!shared.params.on(ParamId::TruePeak), "True Peak switched off");
        assert!(shared.delta.load(Ordering::Relaxed), "Listen switched on");
        assert!(shared.params.on(ParamId::Bypass), "Bypass switched on");
    }

    #[test]
    fn typed_values_mean_what_the_labels_say() {
        let drive = parse_entry(ParamId::Threshold, "12").map(|n| ParamId::Threshold.def().to_plain(n));
        assert_eq!(drive.map(f32::round), Some(-12.0));
        let ceiling = parse_entry(ParamId::Output, "0.5 dBTP").map(|n| ParamId::Output.def().to_plain(n));
        assert!((ceiling.unwrap() + 0.5).abs() < 1e-3);
        assert!(ParamId::MaxReduction.def().is_off(parse_entry(ParamId::MaxReduction, "off").unwrap()));
        assert_eq!(parse_entry(ParamId::Release, "250 ms").map(|n| ParamId::Release.def().to_plain(n).round()), Some(250.0));
        assert_eq!(parse_entry(ParamId::Release, "abc"), None);
    }
}
