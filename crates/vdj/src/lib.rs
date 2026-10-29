//! MiniLoud as a native VirtualDJ sound effect (VirtualDJ Plugin SDK v8, DSP plugin).
//!
//! VirtualDJ loads the DLL, calls `DllGetClassObject` and then drives a C++ object through its
//! vtable. This file builds that object in Rust: the layout and the vtable order follow the SDK's
//! `IVdjPlugin8` / `IVdjPluginDsp8` classes as MSVC lays them out (checked against installed plugins:
//! 7 base entries including the deleting destructor, 10 for a DSP plugin).
//!
//! The limiter, meters and editor are the same as in the VST3 / CLAP plugin (`miniloud-core`, `miniloud-ui`). The
//! shared parameters are the single source of truth: VirtualDJ's sliders are copied into them on
//! every change, and the editor writes its edits back into the sliders.
//!
//! VirtualDJ shows a small skin (`VDJINTERFACE_SKIN`: `skin/miniloud-skin.xml` over
//! `skin/miniloud-skin.png`) that can be docked in its effect panel. Its "Full view" button opens the
//! full editor in the plugin's own window.
//!
//! VirtualDJ has no latency compensation for effects; MiniLoud delays its output by its look-ahead
//! (about 1.3 ms), which is harmless on the master output.

mod window;

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use miniloud_core::engine::meter_fraction;
use miniloud_ui::editor::EditorHost;
use miniloud_core::engine::{LoudnessWorker, Processor, Shared};
use miniloud_core::params::{preset_values, ParamId, PRESETS};
use winapi::shared::windef::HWND;

use window::Window;

type HResult = i32;
const S_OK: HResult = 0;
const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
const CLASS_E_CLASSNOTAVAILABLE: HResult = 0x8004_0111_u32 as i32;

const VDJPARAM_BUTTON: i32 = 0;
const VDJPARAM_SLIDER: i32 = 1;
const VDJPARAM_SWITCH: i32 = 2;
/// A limiter belongs at the end of the effect chain.
const VDJFLAG_PROCESSLAST: u32 = 0x8;

/// How fast the skin's meter falls after a peak (same as the editor's meters).
const METER_FALL_DB_PER_S: f32 = 20.0;

/// Frames processed per deinterleave pass (fixed scratch, no allocation while processing).
const BLOCK: usize = 512;

#[repr(C)]
#[derive(PartialEq, Eq)]
pub struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_VDJ_PLUGIN8: Guid = Guid { data1: 0xED8A_8D87, data2: 0xF4F9, data3: 0x4DCD, data4: [0xBD, 0x24, 0x29, 0x14, 0x12, 0xE9, 0x3B, 0x60] };
const IID_VDJ_PLUGIN_DSP8: Guid = Guid { data1: 0x7CFC_F3F5, data2: 0x6FB9, data3: 0x434C, data4: [0xB6, 0x03, 0xD7, 0x3A, 0x88, 0xF6, 0x72, 0x26] };

#[repr(C)]
struct PluginInfo {
    name: *const c_char,
    author: *const c_char,
    description: *const c_char,
    version: *const c_char,
    bitmap: *mut c_void,
    flags: u32,
}

/// `IVdjCallbacks8`: how the plugin talks to VirtualDJ.
#[repr(C)]
struct Callbacks {
    vtbl: *const CallbacksVtbl,
}

#[repr(C)]
struct CallbacksVtbl {
    send_command: unsafe extern "system" fn(*mut Callbacks, *const c_char) -> HResult,
    get_info: unsafe extern "system" fn(*mut Callbacks, *const c_char, *mut f64) -> HResult,
    get_string_info: unsafe extern "system" fn(*mut Callbacks, *const c_char, *mut c_void, i32) -> HResult,
    declare_parameter: unsafe extern "system" fn(*mut Callbacks, *mut c_void, i32, i32, *const c_char, *const c_char, f32) -> HResult,
    get_song_buffer: unsafe extern "system" fn(*mut Callbacks, i32, i32, *mut *mut i16) -> HResult,
}

/// `IVdjPluginDsp8` virtual functions, in declaration order.
#[repr(C)]
struct Vtbl {
    on_load: unsafe extern "system" fn(*mut Plugin) -> HResult,
    on_get_plugin_info: unsafe extern "system" fn(*mut Plugin, *mut PluginInfo) -> HResult,
    release: unsafe extern "system" fn(*mut Plugin) -> u32,
    /// MSVC's scalar deleting destructor for `virtual ~IVdjPlugin8()`.
    destructor: unsafe extern "system" fn(*mut Plugin, u32) -> *mut Plugin,
    on_parameter: unsafe extern "system" fn(*mut Plugin, i32) -> HResult,
    on_get_parameter_string: unsafe extern "system" fn(*mut Plugin, i32, *mut c_char, i32) -> HResult,
    on_get_user_interface: unsafe extern "system" fn(*mut Plugin, *mut c_void) -> HResult,
    on_start: unsafe extern "system" fn(*mut Plugin) -> HResult,
    on_stop: unsafe extern "system" fn(*mut Plugin) -> HResult,
    on_process_samples: unsafe extern "system" fn(*mut Plugin, *mut f32, i32) -> HResult,
}

static VTBL: Vtbl = Vtbl {
    on_load,
    on_get_plugin_info,
    release,
    destructor,
    on_parameter,
    on_get_parameter_string,
    on_get_user_interface,
    on_start,
    on_stop,
    on_process_samples,
};


const VDJINTERFACE_SKIN: u32 = 1;
/// The docked skin: its layout (NUL-terminated, as VirtualDJ reads a C string) and its image.
const SKIN_XML: &str = concat!(include_str!("../skin/miniloud-skin.xml"), "\0");
const SKIN_PNG: &[u8] = include_bytes!("../skin/miniloud-skin.png");

/// `TVdjPluginInterface8`.
#[repr(C)]
struct UserInterface {
    kind: u32,
    xml: *const c_char,
    image: *mut c_void,
    image_size: i32,
    hwnd: *mut c_void,
}

/// VirtualDJ's view of the parameters: it keeps pointers to these fields, writes them from its
/// own thread and saves them. They are copied into the shared parameters on every change.
#[repr(C)]
struct Fields {
    /// Sliders are 0..1.
    drive: f32,
    ceiling: f32,
    release: f32,
    /// Switches are 0 or 1.
    true_peak: i32,
    adaptive: i32,
    /// Slider over the factory presets (0 = first).
    preset: f32,
    /// Reduction guard limit; the top of the slider is Off.
    max_reduction: f32,
    lookahead: f32,
    /// Button: 1 while pressed. Opens the full editor window.
    full_view: i32,
    /// Output level for the skin's meter (0..1 on the editor's meter scale); written by the plugin.
    level: f32,
    /// Buttons: 1 while pressed. Step to the previous / next factory preset (wrapping around).
    previous_preset: i32,
    next_preset: i32,
}

/// VirtualDJ parameter ids, in the order they were added (saved values follow these ids).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Param {
    Drive,
    Ceiling,
    Release,
    TruePeak,
    Adaptive,
    Preset,
    MaxReduction,
    Lookahead,
    FullView,
    Level,
    PreviousPreset,
    NextPreset,
}

impl Param {
    const ALL: [Param; 12] = [
        Param::Drive,
        Param::Ceiling,
        Param::Release,
        Param::TruePeak,
        Param::Adaptive,
        Param::Preset,
        Param::MaxReduction,
        Param::Lookahead,
        Param::FullView,
        Param::Level,
        Param::PreviousPreset,
        Param::NextPreset,
    ];

    fn from_id(id: i32) -> Option<Param> {
        Self::ALL.get(usize::try_from(id).ok()?).copied()
    }

    /// The shared parameter this slider mirrors (the preset slider mirrors none).
    fn target(self) -> Option<ParamId> {
        match self {
            Param::Drive => Some(ParamId::Threshold),
            Param::Ceiling => Some(ParamId::Output),
            Param::Release => Some(ParamId::Release),
            Param::TruePeak => Some(ParamId::TruePeak),
            Param::Adaptive => Some(ParamId::Adaptive),
            Param::MaxReduction => Some(ParamId::MaxReduction),
            Param::Lookahead => Some(ParamId::Lookahead),
            Param::Preset | Param::FullView | Param::Level | Param::PreviousPreset | Param::NextPreset => None,
        }
    }

    fn of(id: ParamId) -> Option<Param> {
        Self::ALL.into_iter().find(|p| p.target() == Some(id))
    }
}

fn preset_index(s: f32) -> usize {
    ((s.clamp(0.0, 1.0) * (PRESETS.len() - 1) as f32).round() as usize).min(PRESETS.len() - 1)
}

impl Fields {
    /// Slider positions for the default parameters.
    fn defaults() -> Self {
        let mut fields = Fields { drive: 0.0, ceiling: 0.0, release: 0.0, true_peak: 0, adaptive: 0, preset: 0.0, max_reduction: 0.0, lookahead: 0.0, full_view: 0, level: 0.0, previous_preset: 0, next_preset: 0 };
        for param in Param::ALL {
            if let Some(id) = param.target() {
                fields.write(param, id.def().default_normalized());
            }
        }
        fields
    }

    /// The shared-parameter value a field holds. Sliders map 1:1 onto the normalized ranges
    /// (same ranges as the VST3), except drive, which grows upward while the threshold falls.
    fn read(&self, param: Param) -> f32 {
        // SAFETY: word-sized fields the host may write from its thread; never torn on x86-64.
        unsafe {
            match param {
                Param::Drive => 1.0 - ptr::read_volatile(&self.drive),
                Param::Ceiling => ptr::read_volatile(&self.ceiling),
                Param::Release => ptr::read_volatile(&self.release),
                Param::TruePeak => (ptr::read_volatile(&self.true_peak) != 0) as u8 as f32,
                Param::Adaptive => (ptr::read_volatile(&self.adaptive) != 0) as u8 as f32,
                Param::Preset => ptr::read_volatile(&self.preset),
                Param::MaxReduction => ptr::read_volatile(&self.max_reduction),
                Param::Lookahead => ptr::read_volatile(&self.lookahead),
                Param::FullView => (ptr::read_volatile(&self.full_view) != 0) as u8 as f32,
                Param::Level => ptr::read_volatile(&self.level),
                Param::PreviousPreset => (ptr::read_volatile(&self.previous_preset) != 0) as u8 as f32,
                Param::NextPreset => (ptr::read_volatile(&self.next_preset) != 0) as u8 as f32,
            }
        }
    }

    fn write(&mut self, param: Param, normalized: f32) {
        // SAFETY: as in `read`.
        unsafe {
            match param {
                Param::Drive => ptr::write_volatile(&mut self.drive, 1.0 - normalized),
                Param::Ceiling => ptr::write_volatile(&mut self.ceiling, normalized),
                Param::Release => ptr::write_volatile(&mut self.release, normalized),
                Param::TruePeak => ptr::write_volatile(&mut self.true_peak, (normalized >= 0.5) as i32),
                Param::Adaptive => ptr::write_volatile(&mut self.adaptive, (normalized >= 0.5) as i32),
                Param::Preset => ptr::write_volatile(&mut self.preset, normalized),
                Param::MaxReduction => ptr::write_volatile(&mut self.max_reduction, normalized),
                Param::Lookahead => ptr::write_volatile(&mut self.lookahead, normalized),
                Param::FullView => ptr::write_volatile(&mut self.full_view, (normalized >= 0.5) as i32),
                Param::Level => ptr::write_volatile(&mut self.level, normalized),
                Param::PreviousPreset => ptr::write_volatile(&mut self.previous_preset, (normalized >= 0.5) as i32),
                Param::NextPreset => ptr::write_volatile(&mut self.next_preset, (normalized >= 0.5) as i32),
            }
        }
    }
}

/// The C++ object VirtualDJ sees. The first fields are the SDK's `IVdjPluginDsp8` members in MSVC
/// layout (the host reads and writes them); the rest belongs to MiniLoud.
#[repr(C)]
struct Plugin {
    vtbl: *const Vtbl,
    h_instance: *mut c_void,
    cb: *mut Callbacks,
    sample_rate: i32,
    song_bpm: i32,
    song_pos_beats: f64,

    fields: Fields,
    shared: Arc<Shared>,
    /// Preset index last applied (or restored), so only a real move of the slider applies one.
    applied_preset: usize,
    processor: Option<Processor>,
    processor_rate: i32,
    worker: Option<LoudnessWorker>,
    window: Option<Box<Window>>,
    /// Output peak for the skin's meter (dB), falling at METER_FALL_DB_PER_S.
    level_db: f32,
    /// VirtualDJ's on / off for the effect: it calls OnStart when the effect is turned on and OnStop
    /// when it is turned off. Boxed so the editor's host can keep a pointer to it.
    active: Box<AtomicBool>,
    left: [f32; BLOCK],
    right: [f32; BLOCK],
}

impl Plugin {
    fn new() -> Box<Self> {
        Box::new(Plugin {
            vtbl: &VTBL,
            h_instance: ptr::null_mut(),
            cb: ptr::null_mut(),
            sample_rate: 0,
            song_bpm: 0,
            song_pos_beats: 0.0,
            fields: Fields::defaults(),
            shared: Arc::new(Shared::default()),
            applied_preset: 0,
            processor: None,
            processor_rate: 0,
            worker: None,
            window: None,
            level_db: -120.0,
            active: Box::new(AtomicBool::new(false)),
            left: [0.0; BLOCK],
            right: [0.0; BLOCK],
        })
    }

    fn rate(&self) -> i32 {
        if self.sample_rate > 0 { self.sample_rate } else { 44100 }
    }

    /// Builds the processor and loudness worker for the engine's sample rate (allocates; only on
    /// start or when the rate changes).
    fn prepare(&mut self) {
        let rate = self.rate();
        if self.processor.is_none() || self.processor_rate != rate {
            self.shared.set_sample_rate(rate as f32);
            let worker = self.worker.take().unwrap_or_else(|| LoudnessWorker::start(self.shared.clone()));
            self.processor = Some(Processor::new(self.shared.clone(), rate as f32, 2, worker.thread()));
            self.worker = Some(worker);
            self.processor_rate = rate;
        }
    }

    /// Copies one VirtualDJ field into the shared parameters.
    fn pull(&self, param: Param) {
        if let Some(id) = param.target() {
            self.shared.params.set_normalized(id, self.fields.read(param));
        }
    }

    /// Copies the shared parameters into VirtualDJ's fields.
    fn push_all(&mut self) {
        for param in Param::ALL {
            if let Some(id) = param.target() {
                let value = self.shared.params.normalized(id);
                self.fields.write(param, value);
            }
        }
    }

    fn label(&self, param: Param) -> String {
        let p = &self.shared.params;
        match param {
            Param::Drive => format!("+{:.1} dB", -p.plain(ParamId::Threshold)),
            Param::Ceiling => format!("{:.1} {}", p.plain(ParamId::Output), if p.on(ParamId::TruePeak) { "dBTP" } else { "dB" }),
            Param::Release => format!("{:.0} ms", p.plain(ParamId::Release)),
            Param::TruePeak => (if p.on(ParamId::TruePeak) { "On" } else { "Off" }).to_string(),
            Param::Adaptive => (if p.on(ParamId::Adaptive) { "On" } else { "Off" }).to_string(),
            Param::Lookahead => format!("{:.2} ms", p.plain(ParamId::Lookahead)),
            Param::MaxReduction => {
                let guard = self.shared.meters.guard_db.load();
                if ParamId::MaxReduction.def().is_off(p.normalized(ParamId::MaxReduction)) {
                    "Off".to_string()
                } else if guard > 0.05 {
                    format!("{:.0} dB (\u{2212}{guard:.1})", p.plain(ParamId::MaxReduction))
                } else {
                    format!("{:.0} dB", p.plain(ParamId::MaxReduction))
                }
            }
            Param::Preset => {
                let i = preset_index(self.fields.read(Param::Preset));
                if p.preset() == Some(i) { PRESETS[i].name.to_string() } else { "Custom".to_string() }
            }
            Param::FullView => "Open".to_string(),
            Param::PreviousPreset | Param::NextPreset => self.label(Param::Preset),
            Param::Level => if self.level_db > -60.0 { format!("{:.1} dB", self.level_db) } else { "\u{2212}inf".to_string() },
        }
    }

    /// Applies factory preset `i` to the shared parameters and to VirtualDJ's fields (drive and guard stay).
    fn apply_preset(&mut self, i: usize) {
        for (id, value) in preset_values(&PRESETS[i]) {
            self.shared.params.set_normalized(id, value);
        }
        self.push_all();
        self.fields.write(Param::Preset, i as f32 / (PRESETS.len() - 1) as f32);
        self.applied_preset = i;
    }

    /// Shows the full editor in the plugin's own window (created on first use).
    fn show_window(&mut self) {
        if self.window.is_none() {
            let fields: *mut Fields = &mut self.fields;
            let cb = self.cb;
            let active: *const AtomicBool = &*self.active;
            let make_host: window::MakeHost = Box::new(move |hwnd, scale| Box::new(VdjHost { fields, cb, active, hwnd, scale }));
            self.window = Window::create(self.shared.clone(), make_host);
        }
        if let Some(window) = self.window.as_mut() {
            window.show();
        }
    }
}

/// The editor's link to VirtualDJ: edits go back into VirtualDJ's fields; resizing resizes the
/// plugin's window. Lives on the UI thread, inside the plugin's window.
struct VdjHost {
    fields: *mut Fields,
    /// VirtualDJ's callbacks, to switch the effect's own on / off.
    cb: *mut Callbacks,
    /// The effect's on / off as VirtualDJ last set it (OnStart / OnStop).
    active: *const AtomicBool,
    hwnd: HWND,
    scale: f32,
}

/// VDJScript for this effect's own on / off: in a plugin's commands it means the plugin itself (with
/// the name it can point to another instance).
const EFFECT_ACTIVE: &std::ffi::CStr = c"effect_active";

impl EditorHost for VdjHost {
    fn begin_edit(&self, _id: ParamId) {}

    fn perform_edit(&self, id: ParamId, normalized: f32) {
        if let Some(param) = Param::of(id) {
            // SAFETY: the window (and this host) is dropped before the plugin that owns the fields.
            unsafe { (*self.fields).write(param, normalized) };
        }
    }

    fn end_edit(&self, _id: ParamId) {}

    fn request_resize(&self, width: u32, height: u32) -> bool {
        window::resize(self.hwnd, (width, height), self.scale)
    }

    /// The editor's power icon is VirtualDJ's on / off for the effect (as in the skin), not the bypass.
    fn power(&self) -> Option<bool> {
        // SAFETY: the plugin owns the flag and outlives its window (and this host).
        Some(unsafe { (*self.active).load(Ordering::Relaxed) })
    }

    fn toggle_power(&self) {
        if !self.cb.is_null() {
            // SAFETY: VirtualDJ's callbacks outlive the plugin, and the window (and this host) goes first.
            unsafe { ((*(*self.cb).vtbl).send_command)(self.cb, EFFECT_ACTIVE.as_ptr()) };
        }
    }
}

unsafe extern "system" fn on_load(this: *mut Plugin) -> HResult {
    let plugin = &mut *this;
    if !plugin.cb.is_null() {
        let cb = plugin.cb;
        let declare = (*(*cb).vtbl).declare_parameter;
        let d = Fields::defaults();
        let f = &mut plugin.fields;
        let sliders: [(*mut f32, Param, &[u8], &[u8], f32); 7] = [
            (&mut f.preset, Param::Preset, b"Preset\0", b"Pre\0", d.preset),
            (&mut f.drive, Param::Drive, b"Drive\0", b"Drv\0", d.drive),
            (&mut f.ceiling, Param::Ceiling, b"Ceiling\0", b"Ceil\0", d.ceiling),
            (&mut f.release, Param::Release, b"Release\0", b"Rel\0", d.release),
            (&mut f.lookahead, Param::Lookahead, b"Lookahead\0", b"Look\0", d.lookahead),
            (&mut f.max_reduction, Param::MaxReduction, b"Max Reduction\0", b"MaxGR\0", d.max_reduction),
            // Last, so the other sliders keep their numbers (this is `effect slider 7`); display only.
            (&mut f.level, Param::Level, b"Output Level\0", b"Level\0", 0.0),
        ];
        for (field, param, name, short, default) in sliders {
            declare(cb, field.cast(), VDJPARAM_SLIDER, param as i32, name.as_ptr().cast(), short.as_ptr().cast(), default);
        }
        let switches: [(*mut i32, Param, &[u8], &[u8], i32); 2] = [
            (&mut f.true_peak, Param::TruePeak, b"True Peak\0", b"TP\0", d.true_peak),
            (&mut f.adaptive, Param::Adaptive, b"Adaptive Release\0", b"Adapt\0", d.adaptive),
        ];
        for (field, param, name, short, default) in switches {
            declare(cb, field.cast(), VDJPARAM_SWITCH, param as i32, name.as_ptr().cast(), short.as_ptr().cast(), default as f32);
        }
        // After the switches, so they keep their button numbers in existing mappings (this is button 3).
        declare(cb, (&mut f.full_view as *mut i32).cast(), VDJPARAM_BUTTON, Param::FullView as i32, c"Full view".as_ptr(), c"Full".as_ptr(), 0.0);
        // Buttons 4 and 5: the skin's preset arrows.
        declare(cb, (&mut f.previous_preset as *mut i32).cast(), VDJPARAM_BUTTON, Param::PreviousPreset as i32, c"Previous preset".as_ptr(), c"Prev".as_ptr(), 0.0);
        declare(cb, (&mut f.next_preset as *mut i32).cast(), VDJPARAM_BUTTON, Param::NextPreset as i32, c"Next preset".as_ptr(), c"Next".as_ptr(), 0.0);
    }
    // Declaring restores saved values; take them all, and do not let the restored preset slider
    // overwrite restored values.
    for param in Param::ALL {
        plugin.pull(param);
    }
    plugin.applied_preset = preset_index(plugin.fields.read(Param::Preset));
    S_OK
}

unsafe extern "system" fn on_get_plugin_info(_this: *mut Plugin, info: *mut PluginInfo) -> HResult {
    if info.is_null() {
        return E_NOTIMPL;
    }
    let info = &mut *info;
    info.name = c"MINILOUD".as_ptr();
    info.author = c"GVASTE".as_ptr();
    info.description = c"True-peak loudness maximizer".as_ptr();
    info.version = concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast();
    info.bitmap = ptr::null_mut();
    info.flags = VDJFLAG_PROCESSLAST;
    S_OK
}

unsafe extern "system" fn release(this: *mut Plugin) -> u32 {
    drop(Box::from_raw(this));
    0
}

unsafe extern "system" fn destructor(this: *mut Plugin, flags: u32) -> *mut Plugin {
    if flags & 1 != 0 {
        drop(Box::from_raw(this));
    }
    this
}

unsafe extern "system" fn on_parameter(this: *mut Plugin, id: i32) -> HResult {
    let plugin = &mut *this;
    match Param::from_id(id) {
        Some(Param::Preset) => {
            let i = preset_index(plugin.fields.read(Param::Preset));
            if i != plugin.applied_preset {
                plugin.apply_preset(i);
            }
        }
        Some(param @ (Param::PreviousPreset | Param::NextPreset)) => {
            if plugin.fields.read(param) != 0.0 {
                let count = PRESETS.len();
                let step = if param == Param::NextPreset { 1 } else { count - 1 };
                plugin.apply_preset((plugin.applied_preset + step) % count);
            }
        }
        Some(Param::FullView) => {
            if plugin.fields.read(Param::FullView) != 0.0 {
                plugin.show_window();
            }
        }
        Some(param) => plugin.pull(param),
        None => {}
    }
    S_OK
}

unsafe extern "system" fn on_get_parameter_string(this: *mut Plugin, id: i32, out: *mut c_char, size: i32) -> HResult {
    let (Some(param), Ok(size)) = (Param::from_id(id), usize::try_from(size)) else {
        return E_NOTIMPL;
    };
    if out.is_null() || size == 0 {
        return E_NOTIMPL;
    }
    let text = (*this).label(param);
    let n = text.len().min(size - 1);
    ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), n);
    *out.add(n) = 0;
    S_OK
}

unsafe extern "system" fn on_get_user_interface(_this: *mut Plugin, iface: *mut c_void) -> HResult {
    if iface.is_null() {
        return E_NOTIMPL;
    }
    let iface = &mut *(iface as *mut UserInterface);
    iface.kind = VDJINTERFACE_SKIN;
    iface.xml = SKIN_XML.as_ptr().cast();
    iface.image = SKIN_PNG.as_ptr().cast_mut().cast();
    iface.image_size = SKIN_PNG.len() as i32;
    S_OK
}

unsafe extern "system" fn on_start(this: *mut Plugin) -> HResult {
    let plugin = &mut *this;
    plugin.active.store(true, Ordering::Relaxed);
    plugin.prepare();
    if let Some(processor) = plugin.processor.as_mut() {
        processor.reset();
    }
    S_OK
}

unsafe extern "system" fn on_stop(this: *mut Plugin) -> HResult {
    let plugin = &mut *this;
    plugin.active.store(false, Ordering::Relaxed);
    plugin.level_db = -120.0;
    plugin.fields.write(Param::Level, 0.0);
    S_OK
}

unsafe extern "system" fn on_process_samples(this: *mut Plugin, buffer: *mut f32, nb: i32) -> HResult {
    let Ok(frames) = usize::try_from(nb) else { return S_OK };
    if buffer.is_null() || frames == 0 {
        return S_OK;
    }
    let plugin = &mut *this;
    if plugin.processor_rate != plugin.rate() || plugin.processor.is_none() {
        // Only when VirtualDJ changes its sample rate without a restart.
        plugin.prepare();
    }
    let samples = std::slice::from_raw_parts_mut(buffer, 2 * frames);
    let Plugin { processor, left, right, .. } = plugin;
    let Some(processor) = processor.as_mut() else { return S_OK };
    for chunk in samples.chunks_mut(2 * BLOCK) {
        let n = chunk.len() / 2;
        for (i, frame) in chunk.chunks_exact(2).enumerate() {
            left[i] = frame[0];
            right[i] = frame[1];
        }
        processor.process(&mut [&mut left[..n], &mut right[..n]]);
        for (i, frame) in chunk.chunks_exact_mut(2).enumerate() {
            frame[0] = left[i];
            frame[1] = right[i];
        }
    }
    // The skin's meter: block peak, held against a steady fall.
    let peak = samples.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let peak_db = if peak > 1e-6 { 20.0 * peak.log10() } else { -120.0 };
    let fall = METER_FALL_DB_PER_S * frames as f32 / plugin.rate() as f32;
    plugin.level_db = peak_db.max(plugin.level_db - fall);
    let level = meter_fraction(plugin.level_db);
    plugin.fields.write(Param::Level, level);
    S_OK
}

/// The DLL entry point VirtualDJ looks for.
///
/// # Safety
/// Called by VirtualDJ with valid GUID pointers and an output pointer.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const Guid, riid: *const Guid, object: *mut *mut c_void) -> HResult {
    if rclsid.is_null() || riid.is_null() || object.is_null() {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    if *rclsid != CLSID_VDJ_PLUGIN8 || *riid != IID_VDJ_PLUGIN_DSP8 {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    *object = Box::into_raw(Plugin::new()).cast();
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Parameters declared through the fake host: (id, pointer).
    static DECLARED: Mutex<Vec<(i32, usize)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn send_command(_: *mut Callbacks, _: *const c_char) -> HResult {
        S_OK
    }
    unsafe extern "system" fn get_info(_: *mut Callbacks, _: *const c_char, _: *mut f64) -> HResult {
        S_OK
    }
    unsafe extern "system" fn get_string_info(_: *mut Callbacks, _: *const c_char, _: *mut c_void, _: i32) -> HResult {
        S_OK
    }
    unsafe extern "system" fn declare(_: *mut Callbacks, p: *mut c_void, _: i32, id: i32, _: *const c_char, _: *const c_char, _: f32) -> HResult {
        DECLARED.lock().unwrap().push((id, p as usize));
        S_OK
    }
    unsafe extern "system" fn get_song_buffer(_: *mut Callbacks, _: i32, _: i32, _: *mut *mut i16) -> HResult {
        S_OK
    }
    static HOST_VTBL: CallbacksVtbl = CallbacksVtbl { send_command, get_info, get_string_info, declare_parameter: declare, get_song_buffer };

    unsafe fn declared(param: Param) -> usize {
        DECLARED.lock().unwrap().iter().find(|(id, _)| *id == param as i32).expect("declared").1
    }

    /// Drives the object the way VirtualDJ does: through the vtable and the SDK fields only.
    #[test]
    fn host_round_trip_limits_and_syncs_parameters() {
        unsafe {
            let mut obj: *mut c_void = ptr::null_mut();
            assert_eq!(DllGetClassObject(&CLSID_VDJ_PLUGIN8, &IID_VDJ_PLUGIN_DSP8, &mut obj), S_OK);
            let plugin = obj.cast::<Plugin>();
            let vt = &*(*plugin).vtbl;
            let mut host = Callbacks { vtbl: &HOST_VTBL };
            (*plugin).cb = &mut host;
            (*plugin).sample_rate = 48000;
            assert_eq!((vt.on_load)(plugin), S_OK);

            // The host moves Drive to +12 dB and tells the plugin.
            *(declared(Param::Drive) as *mut f32) = 12.0 / 30.0;
            (vt.on_parameter)(plugin, Param::Drive as i32);
            let mut label = [0 as c_char; 32];
            (vt.on_get_parameter_string)(plugin, Param::Drive as i32, label.as_mut_ptr(), 32);
            assert_eq!(std::ffi::CStr::from_ptr(label.as_ptr()).to_str().unwrap(), "+12.0 dB");

            assert_eq!((vt.on_start)(plugin), S_OK);
            let mut buf: Vec<f32> = (0..2 * 48000).map(|i| ((i / 2) as f32 * 0.07).sin() * 0.9).collect();
            for chunk in buf.chunks_mut(2 * 700) {
                (vt.on_process_samples)(plugin, chunk.as_mut_ptr(), (chunk.len() / 2) as i32);
            }
            let peak = buf.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            let ceiling = 10f32.powf(-1.0 / 20.0);
            assert!(peak <= ceiling * 1.001 && peak > ceiling * 0.9, "peak {peak}");

            // Moving the preset slider applies it to the shared parameters and to VirtualDJ's
            // fields; drive stays.
            *(declared(Param::Preset) as *mut f32) = 1.0;
            (vt.on_parameter)(plugin, Param::Preset as i32);
            let last = &PRESETS[PRESETS.len() - 1];
            let plugin_ref = &*plugin;
            let params = &plugin_ref.shared.params;
            assert!((params.plain(ParamId::Output) - last.output_db).abs() < 0.01);
            assert!((params.plain(ParamId::Threshold) + 12.0).abs() < 0.01);
            assert!((*(declared(Param::Ceiling) as *const f32) - ParamId::Output.def().to_normalized(last.output_db)).abs() < 1e-5);
            (vt.on_get_parameter_string)(plugin, Param::Preset as i32, label.as_mut_ptr(), 32);
            assert_eq!(std::ffi::CStr::from_ptr(label.as_ptr()).to_str().unwrap(), last.name);

            // The skin's "next" arrow wraps from the last preset to the first and moves the slider.
            *(declared(Param::NextPreset) as *mut i32) = 1;
            (vt.on_parameter)(plugin, Param::NextPreset as i32);
            (vt.on_get_parameter_string)(plugin, Param::Preset as i32, label.as_mut_ptr(), 32);
            assert_eq!(std::ffi::CStr::from_ptr(label.as_ptr()).to_str().unwrap(), PRESETS[0].name);
            assert_eq!(*(declared(Param::Preset) as *const f32), 0.0);

            // An editor edit writes back into VirtualDJ's field.
            let host = VdjHost { fields: &mut (*plugin).fields, cb: ptr::null_mut(), active: &*(*plugin).active, hwnd: ptr::null_mut(), scale: 1.0 };
            host.perform_edit(ParamId::Threshold, ParamId::Threshold.def().to_normalized(-6.0));
            assert!((*(declared(Param::Drive) as *const f32) - 0.2).abs() < 1e-5);
            assert_eq!((vt.release)(plugin), 0);
        }
    }
}
