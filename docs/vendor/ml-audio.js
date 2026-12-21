/* MINILOUD page: one audio player for the whole page, and everything that listens to it.
 *
 * - The player: two versions of each demo excerpt (original, MINILOUD) start together and loop
 *   in sync. Switching crossfades between them. Audio loads only on a click.
 * - The hero mascot (crates/ui/src/editor.rs, `Mascot`): still and neutral in silence; with sound
 *   it bounces on the beat, found in the real output (Web Audio analyser), from a fixed base, while
 *   the gain reduction flows into its ear as a white line.
 * - The plugin window and the VirtualDJ skin: meters from the measured frames of the file that is
 *   playing (assets/demo/<slug>.json, tools/demo_audio.py), with the editor's meter ballistics.
 *   The power icon switches recordings. The other controls illustrate the editor.
 */

const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
const configEl = document.querySelector("[data-ml-config]");
const config = configEl ? JSON.parse(configEl.textContent) : null;

const MINUS = "−";
const METER_SCALE = [[-60, 0], [-24, 0.42], [-12, 0.6], [0, 1]];
const PEAK_HOLD_S = 1.5;
const METER_FALL_DB_PER_S = 20;
const TRACE_FRAMES = 288;
const TRACE_RANGES_DB = [12, 18, 24, 36];
const TRACE_FALL_DB_PER_S = 12;

const clamp = (v, lo, hi) => Math.min(Math.max(v, lo), hi);

function signed(v, decimals = 1, plus = false) {
  const x = Math.abs(v) < 0.5 * 10 ** -decimals ? 0 : v;
  const text = Math.abs(x).toFixed(decimals);
  if (x < 0) return MINUS + text;
  return plus && x > 0 ? `+${text}` : text;
}
const fmtLufs = (v) => (Number.isFinite(v) && v > -70 ? signed(v, 1) : `${MINUS}${MINUS}.${MINUS}`);
const fmtPeak = (v) => (v > -100 ? signed(v, 1) : `${MINUS}∞`);
const fmtTime = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;

function meterFraction(db) {
  if (db <= METER_SCALE[0][0]) return 0;
  for (let i = 1; i < METER_SCALE.length; i++) {
    const [d1, f1] = METER_SCALE[i];
    const [d0, f0] = METER_SCALE[i - 1];
    if (db <= d1) return f0 + ((f1 - f0) * (db - d0)) / (d1 - d0);
  }
  return 1;
}

/** editor.rs `Bar`: rise instantly, fall at the meter rate, hold the peak for 1.5 s. */
class Bar {
  constructor(floor) {
    this.floor = floor;
    this.reset();
  }
  reset(value = this.floor, peak = value) {
    this.value = value;
    this.peak = peak;
    this.age = 0;
  }
  update(input, dt, fall = METER_FALL_DB_PER_S) {
    this.value = Math.max(input, this.value - fall * dt);
    if (input >= this.peak || this.age > PEAK_HOLD_S) {
      this.peak = Math.max(input, this.value);
      this.age = 0;
    } else {
      this.age += dt;
    }
  }
}

// ------------------------------------------------------------------ state

const state = {
  // Auto A/B: after Play, each song plays as Original, then with MINILOUD, then the next song.
  auto: true,
  track: 0,
  mode: "original",
  playing: false,
  loading: false,
  error: false,
  preset: 0,
};
const subscribers = new Set();
const emit = () => subscribers.forEach((fn) => fn(state));
const track = () => config.tracks[state.track];

// ------------------------------------------------------------------ audio

let ctx = null;
let analyser = null;
let gains = null;
let sources = null;
let startedAt = 0;
let offset = 0;
const loaded = new Map();
let wave = null;

async function ensureContext() {
  if (ctx) return;
  const Ctx = window.AudioContext || window.webkitAudioContext;
  ctx = new Ctx();
  const master = ctx.createGain();
  analyser = ctx.createAnalyser();
  analyser.fftSize = 2048;
  wave = new Float32Array(analyser.fftSize);
  master.connect(analyser);
  analyser.connect(ctx.destination);
  gains = { original: ctx.createGain(), miniloud: ctx.createGain() };
  gains.original.connect(master);
  gains.miniloud.connect(master);
  applyGains(true);
}

async function loadTrack(index) {
  if (loaded.has(index)) return loaded.get(index);
  const t = config.tracks[index];
  const promise = (async () => {
    const get = async (url, kind) => {
      const response = await fetch(url);
      if (!response.ok) throw new Error(`${url}: ${response.status}`);
      return kind === "json" ? response.json() : response.arrayBuffer();
    };
    const [a, b, frames] = await Promise.all([get(t.original), get(t.miniloud), get(t.meters, "json")]);
    const [original, miniloud] = await Promise.all([ctx.decodeAudioData(a), ctx.decodeAudioData(b)]);
    return { original, miniloud, frames, duration: Math.min(original.duration, miniloud.duration) };
  })();
  loaded.set(index, promise);
  promise.catch(() => loaded.delete(index));
  return promise;
}

function targetGains() {
  return state.mode === "original" ? { original: 1, miniloud: 0 } : { original: 0, miniloud: 1 };
}

function applyGains(now = false) {
  if (!gains) return;
  const target = targetGains();
  for (const key of ["original", "miniloud"]) {
    const param = gains[key].gain;
    param.cancelScheduledValues(ctx.currentTime);
    if (now) param.setValueAtTime(target[key], ctx.currentTime);
    else param.setTargetAtTime(target[key], ctx.currentTime, 0.015);
  }
}

function duration() {
  return track().duration;
}

function position() {
  if (!state.playing || !ctx) return offset;
  const d = current?.duration || duration();
  // Just after a start, the sources begin a few ms ahead: hold at the start offset until then.
  return (Math.max(ctx.currentTime - startedAt, 0) % d + d) % d;
}

let current = null;

function startSources(at) {
  const when = ctx.currentTime + 0.04;
  sources = ["original", "miniloud"].map((key) => {
    const node = ctx.createBufferSource();
    node.buffer = current[key];
    node.loop = true;
    node.loopEnd = current.duration;
    node.connect(gains[key]);
    node.start(when, at);
    return node;
  });
  startedAt = when - at;
  lastPosition = at;
}

function stopSources() {
  if (!sources) return;
  for (const node of sources) {
    try {
      node.stop();
    } catch {}
    node.disconnect();
  }
  sources = null;
}

async function play() {
  if (state.playing || state.loading) return;
  state.loading = true;
  state.error = false;
  emit();
  try {
    await ensureContext();
    if (ctx.state === "suspended") await ctx.resume();
    // Keep one play request alive if the listener changes songs during loading.
    while (!current) {
      const index = state.track;
      try {
        const data = await loadTrack(index);
        if (index === state.track) current = data;
      } catch (error) {
        if (index === state.track) throw error;
      }
    }
    resetMeters(true);
    startSources(offset % current.duration);
    state.playing = true;
  } catch (error) {
    console.error("[miniloud] audio", error);
    state.error = true;
  } finally {
    state.loading = false;
    emit();
    loop();
  }
}

function pause() {
  if (!state.playing) return;
  offset = position();
  stopSources();
  state.playing = false;
  emit();
}

function seek(seconds) {
  offset = clamp(seconds, 0, duration() - 0.05);
  if (state.playing) {
    stopSources();
    startSources(offset);
    resetMeters(false);
  }
  emit();
}

/** Any change the visitor makes by hand ends the automatic sequence. */
function byHand() {
  if (!state.auto) return;
  state.auto = false;
  emit();
}

/** The song came round to its start: the next step of Auto A/B. */
function autoStep() {
  if (state.mode === "original") {
    setMode("miniloud");
    return;
  }
  const next = (state.track + 1) % config.tracks.length;
  setMode("original");
  setTrack(next);
}

async function setTrack(index) {
  if (index === state.track) return;
  const wasPlaying = state.playing;
  if (wasPlaying) pause();
  state.track = index;
  state.error = false;
  // A song brings its own settings: Balanced, the drive it was processed with, the rest default.
  state.preset = 0;
  offset = 0;
  current = null;
  primeStill();
  emit();
  if (wasPlaying) await play();
}

function setMode(mode) {
  if (mode === state.mode) return;
  state.mode = mode;
  applyGains();
  emit();
}

/** Peak (dBFS) of what is playing now, from the analyser. */
function outputPeakDb() {
  if (!analyser || !state.playing) return -120;
  analyser.getFloatTimeDomainData(wave);
  let peak = 0;
  for (let i = 0; i < wave.length; i++) peak = Math.max(peak, Math.abs(wave[i]));
  return peak > 1e-6 ? 20 * Math.log10(peak) : -120;
}

// ------------------------------------------------------------------ meters (editor.rs)

const meters = {
  input: [new Bar(-60), new Bar(-60)],
  output: [new Bar(-60), new Bar(-60)],
  reduction: new Bar(0),
  truePeak: new Bar(-120),
  loudness: new Bar(-60),
  trace: new Array(TRACE_FRAMES).fill(0),
  shortTerm: -Infinity,
  integrated: -Infinity,
  vdjLevel: -60,
  lastFrame: -1,
};

function resetMeters(clear) {
  meters.lastFrame = -1;
  if (!clear) return;
  meters.input.forEach((b) => b.reset());
  meters.output.forEach((b) => b.reset());
  meters.reduction.reset();
  meters.truePeak.reset();
  meters.loudness.reset();
  meters.trace.fill(0);
  meters.shortTerm = -Infinity;
  meters.integrated = -Infinity;
}

/** One measured frame of the playing file, as the plugin would read it. */
function feedFrame(frames, i, dt) {
  const on = state.mode === "miniloud";
  const f = (series) => series[i] / 10;
  for (let ch = 0; ch < 2; ch++) {
    meters.input[ch].update(f(frames.in[ch]), dt);
    meters.output[ch].update(f(on ? frames.out[ch] : frames.in[ch]), dt);
  }
  let reduction = on ? f(frames.gr) : 0;
  if (reduction < 0.05) reduction = 0;
  meters.reduction.update(reduction, dt);
  const last = meters.trace[meters.trace.length - 1];
  meters.trace.shift();
  meters.trace.push(Math.max(reduction, last - TRACE_FALL_DB_PER_S * dt));
  const samplePeak = Math.max(meters.output[0].value, meters.output[1].value);
  meters.truePeak.update(Math.max(f(on ? frames.tp.on : frames.tp.off), samplePeak), dt);
  meters.loudness.update(f(on ? frames.mom.on : frames.mom.off), dt);
  meters.shortTerm = f(on ? frames.st.on : frames.st.off);
  meters.integrated = f(on ? frames.int.on : frames.int.off);
  const level = Math.max(f(on ? frames.out[0] : frames.in[0]), f(on ? frames.out[1] : frames.in[1]));
  meters.vdjLevel = Math.max(level, meters.vdjLevel - METER_FALL_DB_PER_S * dt);
  return reduction;
}

/** The meters of one moment of the current track, shown before playback (a poster frame). */
function primeStill() {
  const s = track().still;
  meters.input.forEach((b, ch) => b.reset(s.in[ch], s.inPeak[ch]));
  meters.output.forEach((b, ch) => b.reset(s.out[ch], s.outPeak[ch]));
  meters.reduction.reset(s.trace[s.trace.length - 1], s.reduction);
  meters.truePeak.reset(s.truePeak, s.truePeak);
  meters.loudness.reset(s.momentary, s.momentaryPeak);
  const trace = s.trace.map((v) => v / 10);
  let prev = 0;
  meters.trace = new Array(TRACE_FRAMES - trace.length).fill(0).concat(trace).map((v) => (prev = Math.max(v, prev - TRACE_FALL_DB_PER_S / 48)));
  meters.shortTerm = s.shortTerm;
  meters.integrated = s.integrated;
  meters.vdjLevel = Math.max(s.out[0], s.out[1]);
  meters.lastFrame = -1;
}

// ------------------------------------------------------------------ the plugin window

function pluginView(root) {
  const svg = root.querySelector("svg");
  const q = (sel) => svg.querySelector(sel);
  const bar = (key) => [...svg.querySelectorAll(`[data-bar="${key}"] [data-zone]`)];
  const value = (sel) => q(`${sel} [data-value]`);
  const x0 = 474;
  const x1 = 626;
  const meterX = (db) => x0 + (x1 - x0) * meterFraction(db);
  const momX = (db) => 32 + (212 - 32) * clamp((db + 36) / 36, 0, 1);
  const levelZones = [-12, -6, -1, 0];
  const momentaryZones = [-18, -12, -8, 0];

  function zoned(rects, bounds, lo, v, xOf) {
    let from = lo;
    rects.forEach((rect, i) => {
      const to = Math.min(v, bounds[i]);
      const a = xOf(from);
      const w = to > from ? xOf(to) - a : 0;
      rect.setAttribute("x", a.toFixed(2));
      rect.setAttribute("width", Math.max(0, w).toFixed(2));
      from = Math.max(from, bounds[i]);
    });
  }

  function tick(line, db, visible, xOf) {
    const x = visible ? xOf(db).toFixed(2) : -10;
    line.setAttribute("x1", x);
    line.setAttribute("x2", x);
  }

  const el = {
    shortTerm: q("[data-short-term]"),
    momentary: bar("momentary"),
    momentaryPeak: q('[data-peak="momentary"]'),
    integrated: value('[data-stat="integrated"]'),
    peak: value('[data-stat="peak"]'),
    peakText: q('[data-stat="peak"]'),
    plr: value('[data-stat="plr"]'),
    in: [bar("in-0"), bar("in-1")],
    out: [bar("out-0"), bar("out-1")],
    inPeaks: [q('[data-peak="in-0"]'), q('[data-peak="in-1"]')],
    outPeaks: [q('[data-peak="out-0"]'), q('[data-peak="out-1"]')],
    inLevel: q('[data-level="in"]'),
    outLevel: q('[data-level="out"]'),
    reduction: value("[data-reduction]"),
    trace: q("[data-trace]"),
    traceFill: q("[data-trace-fill]"),
    traceDot: q("[data-trace-dot]"),
    gridLabels: [...svg.querySelectorAll("[data-grid-label]")],
    power: q("[data-power]"),
    match: q('[data-check="match"]'),
    presetName: q("[data-preset-name]"),
    driveValue: value('[data-fader-value="drive"]'),
  };
  let lastRange = 12;

  function draw() {
    el.shortTerm.textContent = fmtLufs(meters.shortTerm);
    zoned(el.momentary, momentaryZones, -36, meters.loudness.value, momX);
    tick(el.momentaryPeak, meters.loudness.peak, meters.loudness.peak > -36, momX);
    el.integrated.textContent = fmtLufs(meters.integrated);
    const peak = meters.truePeak.peak;
    el.peak.textContent = fmtPeak(peak);
    const over = peak > -1 + 0.05 && state.mode === "miniloud";
    el.peakText.setAttribute("fill", over ? "#D65D54" : "#E5E5E5");
    el.plr.textContent = Number.isFinite(meters.shortTerm) && meters.shortTerm > -70 && peak > -100 ? signed(peak - meters.shortTerm, 1) : `${MINUS}${MINUS}.${MINUS}`;
    for (let ch = 0; ch < 2; ch++) {
      zoned(el.in[ch], levelZones, -60, meters.input[ch].value, meterX);
      zoned(el.out[ch], levelZones, -60, meters.output[ch].value, meterX);
      tick(el.inPeaks[ch], meters.input[ch].peak, meters.input[ch].peak > -59.95, meterX);
      tick(el.outPeaks[ch], meters.output[ch].peak, meters.output[ch].peak > -59.95, meterX);
    }
    el.inLevel.textContent = fmtPeak(Math.max(meters.input[0].peak, meters.input[1].peak));
    el.outLevel.textContent = fmtPeak(Math.max(meters.output[0].peak, meters.output[1].peak));
    el.reduction.textContent = signed(meters.reduction.peak, 1);

    const deepest = Math.max(...meters.trace);
    const range = TRACE_RANGES_DB.find((r) => deepest <= r) ?? TRACE_RANGES_DB[3];
    if (range !== lastRange) {
      lastRange = range;
      const labels = ["0", String(range / 2), String(range)];
      el.gridLabels.forEach((label, i) => {
        label.textContent = labels[i];
      });
    }
    const top = 235;
    const bottom = 300;
    const left = 444;
    const right = 646;
    const n = meters.trace.length;
    let d = "";
    for (let i = 0; i < n; i++) {
      const x = left + ((right - left) * i) / (n - 1);
      const y = top + (bottom - top) * clamp(meters.trace[i] / range, 0, 1);
      d += `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`;
    }
    el.trace.setAttribute("d", d);
    el.traceFill.setAttribute("d", `${d}L${right} ${top}L${left} ${top}Z`);
    el.traceDot.setAttribute("cy", (top + (bottom - top) * clamp(meters.trace[n - 1] / range, 0, 1)).toFixed(1));
  }

  function sync() {
    el.power.classList.toggle("is-off", state.mode !== "miniloud");
    el.presetName.textContent = config.presets[state.preset][0];
  }

  // Controls: the power icon drives the player; the rest moves, as a picture would.
  el.power.addEventListener("click", () => {
    byHand();
    setMode(state.mode === "miniloud" ? "original" : "miniloud");
  });
  el.match.addEventListener("click", () => {
    el.match.dataset.on = String(el.match.dataset.on !== "true");
  });
  for (const name of ["truepeak", "adaptive", "listen"]) {
    const check = q(`[data-check="${name}"]`);
    check.addEventListener("click", () => {
      check.dataset.on = String(check.dataset.on !== "true");
    });
  }
  svg.querySelectorAll("[data-preset-step]").forEach((arrow) => {
    arrow.addEventListener("click", () => stepPreset(Number(arrow.dataset.presetStep)));
  });

  const pt = svg.createSVGPoint();
  const local = (event) => {
    pt.x = event.clientX;
    pt.y = event.clientY;
    return pt.matrixTransform(svg.getScreenCTM().inverse());
  };

  // Faders: Drive runs upward (0 to +30 dB), Ceiling from -30 to 0 dB.
  const faders = {
    drive: { n: track().drive / 30, text: (n) => signed(30 * n, 1, true) },
    ceiling: { n: 29 / 30, text: (n) => signed(-30 + 30 * n, 1) },
  };
  function setFader(key, n) {
    const f = faders[key];
    f.n = clamp(n, 0, 1);
    const g = q(`[data-fader="${key}"]`);
    const y = 268 - 136 * f.n;
    g.querySelector("[data-cap]").setAttribute("transform", `translate(0 ${(y - 268).toFixed(2)})`);
    const fill = g.querySelector("[data-fill]");
    fill.setAttribute("y", y.toFixed(2));
    fill.setAttribute("height", (268 - y).toFixed(2));
    g.querySelector("[data-value]").textContent = f.text(f.n);
  }
  function drag(group, onMove) {
    const hit = group.querySelector(".ml-hit");
    hit.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      hit.setPointerCapture(event.pointerId);
      group.classList.add("is-active");
      onMove(local(event));
      const move = (e) => onMove(local(e));
      const up = () => {
        group.classList.remove("is-active");
        hit.removeEventListener("pointermove", move);
        hit.removeEventListener("pointerup", up);
        hit.removeEventListener("pointercancel", up);
      };
      hit.addEventListener("pointermove", move);
      hit.addEventListener("pointerup", up);
      hit.addEventListener("pointercancel", up);
    });
  }
  for (const key of Object.keys(faders)) {
    const g = q(`[data-fader="${key}"]`);
    drag(g, (p) => setFader(key, (268 - p.y) / 136));
    g.addEventListener("dblclick", () => setFader(key, key === "drive" ? track().drive / 30 : 29 / 30));
  }

  // Sliders, with the editor's value formats.
  const sliders = {
    release: (n) => {
      const ms = 1 + 999 * n ** 4;
      return [ms < 10 ? ms.toFixed(1) : ms.toFixed(0), "ms"];
    },
    lookahead: (n) => {
      const ms = 0.5 + 9.5 * n;
      return [ms < 2 ? ms.toFixed(2) : ms.toFixed(1), "ms"];
    },
    guard: (n) => (n >= 0.999 ? ["Off", ""] : [(3 + 21 * n).toFixed(0), "dB"]),
  };
  function setSlider(key, n) {
    const g = q(`[data-slider="${key}"]`);
    const r0 = Number(g.dataset.r0);
    const r1 = Number(g.dataset.r1);
    const k = clamp(n, 0, 1);
    const x = r0 + (r1 - r0) * k;
    g.querySelector("[data-cap]").setAttribute("transform", `translate(${(x - r0).toFixed(2)} 0)`);
    g.querySelector("[data-fill]").setAttribute("width", (x - r0).toFixed(2));
    const [text, unit] = sliders[key](k);
    g.querySelector("[data-value]").textContent = text;
    const unitEl = g.querySelector("[data-unit]");
    if (unitEl) unitEl.textContent = unit;
  }
  for (const key of Object.keys(sliders)) {
    const g = q(`[data-slider="${key}"]`);
    drag(g, (p) => setSlider(key, (p.x - Number(g.dataset.r0)) / (Number(g.dataset.r1) - Number(g.dataset.r0))));
  }

  function applyPreset() {
    const [, ceiling, release, lookahead] = config.presets[state.preset];
    setFader("ceiling", (ceiling + 30) / 30);
    setSlider("release", ((release - 1) / 999) ** 0.25);
    setSlider("lookahead", (lookahead - 0.5) / 9.5);
    ["truepeak", "adaptive"].forEach((name, i) => {
      q(`[data-check="${name}"]`).dataset.on = String(config.presets[state.preset][4 + i]);
    });
  }

  return {
    draw,
    sync,
    applyPreset,
    trackChanged() {
      applyPreset();
      setFader("drive", track().drive / 30);
      setSlider("guard", 1);
      q('[data-check="listen"]').dataset.on = "false";
    },
  };
}

function stepPreset(step) {
  const count = config.presets.length;
  state.preset = (state.preset + step + count) % count;
  views.forEach((v) => v.applyPreset?.());
  emit();
}

// ------------------------------------------------------------------ VirtualDJ skin

function vdjView(root) {
  const svg = root.querySelector("svg");
  const level = svg.querySelector("[data-vdj-level]");
  const name = svg.querySelector("[data-preset-name]");
  const values = {
    drive: svg.querySelector('[data-vdj-value="drive"]'),
    ceiling: svg.querySelector('[data-vdj-value="ceiling"]'),
  };
  const format = {
    drive: (n) => `+${(30 * n).toFixed(1)} dB`,
    ceiling: (n) => `${(-30 + 30 * n).toFixed(1)} dBTP`,
  };
  const pt = svg.createSVGPoint();
  function setSlider(key, n) {
    const k = clamp(n, 0, 1);
    const knob = svg.querySelector(`[data-vdj-slider="${key}"] [data-knob]`);
    knob.setAttribute("x", (10 + k * 244).toFixed(2));
    values[key].textContent = format[key](k);
  }
  svg.querySelectorAll("[data-vdj-slider]").forEach((g) => {
    const key = g.dataset.vdjSlider;
    const hit = g.querySelector(".ml-hit");
    const at = (event) => {
      pt.x = event.clientX;
      pt.y = event.clientY;
      const p = pt.matrixTransform(svg.getScreenCTM().inverse());
      setSlider(key, (p.x - 15) / 244);
    };
    hit.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      hit.setPointerCapture(event.pointerId);
      at(event);
      const move = (e) => at(e);
      const up = () => {
        hit.removeEventListener("pointermove", move);
        hit.removeEventListener("pointerup", up);
      };
      hit.addEventListener("pointermove", move);
      hit.addEventListener("pointerup", up);
    });
  });
  svg.querySelector("[data-vdj-power]").addEventListener("click", () => {
    byHand();
    setMode(state.mode === "miniloud" ? "original" : "miniloud");
  });
  svg.querySelectorAll("[data-preset-step]").forEach((arrow) => {
    arrow.addEventListener("click", () => stepPreset(Number(arrow.dataset.presetStep)));
  });
  return {
    draw() {
      if (othersInFocus(root)) return;
      const h = 95 * meterFraction(meters.vdjLevel);
      level.setAttribute("y", (885 - h).toFixed(2));
      level.setAttribute("height", h.toFixed(2));
    },
    sync() {
      root.classList.toggle("is-on", state.mode === "miniloud");
      name.textContent = config.presets[state.preset][0];
    },
    applyPreset() {
      setSlider("ceiling", (config.presets[state.preset][1] + 30) / 30);
    },
    trackChanged() {
      setSlider("ceiling", (config.presets[0][1] + 30) / 30);
      setSlider("drive", track().drive / 30);
    },
  };
}

// ------------------------------------------------------------------ the mascot (hero)

function mascotView(stage) {
  const SOUND_DB = -50;
  const BEAT_DB = 4;
  const BEAT_GAP_S = 0.12;
  const SPRING_HZ = 6;
  const SPRING_DAMPING = 0.3;
  const EAR_HOLE = [0.6, 0.66];
  const FUNNEL = 70 / 104;
  const LINE_LIFT = 34 / 104;
  const LINE_RANGE = 30 / 104;
  const GRAPH_WIDTH = 84 / 104;
  const GRAPH_FRAMES = 96;
  const GRAPH_REDUCTION_DB = 12;

  const floor = stage.querySelector(".stage__floor");
  const canvas = stage.querySelector(".stage__line");
  const body = stage.querySelector(".mascot-body");
  const shadow = stage.querySelector(".stage__shadow");
  const readout = stage.querySelector("[data-ml-reduction]");
  const context = canvas.getContext("2d");
  const m = { active: 0, average: -60, sinceBeat: 1, stretch: 0, speed: 0, history: [] };

  function update(inputDb, reductionDb, dt) {
    const sound = inputDb > SOUND_DB;
    m.active += ((sound ? 1 : 0) - m.active) * Math.min(dt * 3, 1);
    const above = inputDb - m.average;
    m.average += (inputDb - m.average) * Math.min(dt * 2.5, 1);
    m.sinceBeat += dt;
    if (sound && above > BEAT_DB && m.sinceBeat > BEAT_GAP_S) {
      const strength = clamp((above - BEAT_DB) / 6, 0.35, 1);
      m.speed -= 5.5 * strength;
      m.sinceBeat = 0;
    }
    const omega = 2 * Math.PI * SPRING_HZ;
    const h = dt / 4;
    for (let i = 0; i < 4; i++) {
      m.speed += (-omega * omega * m.stretch - 2 * SPRING_DAMPING * omega * m.speed) * h;
      m.stretch = clamp(m.stretch + m.speed * h, -0.22, 0.22);
    }
    m.history.push(reductionDb);
    if (m.history.length > GRAPH_FRAMES) m.history.shift();
  }

  function draw() {
    const still = reduced.matches;
    const stretch = still ? 0 : m.stretch;
    body.style.transform = `scale(${1 - 0.6 * stretch}, ${1 + stretch})`;
    shadow.style.transform = `scaleX(${1 - 0.9 * stretch})`;
    stage.classList.toggle("is-active", m.active > 0.5);
    readout.textContent = state.playing && state.mode === "miniloud" ? signed(meters.reduction.peak, 1) : "0.0";

    const dpr = window.devicePixelRatio || 1;
    const rect = floor.getBoundingClientRect();
    const w = Math.round(rect.width * dpr);
    const hgt = Math.round(rect.height * dpr);
    if (canvas.width !== w || canvas.height !== hgt) {
      canvas.width = w;
      canvas.height = hgt;
    }
    context.setTransform(dpr, 0, 0, dpr, 0, 0);
    context.clearRect(0, 0, rect.width, rect.height);
    if (still || m.active < 0.01) return;

    const box = body.getBoundingClientRect();
    const restHeight = box.height / (1 + stretch);
    const left = box.left - rect.left;
    const base = box.bottom - rect.top;
    const cx = left + box.width / 2;
    const hole = [left + EAR_HOLE[0] * box.width, base - box.height * (1 - EAR_HOLE[1])];
    const x1 = Math.min(cx + box.width / 2 + GRAPH_WIDTH * restHeight + box.width * 0.15, rect.width - 4);
    const step = (x1 - cx) / GRAPH_FRAMES;
    const funnelWidth = FUNNEL * restHeight;
    const smooth = (t) => {
      const k = clamp(t, 0, 1);
      return k * k * (3 - 2 * k) * m.active;
    };
    const n = m.history.length;
    const pts = m.history.map((reduction, i) => {
      const x = x1 - step * (n - 1 - i);
      const y = base - LINE_LIFT * restHeight - LINE_RANGE * restHeight * clamp(reduction / GRAPH_REDUCTION_DB, 0, 1);
      let t = clamp((x - hole[0]) / funnelWidth, 0, 1);
      t = t * t * (3 - 2 * t);
      return [x, hole[1] + (y - hole[1]) * t, smooth((x - hole[0]) / ((28 / 104) * restHeight))];
    });
    context.lineWidth = Math.max(2, restHeight * 0.024);
    context.lineCap = "round";
    for (let i = 1; i < pts.length; i++) {
      const alpha = pts[i][2];
      if (alpha <= 0) continue;
      context.strokeStyle = `rgba(255,255,255,${0.9 * alpha})`;
      context.beginPath();
      context.moveTo(pts[i - 1][0], pts[i - 1][1]);
      context.lineTo(pts[i][0], pts[i][1]);
      context.stroke();
    }
  }

  return {
    update,
    draw,
    settled: () => m.active < 0.005 && Math.abs(m.stretch) < 0.0005 && Math.abs(m.speed) < 0.001,
  };
}

// ------------------------------------------------------------------ the lit MINILOUD button

/** Small orange bars behind the MINILOUD label: the playing song's spectrum, from the analyser.
 * Log-spaced bands from 40 Hz to 14 kHz; paused, they sink to a low rest; with reduced motion
 * they hold one still pattern. */
function barsView(canvas) {
  const BAR = 3;
  const GAP = 2;
  const REST = 0.12;
  const context = canvas.getContext("2d");
  let heights = [];
  let freq = null;
  let width = 0;
  let height = 0;

  function fit() {
    const dpr = window.devicePixelRatio || 1;
    const rect = canvas.getBoundingClientRect();
    if (!rect.width) return false;
    const w = Math.round(rect.width * dpr);
    const h = Math.round(rect.height * dpr);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    context.setTransform(dpr, 0, 0, dpr, 0, 0);
    width = rect.width;
    height = rect.height;
    const count = Math.max(8, Math.floor((width - 10) / (BAR + GAP)));
    if (heights.length !== count) {
      // The still pattern for reduced motion, and the starting point otherwise.
      heights = Array.from({ length: count }, (_, i) =>
        reduced.matches ? REST + 0.45 * Math.abs(Math.sin(i * 1.7) * Math.cos(i * 0.6)) : REST + 0.03 * Math.sin(i * 1.3));
    }
    return true;
  }

  function targets() {
    const n = heights.length;
    if (!analyser || !state.playing) return heights.map((_, i) => REST + 0.03 * Math.sin(i * 1.3));
    freq ??= new Uint8Array(analyser.frequencyBinCount);
    analyser.getByteFrequencyData(freq);
    const hz = ctx.sampleRate / analyser.fftSize;
    return heights.map((_, i) => {
      const f0 = 40 * (14000 / 40) ** (i / n);
      const f1 = 40 * (14000 / 40) ** ((i + 1) / n);
      const b0 = Math.max(1, Math.floor(f0 / hz));
      const b1 = Math.max(b0 + 1, Math.ceil(f1 / hz));
      let sum = 0;
      for (let b = b0; b < b1 && b < freq.length; b++) sum += freq[b];
      const v = sum / (b1 - b0) / 255;
      // Treble carries less energy: tilt it up so the whole width moves.
      return Math.max(REST, Math.min(0.82, (v * (0.8 + 0.45 * (i / n))) ** 1.9 * 1.05));
    });
  }

  function paint() {
    context.clearRect(0, 0, width, height);
    const n = heights.length;
    const x0 = (width - (n * BAR + (n - 1) * GAP)) / 2;
    const base = height - 4;
    const fire = context.createLinearGradient(0, base, 0, 4);
    fire.addColorStop(0, "#ff5a00");
    fire.addColorStop(0.55, "#ff8a1f");
    fire.addColorStop(1, "#ffc93d");
    context.fillStyle = fire;
    context.shadowColor = "rgba(255, 122, 0, 0.75)";
    context.shadowBlur = 6;
    for (let i = 0; i < n; i++) {
      const h = Math.max(2, heights[i] * (height - 8));
      const x = x0 + i * (BAR + GAP);
      context.globalAlpha = 0.62 + 0.38 * Math.min(1, heights[i] / 0.7);
      context.beginPath();
      context.roundRect(x, base - h, BAR, h, 1.5);
      context.fill();
    }
    context.globalAlpha = 1;
    context.shadowBlur = 0;
  }

  let settled = false;
  return {
    draw(dt = 1 / 60) {
      if (!fit()) return;
      if (reduced.matches) {
        paint();
        settled = true;
        return;
      }
      const goal = targets();
      let moving = 0;
      heights = heights.map((h, i) => {
        const up = goal[i] > h;
        const next = h + (goal[i] - h) * Math.min(1, dt * (up ? 22 : 7));
        moving = Math.max(moving, Math.abs(goal[i] - next));
        return next;
      });
      settled = !state.playing && moving < 0.004;
      paint();
    },
    settled: () => settled,
  };
}

// ------------------------------------------------------------------ player controls

function playerView(root) {
  const seekEl = root.querySelector("[data-ml-seek]");
  const timeEl = root.querySelector("[data-ml-time]");
  const lufsEl = root.querySelector("[data-ml-now-lufs]");
  const peakEl = root.querySelector("[data-ml-now-peak]");
  const driveEl = root.querySelector("[data-ml-now-drive]");
  let seeking = false;

  root.querySelectorAll('input[name="ml-track"]').forEach((input) => {
    input.addEventListener("change", () => {
      const index = config.tracks.findIndex((t) => t.slug === input.value);
      byHand();
      if (index >= 0) setTrack(index);
    });
  });
  // One switch: click, Space or Enter toggles; the arrows pick a side.
  const versionEl = root.querySelector("[data-ml-version]");
  const tagEl = root.querySelector("[data-ml-now-tag]");
  versionEl.addEventListener("click", () => {
    byHand();
    setMode(state.mode === "miniloud" ? "original" : "miniloud");
  });
  versionEl.addEventListener("keydown", (event) => {
    const to = { ArrowLeft: "original", ArrowRight: "miniloud", Home: "original", End: "miniloud" }[event.key];
    if (!to) return;
    event.preventDefault();
    byHand();
    setMode(to);
  });
  const autoEl = root.querySelector("[data-ml-auto]");
  seekEl.addEventListener("pointerdown", (event) => {
    seeking = true;
    seekEl.setPointerCapture(event.pointerId);
  });
  seekEl.addEventListener("lostpointercapture", () => { seeking = false; });
  seekEl.addEventListener("input", () => {
    timeEl.textContent = `${fmtTime(Number(seekEl.value))} / ${fmtTime(duration())}`;
    seekEl.style.setProperty("--seek", `${(100 * Number(seekEl.value)) / duration()}%`);
  });
  seekEl.addEventListener("change", () => {
    seeking = false;
    byHand();
    seek(Number(seekEl.value));
  });

  return {
    draw() {
      if (seeking) return;
      const t = position();
      seekEl.value = t.toFixed(2);
      seekEl.style.setProperty("--seek", `${(100 * t) / duration()}%`);
      seekEl.setAttribute("aria-valuetext", `${fmtTime(t)} of ${fmtTime(duration())}`);
      timeEl.textContent = `${fmtTime(t)} / ${fmtTime(duration())}`;
    },
    sync() {
      const t = track();
      root.querySelectorAll('input[name="ml-track"]').forEach((input) => {
        input.checked = input.value === t.slug;
      });
      versionEl.setAttribute("aria-checked", String(state.mode === "miniloud"));
      if (tagEl) {
        tagEl.textContent = state.mode === "miniloud" ? versionEl.getAttribute("aria-label") : "Original";
        tagEl.classList.toggle("is-original", state.mode !== "miniloud");
      }
      autoEl?.classList.toggle("is-on", state.auto && (state.playing || state.loading));
      seekEl.max = String(t.duration);
      const on = state.mode === "miniloud";
      lufsEl.textContent = `${fmtLufs(on ? t.after.lufs : t.before.lufs)} LUFS`;
      peakEl.textContent = `${signed(on ? t.after.true_peak_dbtp : t.before.true_peak_dbtp, 2, true)} dBTP`;
      driveEl.textContent = on ? `${signed(t.drive, 1, true)} dB` : "—";
      if (!state.playing) this.draw();
    },
  };
}

// ------------------------------------------------------------------ download buttons

/** The visitor's system, as far as the browser tells: windows, mac, linux, mobile or other. */
function visitorSystem() {
  const ua = navigator.userAgent || "";
  const platform = navigator.userAgentData?.platform || navigator.platform || "";
  const touch = navigator.maxTouchPoints > 1;
  if (/Android|iPhone|iPad|iPod/i.test(ua) || (/Mac/i.test(platform) && touch)) return "mobile";
  if (/Win/i.test(platform) || /Windows/i.test(ua)) return "windows";
  if (/Mac/i.test(platform) || /Macintosh/i.test(ua)) return "mac";
  if (/Linux|X11|CrOS/i.test(platform) || /Linux|X11|CrOS/i.test(ua)) return "linux";
  return "other";
}

/** Windows gets the plain download; a Mac or Linux visitor is told that only Windows exists now. */
function setupDownloads() {
  const notesEl = document.querySelector("[data-ml-os]");
  const notes = notesEl ? JSON.parse(notesEl.textContent) : {};
  const system = visitorSystem();
  document.documentElement.dataset.visitorOs = system;
  // Windows paths for Windows (and for phones, which point at a PC); a plain "Windows only for now"
  // for macOS and Linux, with no paths or downloads that do not exist.
  const elsewhere = system === "mac" || system === "linux";
  document.querySelectorAll("[data-ml-paths]").forEach((el) => {
    el.hidden = (el.dataset.mlPaths === "other") !== elsewhere;
  });
  const note = notes[system];
  if (!note) return;
  document.querySelectorAll("[data-ml-download]").forEach((link) => {
    const label = link.querySelector("[data-ml-download-label]");
    if (label && link.dataset.other && (system === "mac" || system === "linux")) label.textContent = link.dataset.other;
    const noteEl = link.parentElement?.parentElement?.querySelector("[data-ml-os-note]") ?? link.parentElement?.querySelector("[data-ml-os-note]");
    if (noteEl) {
      noteEl.textContent = note;
      noteEl.hidden = false;
      // The note already says what runs where; the general "not tested" line would repeat it.
      noteEl.parentElement?.querySelector("[data-ml-untested]")?.setAttribute("hidden", "");
    }
  });
}

// ------------------------------------------------------------------ mascot blink

/** The mascot blinks while idle: every 3 to 7 s, eyes closed for about 130 ms. The hero mascot
 * does not blink while it listens (its face is surprised then). Nothing under reduced motion. */
function setupBlink() {
  if (reduced.matches) return;
  const blink = () => {
    document.querySelectorAll("[data-ml-blink], [data-ml-stage]").forEach((el) => {
      if (el.matches("[data-ml-stage]") && state.playing) return;
      el.classList.add("is-blinking");
      setTimeout(() => el.classList.remove("is-blinking"), 130 + Math.random() * 20);
    });
    setTimeout(blink, 3000 + Math.random() * 4000);
  };
  setTimeout(blink, 3000 + Math.random() * 4000);
}

// ------------------------------------------------------------------ Formats: one window in focus

/** Pointer over a window (on devices with hover), or keyboard focus inside it, puts that window in
 * focus: the others dim (CSS) and pause, the focused one restarts its own animation. */
const formatsFocus = { active: null, listeners: new Set() };

function setupFormatsFocus() {
  const grid = document.querySelector(".formats__grid");
  if (!grid) return;
  const hover = window.matchMedia("(hover: hover) and (pointer: fine)");
  const set = (win) => {
    if (formatsFocus.active === win) return;
    formatsFocus.active = win;
    grid.classList.toggle("has-focus", Boolean(win));
    grid.querySelectorAll(".ml-win").forEach((w) => w.classList.toggle("is-focus", w === win));
    formatsFocus.listeners.forEach((fn) => fn(win));
  };
  grid.querySelectorAll(".ml-win").forEach((win) => {
    win.addEventListener("pointerenter", (event) => {
      if (hover.matches && event.pointerType === "mouse") set(win);
    });
    win.addEventListener("pointerleave", (event) => {
      if (event.pointerType === "mouse" && !win.contains(document.activeElement)) set(null);
    });
    win.addEventListener("focusin", () => set(win));
    win.addEventListener("focusout", (event) => {
      if (!win.contains(event.relatedTarget)) set(null);
    });
  });
}

/** True while another window than `el`'s holds the focus. */
function othersInFocus(el) {
  const active = formatsFocus.active;
  return Boolean(active) && !active.contains(el);
}

// ------------------------------------------------------------------ the Process files mock

/** The app's mode switch and source buttons show the Folder, CDJ USB or Convert view. */
function setupBatchViews() {
  const root = document.querySelector("[data-ml-batch]");
  if (!root) return;
  const buttons = [...root.querySelectorAll("[data-ml-batch-view]")];
  const panes = [...root.querySelectorAll("[data-ml-batch-pane]")];
  for (const button of buttons) {
    button.addEventListener("click", () => {
      const view = button.dataset.mlBatchView;
      root.dataset.view = view;
      const mode = view === "convert" ? "convert" : "folder";
      for (const b of buttons) {
        const on = b.classList.contains("ml-batch__tab") ? b.dataset.mlBatchView === mode : b.dataset.mlBatchView === view;
        b.setAttribute("aria-pressed", String(on));
      }
      for (const pane of panes) pane.hidden = pane.dataset.mlBatchPane !== view;
    });
  }
}

/** Loops the Folder view slowly: each file waits, works (a bar with %, its waveform filling in
 * orange under the cursor), then shows its measured result (or a skip reason); the overall bar,
 * count and time follow. Still under reduced motion. */
function setupBatch() {
  const root = document.querySelector("[data-ml-batch]");
  if (!root || reduced.matches) return;
  const rows = [...root.querySelectorAll(".ml-batch__file[data-state]")];
  const list = root.querySelector("[data-ml-batch-list]");
  const bar = root.querySelector("[data-ml-batch-bar]");
  const count = root.querySelector("[data-ml-batch-count]");
  const doneText = root.querySelector("[data-ml-batch-done]");
  const time = root.querySelector("[data-ml-batch-time]");
  const waves = [...root.querySelectorAll("[data-ml-wave]")];
  const waveName = root.querySelector("[data-ml-wave-name]");
  const waveShare = root.querySelector("[data-ml-wave-share]");
  const waveClip = root.querySelector("[data-ml-wave-clip]");
  const waveCursor = root.querySelector("[data-ml-wave-cursor]");
  const waveClock = root.querySelector("[data-ml-wave-clock]");
  const n = rows.length;
  const PER_FILE = 1.6;
  const HOLD = 3.5;
  const clock = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
  const esc = (t) => t.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  let t = 6.42 * PER_FILE;
  let last = null;
  let shown = -1;
  let waveRow = -1;
  function render() {
    const pos = Math.min(t / PER_FILE, n);
    const current = Math.floor(pos);
    const frac = pos - current;
    const pct = Math.round(frac * 100);
    rows.forEach((row, i) => {
      const skip = Boolean(row.dataset.reason);
      const state = i < current ? (skip ? "skipped" : "done") : i === current ? "working" : "waiting";
      if (row.dataset.state !== state || state === "working") {
        row.dataset.state = state;
        row.className = `ml-batch__file is-${state}`;
        const status = row.querySelector(".ml-batch__status");
        status.innerHTML =
          state === "done" ? `<i class="ml-batch__ok"></i>${esc(row.dataset.result)}`
          : state === "skipped" ? `Skipped: ${esc(row.dataset.reason)}`
          : state === "working" ? (skip ? "working" : `<span class="ml-batch__bar"><i style="width:${pct}%"></i></span>${pct}%`)
          : "Waiting";
      }
    });
    if (current !== shown && current < n) {
      shown = current;
      const row = rows[current];
      list.scrollTo({ top: Math.max(0, row.offsetTop - list.clientHeight / 2 + row.offsetHeight / 2), behavior: "smooth" });
    }
    // The waveform follows the file in progress (the last one once the batch is done).
    const w = Math.min(current, n - 1);
    const share = pos >= n ? 1 : frac;
    if (w !== waveRow) {
      waveRow = w;
      for (const path of waves) path.setAttribute("d", rows[w].dataset.wave);
      waveName.textContent = rows[w].querySelector(".ml-batch__name").textContent;
    }
    const seconds = Number(rows[w].dataset.seconds) || 0;
    waveClip.setAttribute("width", `${share * 100}%`);
    waveCursor.style.left = `${share * 100}%`;
    waveShare.textContent = `${Math.round(share * 100)}% processed`;
    waveClock.textContent = `${clock(seconds * share)} / ${clock(seconds)}`;
    bar.style.width = `${(100 * pos) / n}%`;
    const skipped = rows.filter((row, i) => i < current && row.dataset.reason).length;
    count.textContent = `${current} of ${n}`;
    doneText.textContent = skipped ? `${current - skipped} done · ${skipped} skipped` : `${current} done`;
    const elapsed = pos * 4.4;
    const left = Math.max(0, (n - pos) * 5.7);
    time.textContent = pos >= n ? `took ${clock(elapsed)}` : `${clock(elapsed)} · about ${clock(Math.ceil(left / 5) * 5)} left`;
  }
  // Formats focus: paused while another window is in focus, from the start when this one is.
  formatsFocus.listeners.add((win) => {
    if (win && win.contains(root)) {
      t = 0;
      shown = -1;
      list.scrollTo({ top: 0 });
    }
  });
  function tick(now) {
    const dt = last === null ? 0 : Math.min((now - last) / 1000, 0.1);
    last = now;
    if (!othersInFocus(root) && root.dataset.view === "folder") t += dt;
    if (t > n * PER_FILE + HOLD) {
      t = 0;
      shown = -1;
    }
    render();
    if (visible) requestAnimationFrame(tick);
    else last = null;
  }
  let visible = false;
  new IntersectionObserver((entries) => {
    const now = entries.some((e) => e.isIntersecting);
    if (now && !visible) {
      visible = true;
      requestAnimationFrame(tick);
    }
    visible = now;
  }).observe(root);
}

// ------------------------------------------------------------------ the terminal session

/** Types each command and streams its output the first time the terminal scrolls into view. */
function setupTerminal() {
  const term = document.querySelector("[data-ml-term]");
  const screen = term?.querySelector("[data-ml-term-screen]");
  if (!term || !screen || reduced.matches || !("IntersectionObserver" in window)) return;
  const steps = [...screen.querySelectorAll(".ml-wt__step")];
  const idle = screen.querySelector(".ml-wt__idle");
  // Split each output into lines once, keeping the CLI's colors.
  const lines = steps.map((step) => {
    const code = step.querySelector(".ml-wt__out code");
    const html = code.innerHTML.split("\n");
    code.innerHTML = html.map((line) => `<span class="ml-wt__line">${line || " "}</span>`).join("");
    return [...code.querySelectorAll(".ml-wt__line")];
  });
  const hide = () => {
    term.classList.add("is-playing");
    steps.forEach((step) => step.classList.add("is-pending"));
    lines.flat().forEach((line) => line.classList.add("is-pending"));
    idle.classList.add("is-pending");
  };
  let generation = 0;
  // Waits `ms`, longer while another Formats window is in focus; false once a newer run started.
  const sleep = async (ms, gen) => {
    await new Promise((r) => setTimeout(r, ms));
    while (othersInFocus(term) && gen === generation) await new Promise((r) => setTimeout(r, 120));
    return gen === generation;
  };
  const follow = () => {
    screen.scrollTop = screen.scrollHeight;
  };
  async function run() {
    const gen = ++generation;
    hide();
    screen.setAttribute("aria-busy", "true");
    for (let i = 0; i < steps.length; i++) {
      const step = steps[i];
      const cmd = step.querySelector(".ml-wt__cmd");
      const code = cmd.querySelector("code");
      const text = code.dataset.text;
      step.classList.remove("is-pending");
      cmd.classList.add("is-typing");
      code.textContent = "";
      if (!(await sleep(i ? 380 : 200, gen))) return;
      for (let c = 1; c <= text.length; c++) {
        code.textContent = text.slice(0, c);
        follow();
        if (!(await sleep(9 + Math.random() * 24, gen))) return;
      }
      if (!(await sleep(260, gen))) return;
      cmd.classList.remove("is-typing");
      for (const line of lines[i]) {
        line.classList.remove("is-pending");
        follow();
        if (!(await sleep(line.textContent.trim() ? 45 : 15, gen))) return;
      }
    }
    idle.classList.remove("is-pending");
    requestAnimationFrame(follow);
    term.classList.remove("is-playing");
    screen.removeAttribute("aria-busy");
  }
  hide();
  // The terminal in focus plays its session again from the first command.
  formatsFocus.listeners.add((win) => {
    if (win && win.contains(term)) {
      steps.forEach((step) => {
        const code = step.querySelector(".ml-wt__cmd code");
        code.textContent = code.dataset.text;
        step.querySelector(".ml-wt__cmd").classList.remove("is-typing");
      });
      run();
    }
  });
  const io = new IntersectionObserver((entries) => {
    if (entries.some((e) => e.isIntersecting)) {
      io.disconnect();
      run();
    }
  }, { threshold: 0.5 });
  io.observe(term);
}

// ------------------------------------------------------------------ wiring

const views = [];
let mascot = null;
let bars = null;

function stageView(stage) {
  const modes = stage.querySelectorAll('input[name="stage-mode"]');
  modes.forEach((radio) => radio.addEventListener("change", () => {
    byHand();
    setMode(radio.value);
  }));
  stage.querySelector("[data-ml-next]").addEventListener("click", () => {
    byHand();
    setTrack((state.track + 1) % config.tracks.length);
  });
  return {
    sync() {
      modes.forEach((radio) => { radio.checked = radio.value === state.mode; });
      stage.classList.toggle("is-playing", state.playing);
    },
    trackChanged() {
      const t = track();
      stage.querySelector("[data-ml-title]").textContent = t.title;
      stage.querySelector("[data-ml-artist]").textContent = t.artist;
      stage.querySelector("[data-ml-before]").textContent = fmtLufs(t.before.lufs) + " LUFS";
      stage.querySelector("[data-ml-after]").textContent = fmtLufs(t.after.lufs) + " LUFS";
      const path = t.still.envelope.map((a, i) => `M${4 * i + 2} ${50 - a}v${2 * a}`);
      stage.querySelector("[data-ml-envelope]").setAttribute("d", path.join(""));
    },
  };
}

function setupButtons() {
  const buttons = [...document.querySelectorAll("[data-ml-play]")];
  buttons.forEach((button) => {
    button.addEventListener("click", () => (state.playing ? pause() : play()));
  });
  subscribers.add(() => {
    buttons.forEach((button) => {
      button.dataset.playing = String(state.playing);
      button.setAttribute("aria-busy", String(state.loading));
      button.classList.toggle("is-loading", state.loading);
      if (button.dataset.labelPlay) button.setAttribute("aria-label", state.playing ? button.dataset.labelPause : button.dataset.labelPlay);
      const text = button.querySelector("[data-ml-play-text]");
      if (text) text.textContent = state.playing ? text.dataset.pause : text.dataset.play;
    });
    document.querySelectorAll("[data-ml-status]").forEach((el) => {
      el.textContent = state.error ? "Could not load this track. Press play to retry." : "";
    });
  });
}

let running = false;
let lastTime = null;
let lastPosition = 0;

function frame(now) {
  const dt = lastTime === null ? 1 / 60 : Math.min((now - lastTime) / 1000, 0.1);
  lastTime = now;
  const data = current?.frames;
  let reduction = 0;
  let fed = false;
  if (state.playing && data) {
    const now = position();
    if (state.auto && now + 1 < lastPosition) {
      lastPosition = 0;
      autoStep();
      requestAnimationFrame(frame);
      return;
    }
    lastPosition = now;
    const index = Math.min(data.frames - 1, Math.floor(now * data.fps));
    const last = meters.lastFrame;
    let from = last + 1;
    if (last < 0 || index < last || index - last > 24) from = index;
    const input = outputPeakDb();
    for (let i = from; i <= index; i++) {
      reduction = feedFrame(data, i, 1 / data.fps);
      mascot?.update(input, reduction, 1 / data.fps);
      fed = true;
    }
    meters.lastFrame = index;
  }
  if (!fed && mascot && !state.playing) mascot.update(-120, 0, dt);
  if (fed || !state.playing) {
    views.forEach((v) => v.draw?.());
    mascot?.draw();
  }
  bars?.draw(dt);
  const keepGoing = state.playing || (mascot && !mascot.settled()) || (bars && !bars.settled());
  if (keepGoing) {
    requestAnimationFrame(frame);
  } else {
    running = false;
    lastTime = null;
  }
}

function loop() {
  if (running) return;
  running = true;
  lastTime = null;
  requestAnimationFrame(frame);
}

function init() {
  setupFormatsFocus();
  setupDownloads();
  setupTerminal();
  setupBlink();
  setupBatchViews();
  setupBatch();
  if (!config) return;
  const stage = document.querySelector("[data-ml-stage]");
  if (stage) {
    mascot = mascotView(stage);
    views.push(stageView(stage));
  }
  const player = document.querySelector("[data-ml-player]");
  if (player) views.push(playerView(player));
  const plugin = document.querySelector("[data-ml-plugin]");
  if (plugin) views.push(pluginView(plugin));
  const vdj = document.querySelector("[data-ml-vdj]");
  if (vdj) views.push(vdjView(vdj));
  const barsCanvas = document.querySelector("[data-ml-bars]");
  if (barsCanvas) bars = barsView(barsCanvas);
  document.querySelectorAll("[data-app-option]").forEach((option, _, all) => {
    option.addEventListener("click", () => all.forEach((o) => o.classList.toggle("is-on", o === option)));
  });

  setupButtons();
  subscribers.add(() => views.forEach((v) => v.sync?.()));
  let lastTrack = -1;
  subscribers.add(() => {
    if (state.track !== lastTrack) {
      lastTrack = state.track;
      views.forEach((v) => v.trackChanged?.());
      document.querySelectorAll("[data-ml-app-drive]").forEach((el) => {
        el.textContent = `+${track().drive.toFixed(1)}`;
      });
      // The formats section shows the same window, small and still, with this song's settings.
      const thumb = document.querySelector("[data-ml-thumb]");
      const svg = document.querySelector("[data-ml-plugin] svg");
      if (thumb && svg) thumb.replaceChildren(svg.cloneNode(true));
    }
  });
  primeStill();
  emit();
  views.forEach((v) => v.draw?.());
  mascot?.draw();

  const thumb = document.querySelector("[data-ml-thumb]");
  if (plugin && thumb) thumb.replaceChildren(plugin.querySelector("svg").cloneNode(true));

  // The bars show when MINILOUD is lit; draw them at rest now and whenever the version changes.
  subscribers.add(() => requestAnimationFrame(() => {
    bars?.draw();
    if (!state.playing && bars && !bars.settled()) loop();
  }));
  requestAnimationFrame(() => bars?.draw());
  window.addEventListener("resize", () => {
    mascot?.draw();
    bars?.draw();
  });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && state.playing) loop();
  });
}

init();
