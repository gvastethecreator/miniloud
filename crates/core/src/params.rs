//! MiniLoud's parameters: definitions, lock-free storage, text, and the saved state.
//!
//! Every value is stored normalized (0..1) in an atomic, so the host, the editor and the audio
//! thread can all read and write it without locks. Hosts and the editor see the same numbers.

use std::sync::atomic::{AtomicU64, Ordering};

pub use miniloud_dsp::{Preset, PRESETS};
use miniloud_dsp::{Settings, GUARD_OFF_DB, MAX_LOOKAHEAD_MS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamId {
    Threshold,
    Output,
    Release,
    Lookahead,
    TruePeak,
    Adaptive,
    MaxReduction,
    Bypass,
}

impl ParamId {
    pub const ALL: [ParamId; 8] = [
        ParamId::Threshold,
        ParamId::Output,
        ParamId::Release,
        ParamId::Lookahead,
        ParamId::TruePeak,
        ParamId::Adaptive,
        ParamId::MaxReduction,
        ParamId::Bypass,
    ];
    pub const COUNT: usize = Self::ALL.len();

    /// The id hosts store in projects and automation. Never change these numbers.
    pub fn host_id(self) -> u32 {
        self as u32
    }

    pub fn from_host_id(id: u32) -> Option<ParamId> {
        Self::ALL.get(id as usize).copied()
    }

    pub fn def(self) -> &'static ParamDef {
        &DEFS[self as usize]
    }
}

pub enum Kind {
    /// Plain value = min + (max - min) * normalized^(1 / skew).
    /// `off`: at or above this plain value the parameter reads "Off".
    Float { min: f32, max: f32, skew: f32, decimals: usize, off: Option<f32> },
    Bool,
}

pub struct ParamDef {
    /// Key in the saved state.
    pub key: &'static str,
    pub name: &'static str,
    /// Unit shown next to the value; empty for switches.
    pub unit: &'static str,
    pub kind: Kind,
    pub default: f32,
}

// `Settings::default()` is not const, so these defaults repeat it; `defaults_match_the_dsp` checks them.
static DEFS: [ParamDef; ParamId::COUNT] = [
    ParamDef { key: "threshold", name: "Threshold", unit: "dB", kind: Kind::Float { min: -30.0, max: 0.0, skew: 1.0, decimals: 2, off: None }, default: 0.0 },
    ParamDef { key: "output", name: "Output", unit: "dB", kind: Kind::Float { min: -30.0, max: 0.0, skew: 1.0, decimals: 2, off: None }, default: -1.0 },
    ParamDef { key: "release", name: "Release", unit: "ms", kind: Kind::Float { min: 1.0, max: 1000.0, skew: 0.25, decimals: 1, off: None }, default: 2.0 },
    ParamDef { key: "lookahead", name: "Lookahead", unit: "ms", kind: Kind::Float { min: 0.5, max: MAX_LOOKAHEAD_MS, skew: 1.0, decimals: 2, off: None }, default: 0.75 },
    ParamDef { key: "true_peak", name: "True Peak", unit: "", kind: Kind::Bool, default: 1.0 },
    ParamDef { key: "adaptive", name: "Adaptive Release", unit: "", kind: Kind::Bool, default: 1.0 },
    ParamDef { key: "max_reduction", name: "Max Reduction", unit: "dB", kind: Kind::Float { min: 3.0, max: GUARD_OFF_DB, skew: 1.0, decimals: 1, off: Some(GUARD_OFF_DB) }, default: GUARD_OFF_DB },
    ParamDef { key: "bypass", name: "Bypass", unit: "", kind: Kind::Bool, default: 0.0 },
];

impl ParamDef {
    pub fn is_bool(&self) -> bool {
        matches!(self.kind, Kind::Bool)
    }

    pub fn to_plain(&self, normalized: f32) -> f32 {
        let n = normalized.clamp(0.0, 1.0);
        match self.kind {
            Kind::Float { min, max, skew, .. } if skew == 0.25 => {
                let square = f64::from(n) * f64::from(n);
                (f64::from(min) + f64::from(max - min) * (square * square)) as f32
            }
            Kind::Float { min, max, skew, .. } => min + (max - min) * n.powf(1.0 / skew),
            Kind::Bool => (n >= 0.5) as u8 as f32,
        }
    }

    pub fn to_normalized(&self, plain: f32) -> f32 {
        match self.kind {
            Kind::Float { min, max, skew, .. } => ((plain - min) / (max - min)).clamp(0.0, 1.0).powf(skew),
            Kind::Bool => (plain >= 0.5) as u8 as f32,
        }
    }

    pub fn default_normalized(&self) -> f32 {
        self.to_normalized(self.default)
    }

    /// True when the value reads "Off" (a float with an off position there).
    pub fn is_off(&self, normalized: f32) -> bool {
        matches!(self.kind, Kind::Float { off: Some(off), .. } if self.to_plain(normalized) >= off - 1e-3)
    }

    /// The value without its unit ("-6.00", "On", "Off").
    pub fn text(&self, normalized: f32) -> String {
        let plain = self.to_plain(normalized);
        match self.kind {
            Kind::Float { .. } if self.is_off(normalized) => "Off".to_owned(),
            Kind::Float { decimals, .. } => format!("{plain:.decimals$}"),
            Kind::Bool => (if plain >= 0.5 { "On" } else { "Off" }).to_owned(),
        }
    }

    /// The value with its unit, for hosts without a separate unit field.
    pub fn text_with_unit(&self, normalized: f32) -> String {
        let text = self.text(normalized);
        if self.unit.is_empty() || self.is_off(normalized) { text } else { format!("{text} {}", self.unit) }
    }

    /// Parses what a user typed into a host field; accepts a trailing unit and on/off words.
    pub fn parse(&self, text: &str) -> Option<f32> {
        let t = text.trim().trim_end_matches(self.unit).trim().replace('\u{2212}', "-");
        match self.kind {
            Kind::Float { off: Some(off), .. } if t.eq_ignore_ascii_case("off") => Some(self.to_normalized(off)),
            Kind::Float { .. } => t.parse::<f32>().ok().map(|v| self.to_normalized(v)),
            Kind::Bool => match t.to_ascii_lowercase().as_str() {
                "on" | "1" | "true" => Some(1.0),
                "off" | "0" | "false" => Some(0.0),
                _ => None,
            },
        }
    }
}

/// The parameters a preset sets, as normalized values.
pub fn preset_values(preset: &Preset) -> [(ParamId, f32); 5] {
    let n = |id: ParamId, plain: f32| (id, id.def().to_normalized(plain));
    [
        n(ParamId::Output, preset.output_db),
        n(ParamId::Release, preset.release_ms),
        n(ParamId::Lookahead, preset.lookahead_ms),
        n(ParamId::TruePeak, preset.true_peak as u8 as f32),
        n(ParamId::Adaptive, preset.adaptive as u8 as f32),
    ]
}

/// All normalized values, in `ParamId::ALL` order (undo steps, A/B slots, user presets).
pub type Values = [f32; ParamId::COUNT];

/// Accepted normalized values from one saved state. Missing keys stay absent.
pub struct StateLoad {
    pub parameters: [Option<f32>; ParamId::COUNT],
    pub editor_size: Option<(u32, u32)>,
}

impl StateLoad {
    pub fn parse(text: &str) -> StateLoad {
        let mut editor = None;
        let mut parameters = [None; ParamId::COUNT];
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            if key == "editor" {
                editor = value.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                continue;
            }
            let (Some(id), Ok(plain)) = (ParamId::ALL.into_iter().find(|id| id.def().key == key), value.parse::<f32>()) else { continue };
            let normalized = id.def().to_normalized(plain);
            if normalized.is_nan() { continue; }
            parameters[id as usize] = Some(normalized);
        }
        StateLoad { parameters, editor_size: editor }
    }
}

// Finite normalized f64 values in [0, 1] leave bit 62 unused, including -0.
// Every external write marks the same atomic word, including writes of the same value.
const EDIT_MARK: u64 = 1 << 62;

/// A single audio callback's publication token. There must be one audio writer.
pub struct AudioWriteback {
    id: ParamId,
    expected: u64,
}

fn normalized_bits(id: ParamId, normalized: f64) -> Option<u64> {
    if normalized.is_nan() { return None; }
    let def = id.def();
    let value = if def.is_bool() { f64::from(def.to_normalized(normalized as f32)) } else { normalized.clamp(0.0, 1.0) };
    Some(value.to_bits())
}

/// Current normalized values, shared by host, editor and audio thread.
pub struct Params {
    values: [AtomicU64; ParamId::COUNT],
}

impl Default for Params {
    fn default() -> Self {
        Self { values: std::array::from_fn(|i| AtomicU64::new(f64::from(DEFS[i].default_normalized()).to_bits())) }
    }
}

impl Params {
    pub fn normalized(&self, id: ParamId) -> f32 {
        self.normalized_f64(id) as f32
    }

    /// Preserve the host curve's normalized endpoint until conversion to DSP precision.
    pub fn normalized_f64(&self, id: ParamId) -> f64 {
        f64::from_bits(self.values[id as usize].load(Ordering::Relaxed) & !EDIT_MARK)
    }

    pub fn set_normalized_f64(&self, id: ParamId, normalized: f64) {
        if let Some(bits) = normalized_bits(id, normalized) {
            self.values[id as usize].store(bits | EDIT_MARK, Ordering::Release);
        }
    }

    pub fn set_normalized(&self, id: ParamId, normalized: f32) {
        self.set_normalized_f64(id, f64::from(normalized));
    }

    /// Capture immediately before reading a queued lane. Later edits must survive publication.
    pub fn begin_audio_writeback(&self, id: ParamId) -> AudioWriteback {
        let slot = &self.values[id as usize];
        let observed = slot.load(Ordering::Acquire);
        // A clean word needs no acknowledgement. Any later external write marks it.
        let expected = if observed & EDIT_MARK == 0 { observed } else { slot.fetch_and(!EDIT_MARK, Ordering::AcqRel) & !EDIT_MARK };
        AudioWriteback { id, expected }
    }

    /// Try once. An intervening external write, even A -> B -> A, prevents publication.
    pub fn publish_audio_endpoint(&self, token: AudioWriteback, normalized: f64) -> bool {
        let Some(bits) = normalized_bits(token.id, normalized) else { return false; };
        self.values[token.id as usize].compare_exchange(token.expected, bits, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    }

    pub fn plain(&self, id: ParamId) -> f32 {
        id.def().to_plain(self.normalized(id))
    }

    pub fn on(&self, id: ParamId) -> bool {
        self.plain(id) >= 0.5
    }

    pub fn settings(&self) -> Settings {
        Settings {
            threshold_db: self.plain(ParamId::Threshold),
            output_db: self.plain(ParamId::Output),
            release_ms: self.plain(ParamId::Release),
            lookahead_ms: self.plain(ParamId::Lookahead),
            true_peak: self.on(ParamId::TruePeak),
            adaptive_release: self.on(ParamId::Adaptive),
            max_reduction_db: self.plain(ParamId::MaxReduction),
            bypass: self.on(ParamId::Bypass),
            delta: false,
            level_match: false,
        }
    }

    pub fn values(&self) -> Values {
        std::array::from_fn(|i| self.normalized(ParamId::ALL[i]))
    }

    /// The values a saved text describes (missing keys keep their defaults).
    pub fn values_from_text(text: &str) -> Values {
        let params = Params::default();
        params.load(text);
        params.values()
    }

    /// The preset the current values match, if any (drive is not part of presets).
    pub fn preset(&self) -> Option<usize> {
        PRESETS.iter().position(|p| preset_values(p).iter().all(|&(id, v)| (self.normalized(id) - v).abs() < 1e-4))
    }

    /// The saved state: one `key=value` line per parameter (plain values), then the editor size.
    pub fn save(&self, editor_size: (u32, u32)) -> String {
        let mut out = String::from("miniloud 1\n");
        for id in ParamId::ALL {
            out.push_str(&format!("{}={}\n", id.def().key, self.plain(id)));
        }
        out.push_str(&format!("editor={}x{}\n", editor_size.0, editor_size.1));
        out
    }

    /// Applies one parsed state; absent values keep their current value.
    pub fn apply_state(&self, state: &StateLoad) {
        for (id, value) in ParamId::ALL.into_iter().zip(state.parameters) {
            if let Some(value) = value { self.set_normalized(id, value); }
        }
    }

    pub fn load(&self, text: &str) -> StateLoad {
        let state = StateLoad::parse(text);
        self.apply_state(&state);
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_dsp() {
        let d = Settings::default();
        let expected = [d.threshold_db, d.output_db, d.release_ms, d.lookahead_ms, d.true_peak as u8 as f32, d.adaptive_release as u8 as f32, d.max_reduction_db, d.bypass as u8 as f32];
        for (id, want) in ParamId::ALL.into_iter().zip(expected) {
            assert_eq!(id.def().default, want, "{id:?}");
        }
    }

    #[test]
    fn first_preset_is_the_default() {
        assert_eq!(Params::default().preset(), Some(0));
    }

    #[test]
    fn audio_writeback_preserves_later_edits() {
        let params = Params::default();
        let id = ParamId::Output;
        let a = 0.9328830083565459_f64;
        for value in [-0.0, 0.0, f64::from_bits(1), f64::MIN_POSITIVE, a, 1.0] {
            params.set_normalized_f64(id, value);
            assert_eq!(params.normalized_f64(id).to_bits(), value.to_bits());
        }
        for restore in [false, true] {
            params.set_normalized_f64(id, a);
            let token = params.begin_audio_writeback(id);
            params.set_normalized_f64(id, 0.4);
            if restore { params.set_normalized_f64(id, a); }
            assert!(!params.publish_audio_endpoint(token, 0.9257520891364902));
            assert_eq!(params.normalized_f64(id), if restore { a } else { 0.4 });
        }
        let token = params.begin_audio_writeback(id);
        params.set_normalized_f64(id, a);
        assert!(!params.publish_audio_endpoint(token, 0.2));
        let token = params.begin_audio_writeback(id);
        assert!(params.publish_audio_endpoint(token, 0.8));
        params.set_normalized_f64(id, a);
        params.set_normalized_f64(id, f64::NAN);
        params.set_normalized(id, f32::NAN);
        assert_eq!(params.normalized_f64(id), a);
        let token = params.begin_audio_writeback(id);
        assert!(!params.publish_audio_endpoint(token, f64::NAN));
        assert_eq!(params.normalized_f64(id), a);
    }

    #[test]
    fn state_round_trips() {
        let a = Params::default();
        a.set_normalized(ParamId::Threshold, 0.4);
        a.set_normalized(ParamId::Release, 0.7);
        a.set_normalized(ParamId::TruePeak, 0.0);
        let text = a.save((900, 640));
        let b = Params::default();
        let loaded = b.load(&text);
        assert_eq!(loaded.editor_size, Some((900, 640)));
        for id in ParamId::ALL { assert_eq!(loaded.parameters[id as usize], Some(b.normalized(id))); }
        for id in ParamId::ALL {
            assert!((a.plain(id) - b.plain(id)).abs() < 1e-4, "{id:?}");
        }
        let patch = b.load("miniloud 1\noutput=-12\noutput=no\noutput=NaN\nunknown=1\noutput=-18\neditor=800x600\n");
        assert_eq!(patch.editor_size, Some((800, 600)));
        for id in ParamId::ALL {
            assert_eq!(patch.parameters[id as usize], if id == ParamId::Output { Some(0.4) } else { None });
        }
        assert_eq!(b.normalized(ParamId::Output), 0.4);
        assert_eq!(ParamId::Release.def().parse("250 ms").map(|n| ParamId::Release.def().to_plain(n).round()), Some(250.0));
    }
}
