//! VST3 wrapper: one class that is both the audio processor and the edit controller.
//!
//! Parameter edits apply at once in every path (host `setParamNormalized`, editor edits, and the
//! changes that arrive in `process`), so hosts that never send an edit back (VirtualDJ) work too.

#![allow(non_snake_case)]

use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use miniloud_ui::editor::EditorHost;
use miniloud_core::engine::{ControlTargets, LoudnessWorker, Processor, Shared};
use miniloud_ui::gui::{self, Editor};
use miniloud_core::params::{ParamId, StateLoad};
use crate::{NAME, URL, VENDOR, VERSION};

/// Same class id as the nih-plug builds, so hosts keep recognizing saved instances.
const CLASS_ID: TUID = tuid(*b"MiniLoudLimiter1");

const fn tuid(bytes: [u8; 16]) -> TUID {
    let mut out = [0 as std::ffi::c_char; 16];
    let mut i = 0;
    while i < 16 {
        out[i] = bytes[i] as std::ffi::c_char;
        i += 1;
    }
    out
}

fn copy_cstr(src: &str, dst: &mut [std::ffi::c_char]) {
    let n = src.len().min(dst.len().saturating_sub(1));
    for (d, s) in dst.iter_mut().zip(src.bytes().take(n)) {
        *d = s as std::ffi::c_char;
    }
    if let Some(end) = dst.get_mut(n) {
        *end = 0;
    }
}

fn copy_wstr(src: &str, dst: &mut [char16]) {
    let mut n = 0;
    let room = dst.len().saturating_sub(1);
    for (d, s) in dst.iter_mut().take(room).zip(src.encode_utf16()) {
        *d = s as char16;
        n += 1;
    }
    if let Some(end) = dst.get_mut(n) {
        *end = 0;
    }
}

unsafe fn read_wstr(ptr: *const char16) -> String {
    let mut len = 0;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr as *const u16, len))
}

// ------------------------------------------------------------------ factory

pub struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory3,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        let info = &mut *info;
        copy_cstr(VENDOR, &mut info.vendor);
        copy_cstr(URL, &mut info.url);
        copy_cstr("", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;
        kResultOk
    }

    unsafe fn countClasses(&self) -> int32 {
        1
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        let info = &mut *info;
        info.cid = CLASS_ID;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstr("Audio Module Class", &mut info.category);
        copy_cstr(NAME, &mut info.name);
        kResultOk
    }

    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        if *(cid as *const TUID) != CLASS_ID {
            return kInvalidArgument;
        }
        let component = ComWrapper::new(Component::new());
        let unknown = component.as_com_ref::<FUnknown>().expect("FUnknown");
        let ptr = unknown.as_ptr();
        ((*(*ptr).vtbl).queryInterface)(ptr, iid as *const TUID, obj)
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        let info = &mut *info;
        info.cid = CLASS_ID;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstr("Audio Module Class", &mut info.category);
        copy_cstr(NAME, &mut info.name);
        info.classFlags = 0;
        copy_cstr("Fx|Dynamics", &mut info.subCategories);
        copy_cstr(VENDOR, &mut info.vendor);
        copy_cstr(VERSION, &mut info.version);
        copy_cstr(CStr::from_ptr(SDKVersionString).to_str().unwrap_or("VST 3.8.0"), &mut info.sdkVersion);
        kResultOk
    }
}

impl IPluginFactory3Trait for Factory {
    unsafe fn getClassInfoUnicode(&self, index: int32, info: *mut PClassInfoW) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        let info = &mut *info;
        info.cid = CLASS_ID;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstr("Audio Module Class", &mut info.category);
        copy_wstr(NAME, &mut info.name);
        info.classFlags = 0;
        copy_cstr("Fx|Dynamics", &mut info.subCategories);
        copy_wstr(VENDOR, &mut info.vendor);
        copy_wstr(VERSION, &mut info.version);
        copy_wstr(CStr::from_ptr(SDKVersionString).to_str().unwrap_or("VST 3.8.0"), &mut info.sdkVersion);
        kResultOk
    }

    unsafe fn setHostContext(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
}

// ------------------------------------------------------------------ component

struct Main {
    sample_rate: f32,
    max_block: usize,
    channels: usize,
    handler: Option<ComPtr<IComponentHandler>>,
    worker: Option<LoudnessWorker>,
}

const TIMED_PARAMS: [ParamId; 4] = [ParamId::Threshold, ParamId::Output, ParamId::Release, ParamId::Bypass];

struct Audio {
    processor: Processor,
    control_targets: [Vec<f32>; 4],
    first_buffer: bool,
}

/// Serialized control history outlives the DSP instance, including inactive flushes.
#[derive(Default)]
struct ControlHistory {
    normalized: [Option<f64>; 4],
    restore_versions: [u64; 4],
    restore_epoch: u64,
}

#[derive(Default)]
struct Processing {
    audio: Option<Audio>,
    controls: ControlHistory,
}

/// The host serializes setState on its UI thread. Audio never waits for that writer.
/// SeqCst orders both snapshot checks and the payload: a changed/odd epoch defers
/// consumption. There is one audio publisher, serialized by the existing guard.
#[derive(Default)]
struct StateRestore {
    epoch: AtomicU64,
    values: [AtomicU64; 4],
    versions: [AtomicU64; 4],
}

impl StateRestore {
    fn load(&self, shared: &Shared, text: &str) {
        let state = StateLoad::parse(text);
        let committed = self.epoch.fetch_add(1, Ordering::SeqCst).wrapping_add(2);
        for (index, id) in TIMED_PARAMS.into_iter().enumerate() {
            let value = state.parameters[id as usize];
            if let Some(value) = value {
                self.values[index].store(f64::from(value).to_bits(), Ordering::SeqCst);
                self.versions[index].store(committed, Ordering::SeqCst);
            }
        }
        // Mark each restored lane before publishing its public value. A token which
        // acquires that setter must also observe this lane's newer version.
        shared.apply_state(&state);
        self.epoch.store(committed, Ordering::SeqCst);
    }

    fn apply(&self, history: &mut ControlHistory) {
        let epoch = self.epoch.load(Ordering::SeqCst);
        if epoch & 1 != 0 || epoch == history.restore_epoch { return; }
        let values: [u64; 4] = std::array::from_fn(|i| self.values[i].load(Ordering::SeqCst));
        let versions: [u64; 4] = std::array::from_fn(|i| self.versions[i].load(Ordering::SeqCst));
        if self.epoch.load(Ordering::SeqCst) != epoch { return; }
        for i in 0..4 {
            if versions[i] != history.restore_versions[i] {
                history.normalized[i] = Some(f64::from_bits(values[i]));
                history.restore_versions[i] = versions[i];
            }
        }
        history.restore_epoch = epoch;
    }

    fn can_publish(&self, index: usize, consumed: u64) -> bool {
        self.versions[index].load(Ordering::SeqCst) == consumed
    }
}

/// Decode one normalized queue into the preallocated parameter lane. Bounds and valid queue
/// ordering are checked here; no queue pointer survives the callback.
unsafe fn fill_curve<const PARAM: usize>(queue: ComRef<'_, IParamValueQueue>, initial: f64, targets: &mut [f32]) -> (f64, bool) {
    let mut previous_offset = -1;
    let mut previous = initial;
    let mut changed = false;
    let def = ParamId::ALL[PARAM].def();
    for i in 0..queue.getPointCount() {
        let (mut offset, mut value) = (0, 0.0_f64);
        if queue.getPoint(i, &mut offset, &mut value) != kResultOk
            || offset <= previous_offset || offset < 0 || offset as usize >= targets.len() || !value.is_finite() { continue; }
        let value = value.clamp(0.0, 1.0);
        let start = (previous_offset + 1) as usize;
        let end = offset as usize;
        if value == previous {
            targets[start..end].fill(def.to_plain(value as f32));
        } else {
            changed = true;
            let slope = (value - previous) / f64::from(offset - previous_offset);
            let intercept = previous - slope * f64::from(previous_offset);
            for (index, target) in targets[start..end].iter_mut().enumerate() {
                let normalized = slope * (start + index) as f64 + intercept;
                *target = def.to_plain(normalized as f32);
            }
        }
        targets[end] = def.to_plain(value as f32);
        previous_offset = offset;
        previous = value;
    }
    targets[(previous_offset + 1) as usize..].fill(def.to_plain(previous as f32));
    (previous, changed)
}

/// Keep the previous boolean state until each event offset. Unlike the continuous
/// lanes, intermediate normalized values do not define a Bypass ramp.
unsafe fn fill_bypass(queue: ComRef<'_, IParamValueQueue>, initial: f64, targets: &mut [f32]) -> (f64, bool) {
    let mut previous_offset = -1;
    let mut previous = ParamId::Bypass.def().to_plain(initial as f32);
    let mut changed = false;
    for i in 0..queue.getPointCount() {
        let (mut offset, mut value) = (0, 0.0_f64);
        if queue.getPoint(i, &mut offset, &mut value) != kResultOk
            || offset <= previous_offset || offset < 0 || offset as usize >= targets.len() || !value.is_finite() { continue; }
        targets[(previous_offset + 1) as usize..offset as usize].fill(previous);
        let value = ParamId::Bypass.def().to_plain(value as f32);
        changed |= value != previous;
        targets[offset as usize] = value;
        previous_offset = offset;
        previous = value;
    }
    targets[(previous_offset + 1) as usize..].fill(previous);
    (f64::from(previous), changed)
}

pub struct Component {
    shared: Arc<Shared>,
    main: Arc<Mutex<Main>>,
    /// Locked by the audio thread in `process`; the host never calls `setActive` or
    /// `setupProcessing` while processing, so that lock is never contended.
    processor: Mutex<Processing>,
    state_restore: StateRestore,
}

unsafe impl Send for Main {}

impl Component {
    fn new() -> Self {
        Self {
            shared: Arc::new(Shared::default()),
            main: Arc::new(Mutex::new(Main { sample_rate: 44100.0, max_block: 1024, channels: 2, handler: None, worker: None })),
            processor: Mutex::new(Processing::default()),
            state_restore: StateRestore::default(),
        }
    }

    fn main(&self) -> std::sync::MutexGuard<'_, Main> {
        self.main.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tells the host about a new latency (main thread only).
    fn check_latency(shared: &Shared, handler: Option<&ComPtr<IComponentHandler>>) {
        if shared.latency_changed() {
            if let Some(handler) = handler {
                shared.report_latency();
                unsafe { handler.restartComponent(RestartFlags_::kLatencyChanged as int32) };
            }
        }
    }
}

impl Class for Component {
    type Interfaces = (IComponent, IAudioProcessor, IProcessContextRequirements, IEditController);
}

impl IPluginBaseTrait for Component {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IComponentTrait for Component {
    unsafe fn getControllerClassId(&self, _class_id: *mut TUID) -> tresult {
        // Single component: the host gets the controller from this object.
        kNotImplemented
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media: MediaType, _dir: BusDirection) -> int32 {
        (media == MediaTypes_::kAudio as MediaType) as int32
    }

    unsafe fn getBusInfo(&self, media: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult {
        if media != MediaTypes_::kAudio as MediaType || index != 0 {
            return kInvalidArgument;
        }
        let bus = &mut *bus;
        bus.mediaType = media;
        bus.direction = dir;
        bus.channelCount = self.main().channels as int32;
        copy_wstr(if dir == BusDirections_::kInput as BusDirection { "Input" } else { "Output" }, &mut bus.name);
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as uint32;
        kResultOk
    }

    unsafe fn getRoutingInfo(&self, _in_info: *mut RoutingInfo, _out_info: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(&self, _media: MediaType, _dir: BusDirection, _index: int32, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        let mut main = self.main();
        let mut processor = self.processor.lock().unwrap_or_else(|e| e.into_inner());
        if state != 0 {
            let worker = LoudnessWorker::start(self.shared.clone());
            for i in 0..4 {
                processor.controls.normalized[i].get_or_insert_with(|| self.shared.params.normalized_f64(TIMED_PARAMS[i]));
            }
            processor.audio = Some(Audio {
                processor: Processor::new(self.shared.clone(), main.sample_rate, main.channels, worker.thread()),
                control_targets: std::array::from_fn(|_| vec![0.0; main.max_block]),
                first_buffer: true,
            });
            main.worker = Some(worker);
        } else {
            processor.audio = None;
            main.worker = None;
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = ComRef::from_raw(state) else { return kResultFalse };
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let mut read: int32 = 0;
            if stream.read(buf.as_mut_ptr().cast(), buf.len() as int32, &mut read) != kResultOk || read <= 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..read as usize]);
        }
        self.state_restore.load(&self.shared, &String::from_utf8_lossy(&bytes));
        let handler = self.main().handler.clone();
        Self::check_latency(&self.shared, handler.as_ref());
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = ComRef::from_raw(state) else { return kResultFalse };
        let text = self.shared.save_state();
        let mut written: int32 = 0;
        if stream.write(text.as_ptr() as *mut c_void, text.len() as int32, &mut written) == kResultOk {
            kResultOk
        } else {
            kResultFalse
        }
    }
}

impl IAudioProcessorTrait for Component {
    unsafe fn setBusArrangements(&self, inputs: *mut SpeakerArrangement, num_ins: int32, outputs: *mut SpeakerArrangement, num_outs: int32) -> tresult {
        if num_ins != 1 || num_outs != 1 {
            return kResultFalse;
        }
        let (input, output) = (*inputs, *outputs);
        let channels = match (input, output) {
            (SpeakerArr::kStereo, SpeakerArr::kStereo) => 2,
            (SpeakerArr::kMono, SpeakerArr::kMono) => 1,
            _ => return kResultFalse,
        };
        self.main().channels = channels;
        kResultTrue
    }

    unsafe fn getBusArrangement(&self, _dir: BusDirection, index: int32, arrangement: *mut SpeakerArrangement) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        *arrangement = if self.main().channels == 1 { SpeakerArr::kMono } else { SpeakerArr::kStereo };
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if size == SymbolicSampleSizes_::kSample32 as int32 { kResultTrue } else { kResultFalse }
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        self.shared.report_latency()
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        let setup = &*setup;
        let mut main = self.main();
        main.sample_rate = setup.sampleRate as f32;
        main.max_block = setup.maxSamplesPerBlock.max(1) as usize;
        self.shared.set_sample_rate(setup.sampleRate as f32);
        kResultOk
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        if state == 0 {
            if let Ok(mut processor) = self.processor.try_lock() {
                if let Some(processor) = processor.audio.as_mut() {
                    processor.processor.reset();
                }
            }
        }
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let data = &*data;
        let mut control_queues = [None, None, None, None];
        // Continuous gain/release curves and discrete Bypass events share audio history.
        if let Some(changes) = ComRef::from_raw(data.inputParameterChanges) {
            for i in 0..changes.getParameterCount() {
                let Some(queue) = ComRef::from_raw(changes.getParameterData(i)) else { continue };
                let (Some(id), count) = (ParamId::from_host_id(queue.getParameterId()), queue.getPointCount()) else { continue };
                if let Some(index) = TIMED_PARAMS.iter().position(|&timed| timed == id) {
                    if count > 0 { control_queues[index] = Some(queue); }
                    continue;
                }
                let (mut offset, mut value) = (0, 0.0);
                if count > 0 && queue.getPoint(count - 1, &mut offset, &mut value) == kResultOk {
                    self.shared.params.set_normalized(id, value as f32);
                }
            }
        }
        let frames = data.numSamples.max(0) as usize;
        if frames == 0 || data.numInputs < 1 || data.numOutputs < 1 || data.inputs.is_null() || data.outputs.is_null() {
            let Ok(mut processing) = self.processor.try_lock() else { return kResultOk };
            let history = &mut processing.controls;
            self.state_restore.apply(history);
            let mut flushed = [None; 4];
            let writebacks: [Option<_>; 4] = std::array::from_fn(|i| control_queues[i].as_ref().map(|_| self.shared.params.begin_audio_writeback(TIMED_PARAMS[i])));
            for (index, queue) in control_queues.into_iter().enumerate() {
                if let Some(queue) = queue {
                    let (mut offset, mut value) = (0, 0.0_f64);
                    let count = queue.getPointCount();
                    if count > 0 && queue.getPoint(count - 1, &mut offset, &mut value) == kResultOk && value.is_finite() {
                        flushed[index] = Some(if TIMED_PARAMS[index] == ParamId::Bypass { f64::from(ParamId::Bypass.def().to_plain(value as f32)) } else { value.clamp(0.0, 1.0) });
                    }
                }
            }
            for (index, (value, token)) in flushed.into_iter().zip(writebacks).enumerate() {
                if let Some(value) = value { history.normalized[index] = Some(value); }
                if self.state_restore.can_publish(index, history.restore_versions[index]) {
                    if let (Some(value), Some(token)) = (value, token) { self.shared.params.publish_audio_endpoint(token, value); }
                }
            }
            return kResultOk;
        }
        let (input, output) = (&*data.inputs, &mut *data.outputs);
        let channels = (output.numChannels.min(input.numChannels).max(0) as usize).min(2);
        let (ins, outs) = (input.__field0.channelBuffers32, output.__field0.channelBuffers32);
        if ins.is_null() || outs.is_null() || channels == 0 {
            return kResultOk;
        }
        let mut slices: [&mut [f32]; 2] = [&mut [], &mut []];
        for (ch, slot) in slices.iter_mut().enumerate().take(channels) {
            let (src, dst) = (*ins.add(ch), *outs.add(ch));
            if src.is_null() || dst.is_null() {
                return kResultOk;
            }
            if src != dst {
                ptr::copy_nonoverlapping(src, dst, frames);
            }
            *slot = std::slice::from_raw_parts_mut(dst, frames);
        }
        output.silenceFlags = 0;
        if let Ok(mut processing) = self.processor.try_lock() {
            let Processing { audio, controls: history } = &mut *processing;
            if let Some(audio) = audio.as_mut() {
                self.state_restore.apply(history);
                // Queued lanes continue from audio history. Unqueued lanes keep the existing
                // direct-editor behavior, including hosts which do not echo editor changes.
                let continuous: [f64; 3] = std::array::from_fn(|i| self.shared.params.normalized_f64(TIMED_PARAMS[i]));
                let mut settings = self.shared.params.settings();
                // Bypass is canonical 0/1; reuse this public snapshot before replacing it
                // with queued history. Continuous antecedents keep full normalized precision.
                let public = [continuous[0], continuous[1], continuous[2], if settings.bypass { 1.0 } else { 0.0 }];
                let initial: [f64; 4] = std::array::from_fn(|i| if control_queues[i].is_some() { history.normalized[i].unwrap_or(public[i]) } else { public[i] });
                settings.threshold_db = ParamId::Threshold.def().to_plain(initial[0] as f32);
                settings.output_db = ParamId::Output.def().to_plain(initial[1] as f32);
                settings.release_ms = ParamId::Release.def().to_plain(initial[2] as f32);
                settings.bypass = initial[3] >= 0.5;
                if control_queues.iter().all(Option::is_none) {
                    audio.processor.process_with_settings(&mut slices[..channels], settings);
                    history.normalized = initial.map(Some);
                    audio.first_buffer = false;
                } else {
                    let [threshold, output, release, bypass] = &mut audio.control_targets;
                    if frames > threshold.len() || frames > output.len() || frames > release.len() || frames > bypass.len() { return kInvalidArgument; }
                    if audio.first_buffer {
                        audio.processor.initialize_control_history(
                            control_queues[0].is_some().then_some(settings.threshold_db),
                            control_queues[1].is_some().then_some(settings.output_db),
                            control_queues[3].is_some().then_some(settings.bypass),
                        );
                    }
                    let writebacks: [Option<_>; 4] = std::array::from_fn(|i| control_queues[i].as_ref().map(|_| self.shared.params.begin_audio_writeback(TIMED_PARAMS[i])));
                    let a = control_queues[0].take().map(|q| fill_curve::<0>(q, initial[0], &mut threshold[..frames]));
                    let b = control_queues[1].take().map(|q| fill_curve::<1>(q, initial[1], &mut output[..frames]));
                    let c = control_queues[2].take().map(|q| fill_curve::<2>(q, initial[2], &mut release[..frames]));
                    let d = control_queues[3].take().map(|q| fill_bypass(q, initial[3], &mut bypass[..frames]));
                    let controls = ControlTargets {
                        threshold_db: a.filter(|&(_, changed)| changed).map(|_| &threshold[..frames]),
                        output_db: b.filter(|&(_, changed)| changed).map(|_| &output[..frames]),
                        release_ms: c.filter(|&(_, changed)| changed).map(|_| &release[..frames]),
                        bypass: d.filter(|&(_, changed)| changed).map(|_| &bypass[..frames]),
                    };
                    if controls.threshold_db.is_some() || controls.output_db.is_some() || controls.release_ms.is_some() || controls.bypass.is_some() {
                        audio.processor.process_control_targets(&mut slices[..channels], settings, controls);
                    } else {
                        audio.processor.process_with_settings(&mut slices[..channels], settings);
                    }
                    audio.first_buffer = false;
                    for (index, (result, token)) in [a, b, c, d].into_iter().zip(writebacks).enumerate() {
                        history.normalized[index] = Some(result.map_or(initial[index], |(last, _)| last));
                        if self.state_restore.can_publish(index, history.restore_versions[index]) {
                            if let (Some((last, _)), Some(token)) = (result, token) { self.shared.params.publish_audio_endpoint(token, last); }
                        }
                    }
                }
            }
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        self.shared.report_latency()
    }
}

impl IProcessContextRequirementsTrait for Component {
    unsafe fn getProcessContextRequirements(&self) -> uint32 {
        0
    }
}

impl IEditControllerTrait for Component {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        // Same object as the component: its state is already loaded.
        kResultOk
    }

    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> int32 {
        ParamId::COUNT as int32
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        let Some(id) = u32::try_from(index).ok().and_then(ParamId::from_host_id) else { return kInvalidArgument };
        let def = id.def();
        let info = &mut *info;
        info.id = id.host_id();
        copy_wstr(def.name, &mut info.title);
        copy_wstr(def.name, &mut info.shortTitle);
        copy_wstr(def.unit, &mut info.units);
        info.stepCount = def.is_bool() as int32;
        info.defaultNormalizedValue = f64::from(def.default_normalized());
        info.unitId = kRootUnitId;
        info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate as int32
            | if id == ParamId::Bypass { ParameterInfo_::ParameterFlags_::kIsBypass as int32 } else { 0 };
        kResultOk
    }

    unsafe fn getParamStringByValue(&self, id: ParamID, value: ParamValue, string: *mut String128) -> tresult {
        let Some(id) = ParamId::from_host_id(id) else { return kInvalidArgument };
        copy_wstr(&id.def().text(value as f32), &mut *string);
        kResultOk
    }

    unsafe fn getParamValueByString(&self, id: ParamID, string: *mut TChar, value: *mut ParamValue) -> tresult {
        let Some(id) = ParamId::from_host_id(id) else { return kInvalidArgument };
        match id.def().parse(&read_wstr(string as *const char16)) {
            Some(v) => {
                *value = f64::from(v);
                kResultOk
            }
            None => kResultFalse,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: ParamID, value: ParamValue) -> ParamValue {
        ParamId::from_host_id(id).map_or(value, |id| f64::from(id.def().to_plain(value as f32)))
    }

    unsafe fn plainParamToNormalized(&self, id: ParamID, plain: ParamValue) -> ParamValue {
        ParamId::from_host_id(id).map_or(plain, |id| f64::from(id.def().to_normalized(plain as f32)))
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        ParamId::from_host_id(id).map_or(0.0, |id| f64::from(self.shared.params.normalized(id)))
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        let Some(id) = ParamId::from_host_id(id) else { return kInvalidArgument };
        if matches!(id, ParamId::Threshold | ParamId::Output | ParamId::Release) {
            self.shared.params.set_normalized_f64(id, value);
        } else {
            self.shared.params.set_normalized(id, value as f32);
        }
        kResultOk
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        self.main().handler = ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        kResultOk
    }

    unsafe fn createView(&self, name: FIDString) -> *mut IPlugView {
        if name.is_null() || CStr::from_ptr(name) != CStr::from_ptr(ViewType::kEditor) {
            return ptr::null_mut();
        }
        let view = ComWrapper::new(View { shared: self.shared.clone(), main: self.main.clone(), state: Mutex::new(ViewState::default()), this: AtomicPtr::default() });
        let ptr = view.to_com_ptr::<IPlugView>().expect("IPlugView").into_raw();
        // Kept without a reference count, only to name ourselves in IPlugFrame::resizeView.
        view.this.store(ptr, Ordering::Relaxed);
        ptr
    }
}

// ------------------------------------------------------------------ view

#[derive(Default)]
struct ViewState {
    editor: Option<Editor>,
    frame: Option<ComPtr<IPlugFrame>>,
    scale: f32,
    /// The host's window the editor lives in (an HWND), kept to reopen the editor at a new scale.
    parent: usize,
}

unsafe impl Send for ViewState {}

pub struct View {
    shared: Arc<Shared>,
    main: Arc<Mutex<Main>>,
    state: Mutex<ViewState>,
    this: AtomicPtr<IPlugView>,
}

impl View {
    fn state(&self) -> std::sync::MutexGuard<'_, ViewState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn scale(&self) -> f32 {
        let s = self.state().scale;
        if s > 0.0 { s } else { 1.0 }
    }

    /// Opens the editor in `parent` at the current scale.
    fn open_editor(&self, parent: *mut c_void) -> Option<Editor> {
        let handler = self.main.lock().ok().and_then(|m| m.handler.clone());
        let scale = self.scale();
        let frame = self.state().frame.clone();
        let host = Vst3Host { shared: self.shared.clone(), handler, frame, view: self.this.load(Ordering::Relaxed), scale };
        Editor::open(parent, self.shared.clone(), Box::new(host), scale)
    }
}

/// The editor's link to a VST3 host (lives on the UI thread).
struct Vst3Host {
    shared: Arc<Shared>,
    handler: Option<ComPtr<IComponentHandler>>,
    frame: Option<ComPtr<IPlugFrame>>,
    view: *mut IPlugView,
    scale: f32,
}

impl EditorHost for Vst3Host {
    fn begin_edit(&self, id: ParamId) {
        if let Some(h) = &self.handler {
            unsafe { h.beginEdit(id.host_id()) };
        }
    }

    fn perform_edit(&self, id: ParamId, normalized: f32) {
        if let Some(h) = &self.handler {
            unsafe { h.performEdit(id.host_id(), f64::from(normalized)) };
        }
        if id == ParamId::Lookahead {
            Component::check_latency(&self.shared, self.handler.as_ref());
        }
    }

    fn end_edit(&self, id: ParamId) {
        if let Some(h) = &self.handler {
            unsafe { h.endEdit(id.host_id()) };
        }
    }

    fn request_resize(&self, width: u32, height: u32) -> bool {
        let Some(frame) = &self.frame else { return false };
        let (w, h) = gui::physical((width, height), self.scale);
        let mut rect = ViewRect { left: 0, top: 0, right: w as int32, bottom: h as int32 };
        unsafe { frame.resizeView(self.view, &mut rect) == kResultOk }
    }
}

impl Class for View {
    type Interfaces = (IPlugView, IPlugViewContentScaleSupport);
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, kind: FIDString) -> tresult {
        if !kind.is_null() && CStr::from_ptr(kind) == CStr::from_ptr(kPlatformTypeHWND) { kResultTrue } else { kResultFalse }
    }

    unsafe fn attached(&self, parent: *mut c_void, kind: FIDString) -> tresult {
        if self.isPlatformTypeSupported(kind) != kResultTrue || parent.is_null() {
            return kResultFalse;
        }
        self.state().parent = parent as usize;
        let Some(editor) = self.open_editor(parent) else { return kResultFalse };
        self.state().editor = Some(editor);
        kResultOk
    }

    unsafe fn removed(&self) -> tresult {
        let editor = self.state().editor.take();
        drop(editor);
        kResultOk
    }

    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        if size.is_null() {
            return kResultFalse;
        }
        let (w, h) = gui::physical(gui::constrain(self.shared.editor.size()), self.scale());
        *size = ViewRect { left: 0, top: 0, right: w as int32, bottom: h as int32 };
        kResultOk
    }

    unsafe fn onSize(&self, new_size: *mut ViewRect) -> tresult {
        if new_size.is_null() {
            return kResultFalse;
        }
        let r = &*new_size;
        let physical = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        let scale = self.scale();
        match &self.state().editor {
            Some(editor) => editor.set_size(physical),
            None => self.shared.editor.set_size(gui::constrain(gui::logical(physical, scale))),
        }
        kResultOk
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        self.state().frame = ComRef::from_raw(frame).map(|f| f.to_com_ptr());
        kResultOk
    }

    unsafe fn canResize(&self) -> tresult {
        kResultTrue
    }

    unsafe fn checkSizeConstraint(&self, rect: *mut ViewRect) -> tresult {
        if rect.is_null() {
            return kResultFalse;
        }
        let r = &mut *rect;
        let scale = self.scale();
        let physical = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
        let (w, h) = gui::physical(gui::constrain(gui::logical(physical, scale)), scale);
        r.right = r.left + w as int32;
        r.bottom = r.top + h as int32;
        kResultTrue
    }
}

impl IPlugViewContentScaleSupportTrait for View {
    unsafe fn setContentScaleFactor(&self, factor: IPlugViewContentScaleSupport_::ScaleFactor) -> tresult {
        let factor = if factor > 0.0 { factor } else { 1.0 };
        let old = {
            let mut state = self.state();
            if (state.scale - factor).abs() < 1e-3 {
                return kResultOk;
            }
            state.scale = factor;
            state.editor.take()
        };
        // The window moved to a monitor with another scale. The editor's scale is fixed when it opens,
        // so reopen it at the new scale and ask the host for the matching size.
        if let Some(old) = old {
            drop(old);
            let parent = self.state().parent as *mut c_void;
            let Some(editor) = self.open_editor(parent) else { return kResultFalse };
            self.state().editor = Some(editor);
            let frame = self.state().frame.clone();
            if let Some(frame) = frame {
                let (w, h) = gui::physical(gui::constrain(self.shared.editor.size()), factor);
                let mut rect = ViewRect { left: 0, top: 0, right: w as int32, bottom: h as int32 };
                frame.resizeView(self.this.load(Ordering::Relaxed), &mut rect);
            }
        }
        kResultOk
    }
}

/// The factory object handed to the host by `GetPluginFactory`.
pub fn factory() -> *mut c_void {
    ComWrapper::new(Factory).to_com_ptr::<IPluginFactory>().expect("IPluginFactory").into_raw().cast()
}
