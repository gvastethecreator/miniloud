//! CLAP wrapper. Extensions: audio ports (stereo or mono), params, state, latency, gui (win32).
//!
//! Editor edits apply to the shared parameters at once and are also queued for the host, which
//! receives them as gesture and value events from the next `process` or `params.flush` call.

use std::ffi::{c_char, c_void, CStr};
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::audio_ports_config::*;
use clap_sys::ext::gui::*;
use clap_sys::ext::latency::*;
use clap_sys::ext::params::*;
use clap_sys::ext::state::*;
use clap_sys::factory::plugin_factory::*;
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::*;
use clap_sys::plugin_features::*;
use clap_sys::process::*;
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;
use rtrb::{Consumer, Producer, RingBuffer};

use miniloud_ui::editor::EditorHost;
use miniloud_core::engine::{LoudnessWorker, Processor, Shared};
use miniloud_ui::gui::{self, Editor};
use miniloud_core::params::ParamId;

const ID: &CStr = c"dev.miniloud.limiter";
const NAME: &CStr = c"MINILOUD";
const VENDOR: &CStr = c"GVASTE";
const DESCRIPTION: &CStr = c"Look-ahead true-peak loudness maximizer";
const VERSION: &CStr = match CStr::from_bytes_with_nul(concat!(env!("CARGO_PKG_VERSION"), "\0").as_bytes()) {
    Ok(v) => v,
    Err(_) => c"0",
};

struct Static<T>(T);
unsafe impl<T> Sync for Static<T> {}

static FEATURES: Static<[*const c_char; 5]> = Static([
    CLAP_PLUGIN_FEATURE_AUDIO_EFFECT.as_ptr(),
    CLAP_PLUGIN_FEATURE_LIMITER.as_ptr(),
    CLAP_PLUGIN_FEATURE_MASTERING.as_ptr(),
    CLAP_PLUGIN_FEATURE_STEREO.as_ptr(),
    ptr::null(),
]);

static DESCRIPTOR: Static<clap_plugin_descriptor> = Static(clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: ID.as_ptr(),
    name: NAME.as_ptr(),
    vendor: VENDOR.as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: VERSION.as_ptr(),
    description: DESCRIPTION.as_ptr(),
    features: FEATURES.0.as_ptr(),
});

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(factory_descriptor),
    create_plugin: Some(factory_create),
};

#[allow(non_upper_case_globals)]
#[no_mangle]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_get_factory),
};

unsafe extern "C" fn entry_init(_path: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn entry_get_factory(id: *const c_char) -> *const c_void {
    if !id.is_null() && CStr::from_ptr(id) == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const clap_plugin_factory as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn factory_count(_f: *const clap_plugin_factory) -> u32 {
    1
}

unsafe extern "C" fn factory_descriptor(_f: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    if index == 0 { &DESCRIPTOR.0 } else { ptr::null() }
}

unsafe extern "C" fn factory_create(_f: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    if host.is_null() || id.is_null() || CStr::from_ptr(id) != ID {
        return ptr::null();
    }
    let instance = Box::into_raw(Box::new(Instance::new(host)));
    (*instance).plugin.plugin_data = instance.cast();
    &(*instance).plugin
}

fn copy_cstr(src: &str, dst: &mut [c_char]) {
    let n = src.len().min(dst.len().saturating_sub(1));
    for (d, s) in dst.iter_mut().zip(src.bytes().take(n)) {
        *d = s as c_char;
    }
    if let Some(end) = dst.get_mut(n) {
        *end = 0;
    }
}

// ------------------------------------------------------------------ instance

#[derive(Clone, Copy)]
enum Edit {
    Begin(ParamId),
    Value(ParamId, f32),
    End(ParamId),
}

/// Editor edits on their way to the host: written on the UI thread, read in process or flush
/// (which never run at the same time).
struct Edits {
    tx: Mutex<Producer<Edit>>,
    rx: Mutex<Consumer<Edit>>,
}

struct Main {
    sample_rate: f32,
    channels: usize,
    worker: Option<LoudnessWorker>,
    editor: Option<Editor>,
    scale: f32,
    /// The host's window the editor lives in (an HWND), kept to reopen the editor at a new scale.
    parent: usize,
}

#[repr(C)]
struct Instance {
    /// First field: the host's `*const clap_plugin` is also a pointer to the instance.
    plugin: clap_plugin,
    host: *const clap_host,
    host_params: *const clap_host_params,
    host_gui: *const clap_host_gui,
    shared: Arc<Shared>,
    edits: Arc<Edits>,
    main: Mutex<Main>,
    /// Locked by the audio thread; activation never overlaps processing.
    processor: Mutex<Option<Processor>>,
    /// CLAP latency is fixed between activate and deactivate, even while the requested
    /// look-ahead parameter changes. Report the active delay until the host restarts.
    active: AtomicBool,
    lookahead: AtomicU32,
    latency: AtomicU32,
    restart_requested: AtomicBool,
}

impl Instance {
    fn new(host: *const clap_host) -> Self {
        let (tx, rx) = RingBuffer::new(1024);
        Self {
            plugin: clap_plugin {
                desc: &DESCRIPTOR.0,
                plugin_data: ptr::null_mut(),
                init: Some(init),
                destroy: Some(destroy),
                activate: Some(activate),
                deactivate: Some(deactivate),
                start_processing: Some(start_processing),
                stop_processing: Some(stop_processing),
                reset: Some(reset),
                process: Some(process),
                get_extension: Some(get_extension),
                on_main_thread: Some(on_main_thread),
            },
            host,
            host_params: ptr::null(),
            host_gui: ptr::null(),
            shared: Arc::new(Shared::default()),
            edits: Arc::new(Edits { tx: Mutex::new(tx), rx: Mutex::new(rx) }),
            main: Mutex::new(Main { sample_rate: 44100.0, channels: 2, worker: None, editor: None, scale: 1.0, parent: 0 }),
            processor: Mutex::new(None),
            active: AtomicBool::new(false),
            lookahead: AtomicU32::new(0),
            latency: AtomicU32::new(0),
            restart_requested: AtomicBool::new(false),
        }
    }

    unsafe fn from<'a>(plugin: *const clap_plugin) -> &'a Instance {
        &*(plugin as *const Instance)
    }

    fn main(&self) -> MutexGuard<'_, Main> {
        self.main.lock().unwrap_or_else(|e| e.into_inner())
    }

    unsafe fn host_extension<T>(&self, id: &CStr) -> *const T {
        match (*self.host).get_extension {
            Some(get) => get(self.host, id.as_ptr()) as *const T,
            None => ptr::null(),
        }
    }

    unsafe fn request_latency_restart(&self) {
        if self.active.load(Ordering::Relaxed) && self.shared.latency_changed()
            && !self.restart_requested.swap(true, Ordering::Relaxed) {
            if let Some(restart) = (*self.host).request_restart { restart(self.host); }
        }
    }

    /// Parameter-only exchange has no audio timeline; flush applies values immediately.
    unsafe fn flush_values(&self, input: *const clap_input_events) {
        visit_parameters(input, |_, id, value| self.shared.params.set_normalized(id, value));
        self.request_latency_restart();
    }

    unsafe fn send_edits(&self, output: *const clap_output_events) {
        if output.is_null() {
            return;
        }
        let Some(push) = (*output).try_push else { return };
        let Ok(mut rx) = self.edits.rx.try_lock() else { return };
        while let Ok(edit) = rx.pop() {
            let header = |kind: u16, size: usize| clap_event_header { size: size as u32, time: 0, space_id: CLAP_CORE_EVENT_SPACE_ID, type_: kind, flags: CLAP_EVENT_IS_LIVE };
            match edit {
                Edit::Begin(id) | Edit::End(id) => {
                    let kind = if matches!(edit, Edit::Begin(_)) { CLAP_EVENT_PARAM_GESTURE_BEGIN } else { CLAP_EVENT_PARAM_GESTURE_END };
                    let event = clap_event_param_gesture { header: header(kind, size_of::<clap_event_param_gesture>()), param_id: id.host_id() };
                    push(output, &event.header);
                }
                Edit::Value(id, value) => {
                    let event = clap_event_param_value {
                        header: header(CLAP_EVENT_PARAM_VALUE, size_of::<clap_event_param_value>()),
                        param_id: id.host_id(),
                        cookie: ptr::null_mut(),
                        note_id: -1,
                        port_index: -1,
                        channel: -1,
                        key: -1,
                        value: f64::from(value),
                    };
                    push(output, &event.header);
                }
            }
        }
    }
}

/// Visit supported global values in the host's sample-sorted event list without copying it.
unsafe fn visit_parameters(input: *const clap_input_events, mut apply: impl FnMut(u32, ParamId, f32)) {
    let Some(list) = input.as_ref() else { return };
    let (Some(size), Some(get)) = (list.size, list.get) else { return };
    for i in 0..size(input) {
        let Some(header) = get(input, i).as_ref() else { continue };
        if header.space_id != CLAP_CORE_EVENT_SPACE_ID || header.type_ != CLAP_EVENT_PARAM_VALUE
            || header.size < size_of::<clap_event_param_value>() as u32 { continue; }
        let event = &*(header as *const clap_event_header as *const clap_event_param_value);
        if event.note_id != -1 || event.port_index != -1 || event.channel != -1 || event.key != -1
            || !event.value.is_finite() { continue; }
        if let Some(id) = ParamId::from_host_id(event.param_id) {
            apply(header.time, id, event.value.clamp(0.0, 1.0) as f32);
        }
    }
}

unsafe extern "C" fn init(plugin: *const clap_plugin) -> bool {
    let this = &mut *(plugin as *mut Instance);
    this.host_params = this.host_extension(CLAP_EXT_PARAMS);
    this.host_gui = this.host_extension(CLAP_EXT_GUI);
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    drop(Box::from_raw(plugin as *mut Instance));
}

unsafe extern "C" fn activate(plugin: *const clap_plugin, sample_rate: f64, _min: u32, _max: u32) -> bool {
    let this = Instance::from(plugin);
    let mut main = this.main();
    main.sample_rate = sample_rate as f32;
    this.shared.set_sample_rate(sample_rate as f32);
    this.lookahead.store(this.shared.params.plain(ParamId::Lookahead).to_bits(), Ordering::Relaxed);
    let worker = LoudnessWorker::start(this.shared.clone());
    let processor = Processor::new(this.shared.clone(), main.sample_rate, main.channels, worker.thread());
    *this.processor.lock().unwrap_or_else(|e| e.into_inner()) = Some(processor);
    main.worker = Some(worker);
    let latency = this.shared.report_latency();
    let old_latency = this.latency.swap(latency, Ordering::Relaxed);
    this.restart_requested.store(false, Ordering::Relaxed);
    this.active.store(true, Ordering::Relaxed);
    drop(main);
    if latency != old_latency {
        if let Some(changed) = this.host_extension::<clap_host_latency>(CLAP_EXT_LATENCY).as_ref().and_then(|h| h.changed) {
            changed(this.host);
        }
    }
    true
}

unsafe extern "C" fn deactivate(plugin: *const clap_plugin) {
    let this = Instance::from(plugin);
    this.active.store(false, Ordering::Relaxed);
    *this.processor.lock().unwrap_or_else(|e| e.into_inner()) = None;
    this.main().worker = None;
}

unsafe extern "C" fn start_processing(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn stop_processing(_plugin: *const clap_plugin) {}

unsafe extern "C" fn reset(plugin: *const clap_plugin) {
    if let Ok(mut processor) = Instance::from(plugin).processor.try_lock() {
        if let Some(processor) = processor.as_mut() {
            processor.reset();
        }
    }
}

unsafe extern "C" fn process(plugin: *const clap_plugin, process: *const clap_process) -> clap_process_status {
    let this = Instance::from(plugin);
    let process = &*process;
    this.send_edits(process.out_events);

    let frames = process.frames_count as usize;
    if frames == 0 || process.audio_inputs_count < 1 || process.audio_outputs_count < 1 {
        this.flush_values(process.in_events);
        return CLAP_PROCESS_CONTINUE;
    }
    let (Some(input), Some(output)) = (process.audio_inputs.as_ref(), process.audio_outputs.as_mut()) else { return CLAP_PROCESS_ERROR };
    let channels = (input.channel_count.min(output.channel_count) as usize).min(2);
    if input.data32.is_null() || output.data32.is_null() || channels == 0 {
        return CLAP_PROCESS_ERROR;
    }
    let mut slices: [&mut [f32]; 2] = [&mut [], &mut []];
    for (ch, slot) in slices.iter_mut().enumerate().take(channels) {
        let (src, dst) = (*input.data32.add(ch), *output.data32.add(ch));
        if src.is_null() || dst.is_null() {
            return CLAP_PROCESS_ERROR;
        }
        if src != dst {
            ptr::copy_nonoverlapping(src, dst, frames);
        }
        *slot = std::slice::from_raw_parts_mut(dst, frames);
    }
    output.constant_mask = 0;
    let mut processor = this.processor.try_lock().ok();
    let lookahead = f32::from_bits(this.lookahead.load(Ordering::Relaxed));
    let mut pending_latency = false;
    let mut render = |from: usize, to: usize| {
        if let Some(processor) = processor.as_deref_mut().and_then(Option::as_mut) {
            let mut settings = this.shared.params.settings();
            pending_latency |= settings.lookahead_ms != lookahead;
            settings.lookahead_ms = lookahead;
            let [left, right] = &mut slices;
            if channels == 1 {
                processor.process_with_settings(&mut [&mut left[from..to]], settings);
            } else {
                processor.process_with_settings(&mut [&mut left[from..to], &mut right[from..to]], settings);
            }
        }
    };
    let mut pos = 0;
    visit_parameters(process.in_events, |time, id, value| {
        let time = time as usize;
        if time < pos || time >= frames { return; }
        // Hosts may repeat the current value. It does not create a new audio span.
        if this.shared.params.normalized(id) == value { return; }
        if time > pos { render(pos, time); pos = time; }
        this.shared.params.set_normalized(id, value);
    });
    if pos < frames { render(pos, frames); }
    if pending_latency { this.request_latency_restart(); }
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn get_extension(_plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    if id.is_null() {
        return ptr::null();
    }
    let id = CStr::from_ptr(id);
    if id == CLAP_EXT_AUDIO_PORTS {
        &AUDIO_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_AUDIO_PORTS_CONFIG {
        &AUDIO_PORTS_CONFIG as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_STATE {
        &STATE as *const _ as *const c_void
    } else if id == CLAP_EXT_LATENCY {
        &LATENCY as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &GUI as *const _ as *const c_void
    } else {
        ptr::null()
    }
}

unsafe extern "C" fn on_main_thread(_plugin: *const clap_plugin) {}

// ------------------------------------------------------------------ audio ports

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports { count: Some(ports_count), get: Some(ports_get) };

fn port_type(channels: usize) -> &'static CStr {
    if channels == 1 { CLAP_PORT_MONO } else { CLAP_PORT_STEREO }
}

unsafe extern "C" fn ports_count(_plugin: *const clap_plugin, _is_input: bool) -> u32 {
    1
}

unsafe extern "C" fn ports_get(plugin: *const clap_plugin, index: u32, is_input: bool, info: *mut clap_audio_port_info) -> bool {
    if index != 0 || info.is_null() {
        return false;
    }
    let channels = Instance::from(plugin).main().channels;
    let info = &mut *info;
    info.id = 0;
    copy_cstr(if is_input { "Input" } else { "Output" }, &mut info.name);
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    info.channel_count = channels as u32;
    info.port_type = port_type(channels).as_ptr();
    info.in_place_pair = 0;
    true
}

static AUDIO_PORTS_CONFIG: clap_plugin_audio_ports_config = clap_plugin_audio_ports_config {
    count: Some(configs_count),
    get: Some(configs_get),
    select: Some(configs_select),
};

/// Config 0 is stereo, config 1 is mono.
fn config_channels(id: clap_id) -> Option<usize> {
    match id {
        0 => Some(2),
        1 => Some(1),
        _ => None,
    }
}

unsafe extern "C" fn configs_count(_plugin: *const clap_plugin) -> u32 {
    2
}

unsafe extern "C" fn configs_get(_plugin: *const clap_plugin, index: u32, config: *mut clap_audio_ports_config) -> bool {
    let (Some(channels), false) = (config_channels(index), config.is_null()) else { return false };
    let config = &mut *config;
    config.id = index;
    copy_cstr(if channels == 1 { "Mono" } else { "Stereo" }, &mut config.name);
    config.input_port_count = 1;
    config.output_port_count = 1;
    config.has_main_input = true;
    config.main_input_channel_count = channels as u32;
    config.main_input_port_type = port_type(channels).as_ptr();
    config.has_main_output = true;
    config.main_output_channel_count = channels as u32;
    config.main_output_port_type = port_type(channels).as_ptr();
    true
}

unsafe extern "C" fn configs_select(plugin: *const clap_plugin, id: clap_id) -> bool {
    let Some(channels) = config_channels(id) else { return false };
    Instance::from(plugin).main().channels = channels;
    true
}

// ------------------------------------------------------------------ params

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_info),
    get_value: Some(params_value),
    value_to_text: Some(params_to_text),
    text_to_value: Some(params_from_text),
    flush: Some(params_flush),
};

unsafe extern "C" fn params_count(_plugin: *const clap_plugin) -> u32 {
    ParamId::COUNT as u32
}

unsafe extern "C" fn params_info(_plugin: *const clap_plugin, index: u32, info: *mut clap_param_info) -> bool {
    let (Some(id), false) = (ParamId::from_host_id(index), info.is_null()) else { return false };
    let def = id.def();
    let info = &mut *info;
    info.id = id.host_id();
    info.flags = CLAP_PARAM_IS_AUTOMATABLE
        | if def.is_bool() { CLAP_PARAM_IS_STEPPED } else { 0 }
        | if id == ParamId::Bypass { CLAP_PARAM_IS_BYPASS } else { 0 };
    info.cookie = ptr::null_mut();
    copy_cstr(def.name, &mut info.name);
    copy_cstr("", &mut info.module);
    info.min_value = 0.0;
    info.max_value = 1.0;
    info.default_value = f64::from(def.default_normalized());
    true
}

unsafe extern "C" fn params_value(plugin: *const clap_plugin, id: clap_id, value: *mut f64) -> bool {
    let (Some(id), false) = (ParamId::from_host_id(id), value.is_null()) else { return false };
    *value = f64::from(Instance::from(plugin).shared.params.normalized(id));
    true
}

unsafe extern "C" fn params_to_text(_plugin: *const clap_plugin, id: clap_id, value: f64, out: *mut c_char, size: u32) -> bool {
    let (Some(id), false) = (ParamId::from_host_id(id), out.is_null()) else { return false };
    copy_cstr(&id.def().text_with_unit(value as f32), std::slice::from_raw_parts_mut(out, size as usize));
    true
}

unsafe extern "C" fn params_from_text(_plugin: *const clap_plugin, id: clap_id, text: *const c_char, value: *mut f64) -> bool {
    let (Some(id), false, false) = (ParamId::from_host_id(id), text.is_null(), value.is_null()) else { return false };
    match CStr::from_ptr(text).to_str().ok().and_then(|t| id.def().parse(t)) {
        Some(v) => {
            *value = f64::from(v);
            true
        }
        None => false,
    }
}

unsafe extern "C" fn params_flush(plugin: *const clap_plugin, input: *const clap_input_events, output: *const clap_output_events) {
    let this = Instance::from(plugin);
    this.flush_values(input);
    this.send_edits(output);
}

// ------------------------------------------------------------------ state

static STATE: clap_plugin_state = clap_plugin_state { save: Some(state_save), load: Some(state_load) };

unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    let Some(write) = (*stream).write else { return false };
    let text = Instance::from(plugin).shared.save_state();
    let mut bytes = text.as_bytes();
    while !bytes.is_empty() {
        let n = write(stream, bytes.as_ptr().cast(), bytes.len() as u64);
        if n <= 0 {
            return false;
        }
        bytes = &bytes[n as usize..];
    }
    true
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    let Some(read) = (*stream).read else { return false };
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = read(stream, buf.as_mut_ptr().cast(), buf.len() as u64);
        if n < 0 {
            return false;
        }
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n as usize]);
    }
    Instance::from(plugin).shared.load_state(&String::from_utf8_lossy(&bytes));
    true
}

// ------------------------------------------------------------------ latency

static LATENCY: clap_plugin_latency = clap_plugin_latency { get: Some(latency_get) };

unsafe extern "C" fn latency_get(plugin: *const clap_plugin) -> u32 {
    Instance::from(plugin).latency.load(Ordering::Relaxed)
}

// ------------------------------------------------------------------ gui

static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_is_api_supported),
    get_preferred_api: Some(gui_preferred_api),
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: Some(gui_set_scale),
    get_size: Some(gui_get_size),
    can_resize: Some(gui_can_resize),
    get_resize_hints: Some(gui_resize_hints),
    adjust_size: Some(gui_adjust_size),
    set_size: Some(gui_set_size),
    set_parent: Some(gui_set_parent),
    set_transient: Some(gui_set_transient),
    suggest_title: Some(gui_suggest_title),
    show: Some(gui_show),
    hide: Some(gui_hide),
};

unsafe extern "C" fn gui_is_api_supported(_plugin: *const clap_plugin, api: *const c_char, floating: bool) -> bool {
    !floating && !api.is_null() && CStr::from_ptr(api) == CLAP_WINDOW_API_WIN32
}

unsafe extern "C" fn gui_preferred_api(_plugin: *const clap_plugin, api: *mut *const c_char, floating: *mut bool) -> bool {
    *api = CLAP_WINDOW_API_WIN32.as_ptr();
    *floating = false;
    true
}

unsafe extern "C" fn gui_create(plugin: *const clap_plugin, api: *const c_char, floating: bool) -> bool {
    gui_is_api_supported(plugin, api, floating)
}

unsafe extern "C" fn gui_destroy(plugin: *const clap_plugin) {
    let editor = Instance::from(plugin).main().editor.take();
    drop(editor);
}

unsafe extern "C" fn gui_set_scale(plugin: *const clap_plugin, scale: f64) -> bool {
    let this = Instance::from(plugin);
    let scale = if scale > 0.0 { scale as f32 } else { 1.0 };
    let old = {
        let mut main = this.main();
        if (main.scale - scale).abs() < 1e-3 {
            return true;
        }
        main.scale = scale;
        main.editor.take()
    };
    // The window moved to a monitor with another scale. The editor's scale is fixed when it opens,
    // so reopen it at the new scale and ask the host for the matching size.
    if let Some(old) = old {
        let visible = this.shared.editor.open.load(Ordering::Relaxed);
        drop(old);
        let mut main = this.main();
        let parent = main.parent as *mut c_void;
        if !open_editor(this, &mut main, parent) { return false; }
        if visible && !main.editor.as_ref().is_some_and(|editor| editor.set_visible(true)) {
            return false;
        }
        drop(main);
        let (w, h) = gui::physical(gui::constrain(this.shared.editor.size()), scale);
        if let Some(request) = this.host_gui.as_ref().and_then(|g| g.request_resize) {
            request(this.host, w, h);
        }
    }
    true
}

unsafe extern "C" fn gui_get_size(plugin: *const clap_plugin, width: *mut u32, height: *mut u32) -> bool {
    let this = Instance::from(plugin);
    let (w, h) = gui::physical(gui::constrain(this.shared.editor.size()), this.main().scale);
    *width = w;
    *height = h;
    true
}

unsafe extern "C" fn gui_can_resize(_plugin: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn gui_resize_hints(_plugin: *const clap_plugin, hints: *mut clap_gui_resize_hints) -> bool {
    *hints = clap_gui_resize_hints { can_resize_horizontally: true, can_resize_vertically: true, preserve_aspect_ratio: false, aspect_ratio_width: 0, aspect_ratio_height: 0 };
    true
}

unsafe extern "C" fn gui_adjust_size(plugin: *const clap_plugin, width: *mut u32, height: *mut u32) -> bool {
    let scale = Instance::from(plugin).main().scale;
    let (w, h) = gui::physical(gui::constrain(gui::logical((*width, *height), scale)), scale);
    *width = w;
    *height = h;
    true
}

unsafe extern "C" fn gui_set_size(plugin: *const clap_plugin, width: u32, height: u32) -> bool {
    let this = Instance::from(plugin);
    let main = this.main();
    match &main.editor {
        Some(editor) => editor.set_size((width, height)),
        None => this.shared.editor.set_size(gui::constrain(gui::logical((width, height), main.scale))),
    }
    true
}

unsafe extern "C" fn gui_set_parent(plugin: *const clap_plugin, window: *const clap_window) -> bool {
    let this = Instance::from(plugin);
    if window.is_null() || (*window).api.is_null() || CStr::from_ptr((*window).api) != CLAP_WINDOW_API_WIN32 {
        return false;
    }
    let parent = (*window).specific.win32;
    let mut main = this.main();
    main.parent = parent as usize;
    open_editor(this, &mut main, parent)
}

/// Opens the editor in `parent` at the current scale.
fn open_editor(this: &Instance, main: &mut Main, parent: *mut c_void) -> bool {
    let host = ClapEditorHost { host: this.host, host_params: this.host_params, host_gui: this.host_gui, edits: this.edits.clone(), scale: main.scale };
    main.editor = Editor::create(parent, this.shared.clone(), Box::new(host), main.scale);
    main.editor.is_some()
}

unsafe extern "C" fn gui_set_transient(_plugin: *const clap_plugin, _window: *const clap_window) -> bool {
    false
}

unsafe extern "C" fn gui_suggest_title(_plugin: *const clap_plugin, _title: *const c_char) {}

unsafe extern "C" fn gui_show(plugin: *const clap_plugin) -> bool {
    Instance::from(plugin).main().editor.as_ref().is_some_and(|editor| editor.set_visible(true))
}

unsafe extern "C" fn gui_hide(plugin: *const clap_plugin) -> bool {
    Instance::from(plugin).main().editor.as_ref().is_some_and(|editor| editor.set_visible(false))
}

/// The editor's link to a CLAP host (UI thread).
struct ClapEditorHost {
    host: *const clap_host,
    host_params: *const clap_host_params,
    host_gui: *const clap_host_gui,
    edits: Arc<Edits>,
    scale: f32,
}

impl ClapEditorHost {
    fn send(&self, edit: Edit) {
        if let Ok(mut tx) = self.edits.tx.lock() {
            let _ = tx.push(edit);
        }
        unsafe {
            if let Some(flush) = self.host_params.as_ref().and_then(|p| p.request_flush) {
                flush(self.host);
            }
        }
    }
}

impl EditorHost for ClapEditorHost {
    fn begin_edit(&self, id: ParamId) {
        self.send(Edit::Begin(id));
    }

    fn perform_edit(&self, id: ParamId, normalized: f32) {
        self.send(Edit::Value(id, normalized));
    }

    fn end_edit(&self, id: ParamId) {
        self.send(Edit::End(id));
    }

    fn request_resize(&self, width: u32, height: u32) -> bool {
        let (w, h) = gui::physical((width, height), self.scale);
        unsafe {
            match self.host_gui.as_ref().and_then(|g| g.request_resize) {
                Some(request) => request(self.host, w, h),
                None => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap_sys::audio_buffer::clap_audio_buffer;

    #[derive(Default)]
    struct HostState { restarts: AtomicU32, latency_changes: AtomicU32 }

    unsafe extern "C" fn restart(host: *const clap_host) {
        let state = &*((*host).host_data as *const HostState);
        state.restarts.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn latency_changed(host: *const clap_host) {
        let state = &*((*host).host_data as *const HostState);
        state.latency_changes.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn extension(_host: *const clap_host, id: *const c_char) -> *const c_void {
        static LATENCY_HOST: clap_host_latency = clap_host_latency { changed: Some(latency_changed) };
        if CStr::from_ptr(id) == CLAP_EXT_LATENCY { &LATENCY_HOST as *const _ as *const c_void } else { ptr::null() }
    }

    unsafe extern "C" fn event_count(list: *const clap_input_events) -> u32 {
        (&*((*list).ctx as *const Vec<clap_event_param_value>)).len() as u32
    }

    unsafe extern "C" fn event_get(list: *const clap_input_events, index: u32) -> *const clap_event_header {
        let events = &*((*list).ctx as *const Vec<clap_event_param_value>);
        events.get(index as usize).map_or(ptr::null(), |e| &e.header)
    }

    fn value(time: u32, id: ParamId, value: f64) -> clap_event_param_value {
        clap_event_param_value {
            header: clap_event_header { size: size_of::<clap_event_param_value>() as u32, time,
                space_id: CLAP_CORE_EVENT_SPACE_ID, type_: CLAP_EVENT_PARAM_VALUE, flags: 0 },
            param_id: id.host_id(), cookie: ptr::null_mut(), note_id: -1, port_index: -1,
            channel: -1, key: -1, value,
        }
    }

    #[test]
    fn timed_values_and_latency_restart_follow_clap_contract() {
        unsafe {
            let mut host_state = HostState::default();
            let host = clap_host {
                clap_version: CLAP_VERSION, host_data: &mut host_state as *mut _ as *mut c_void,
                name: c"timeline test".as_ptr(), vendor: c"miniloud".as_ptr(), url: c"".as_ptr(), version: c"1".as_ptr(),
                get_extension: Some(extension), request_restart: Some(restart), request_process: None, request_callback: None,
            };
            let instance = Instance::new(&host);
            let plugin = &instance.plugin as *const clap_plugin;
            instance.shared.params.set_normalized(ParamId::Output, 1.0);
            assert!(init(plugin));
            assert!(activate(plugin, 48000.0, 1, 512));
            assert_eq!(latency_get(plugin), 62);

            let input: Vec<f32> = (0..512).map(|i| (0.2 * (std::f64::consts::TAU * 173.0 * i as f64 / 48000.0).sin()) as f32).collect();
            let mut left = input.clone();
            let mut right: Vec<f32> = input.iter().map(|v| -v * 0.3).collect();
            let (mut expected_left, mut expected_right) = (left.clone(), right.clone());
            let reference = Arc::new(Shared::default());
            reference.params.set_normalized(ParamId::Output, 1.0);
            let mut processor = Processor::new(reference.clone(), 48000.0, 2, None);
            processor.process(&mut [&mut expected_left[..127], &mut expected_right[..127]]);
            reference.params.set_normalized(ParamId::Output, 0.75);
            reference.params.set_normalized(ParamId::Threshold, 0.95);
            processor.process(&mut [&mut expected_left[127..333], &mut expected_right[127..333]]);
            reference.params.set_normalized(ParamId::Output, 0.98);
            processor.process(&mut [&mut expected_left[333..], &mut expected_right[333..]]);

            let mut events = vec![value(127, ParamId::Output, 0.75), value(127, ParamId::Threshold, 0.95),
                value(191, ParamId::Lookahead, 0.15), value(333, ParamId::Output, 0.98)];
            let list = clap_input_events { ctx: &mut events as *mut _ as *mut c_void, size: Some(event_count), get: Some(event_get) };
            let mut ins = [left.as_mut_ptr(), right.as_mut_ptr()];
            let (mut out_left, mut out_right) = (vec![0.0; 512], vec![0.0; 512]);
            let mut outs = [out_left.as_mut_ptr(), out_right.as_mut_ptr()];
            let input_bus = clap_audio_buffer { data32: ins.as_mut_ptr(), data64: ptr::null_mut(), channel_count: 2, latency: 0, constant_mask: 0 };
            let mut output_bus = clap_audio_buffer { data32: outs.as_mut_ptr(), ..input_bus };
            let mut block = clap_process { steady_time: 0, frames_count: 512, transport: ptr::null(),
                audio_inputs: &input_bus, audio_outputs: &mut output_bus, audio_inputs_count: 1, audio_outputs_count: 1,
                in_events: &list, out_events: ptr::null() };
            assert_eq!(process(plugin, &block), CLAP_PROCESS_CONTINUE);
            assert!(out_left == expected_left && out_right == expected_right, "CLAP moved a parameter change or changed active latency");
            assert_eq!(instance.shared.params.normalized(ParamId::Lookahead), 0.15);
            assert_eq!(latency_get(plugin), 62, "latency changed before reactivation");
            assert_eq!(host_state.restarts.load(Ordering::Relaxed), 1);

            // Flush has no sample timeline. A second pending request updates the displayed
            // value but must not repeatedly request a restart or change active delay.
            events.clear(); events.push(value(999, ParamId::Lookahead, 0.2));
            params_flush(plugin, &list, ptr::null());
            assert_eq!(instance.shared.params.normalized(ParamId::Lookahead), 0.2);
            assert_eq!(host_state.restarts.load(Ordering::Relaxed), 1);
            assert_eq!(latency_get(plugin), 62);

            deactivate(plugin);
            assert!(activate(plugin, 48000.0, 1, 512));
            assert_eq!(latency_get(plugin), 141);
            left.fill(0.0); right.fill(0.0); left[0] = 0.1;
            block.in_events = ptr::null();
            assert_eq!(process(plugin, &block), CLAP_PROCESS_CONTINUE);
            assert_eq!(out_left.iter().position(|v| *v != 0.0), Some(141), "reported delay disagrees with processed audio");
            assert_eq!(host_state.latency_changes.load(Ordering::Relaxed), 2);
            deactivate(plugin);
        }
    }
}
