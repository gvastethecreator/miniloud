// View models for the MINILOUD page's consumer sections: stage, hear, formats, bench, install.
//
// Same contract as the kit's semantic preparers (kit/engine.mjs): (raw site document) -> the view
// the section template renders. Every number comes from a data file next to site.yaml, read here
// at build time, so the static HTML carries real values before any script runs:
//   assets/data/bench.json         python -m mlbench.run --public (free limiters only)
//   assets/data/bench-tracks.json  tools/bench-tracks.mjs
//   assets/demo/demo.json, <slug>.json, cli.json   tools/demo_audio.py
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

const MINUS = "−";

function fail(message) {
  throw new Error(`[miniloud] ${message}`);
}

function siteDir() {
  return dirname(resolve(process.env.GVASTE_SITE_YAML ?? "site.yaml"));
}

function readText(rel) {
  const path = join(siteDir(), rel);
  if (!existsSync(path)) fail(`missing ${rel}`);
  return readFileSync(path, "utf8");
}

function readJson(rel) {
  return JSON.parse(readText(rel));
}

function esc(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function need(block, key, path) {
  const value = block?.[key];
  if (value == null || value === "") fail(`${path}.${key} is required`);
  return value;
}

/** A number as the plugin prints it: fixed decimals, a real minus sign, optional plus. */
function signed(value, decimals = 1, plus = false) {
  const v = Math.abs(value) < 0.5 * 10 ** -decimals ? 0 : value;
  const text = Math.abs(v).toFixed(decimals);
  if (v < 0) return `${MINUS}${text}`;
  return plus && v > 0 ? `+${text}` : text;
}

/** JSON for a <script type="application/json"> block. */
function jsonScript(value) {
  return JSON.stringify(value).replaceAll("<", "\\u003c");
}

// The mascot's eyes (the same paths in brand/miniloud-icon.svg, the logo and mascot.svg): each
// black eye with its white highlight, grouped so the page can blink them.
const EYES = [["M181.87,282.65", "M201.88,242.83"], ["M86.24,245.22", "M85.74,257"]];

function withBlinkingEyes(svg) {
  const pathOf = (start) => svg.match(new RegExp(`<path[^>]*d="${start.replace(/[.]/g, "\\.")}[^"]*"[^>]*/>`))?.[0];
  const groups = EYES.map((pair) => pair.map(pathOf));
  if (groups.flat().some((p) => !p)) return svg;
  let out = svg;
  for (const p of groups.flat()) out = out.replace(p, "");
  const markup = groups.map(([eye, light]) => `<g class="ml-eye">${eye}${light}</g>`).join("");
  // After the body and the ear, before the faces: where the eyes were drawn.
  const at = out.search(/<g class="face-neutral"|<path[^>]*class="cls-2"[^>]*d="M651/);
  return at > 0 ? out.slice(0, at) + markup + out.slice(at) : out.replace("</svg>", `${markup}</svg>`);
}

function inlineSvg(rel, className) {
  return withBlinkingEyes(readText(rel))
    .replace(/<\?xml[^>]*>\s*/, "")
    .replace(/<!--[\s\S]*?-->\s*/g, "")
    .replace("<svg ", `<svg class="${className}" aria-hidden="true" focusable="false" `)
    .trim();
}

function svgSize(rel) {
  const box = readText(rel).match(/viewBox="([\d.\s-]+)"/)?.[1].trim().split(/\s+/).map(Number);
  if (!box) fail(`${rel} has no viewBox`);
  return { width: box[2], height: box[3] };
}

// ------------------------------------------------------------------ benchmark

function benchData(rel) {
  const bench = readJson(rel);
  if (!Array.isArray(bench.limiters) || !bench.ours) fail(`${rel} is not a bench summary`);
  const find = (section, metric) =>
    bench.rows.find((row) => section(row.section) && row.metric.startsWith(metric)) ?? fail(`${rel}: no row "${metric}"`);
  const music = (target) => (section) => section.startsWith("Music") && section.endsWith(`loudness ${target} LUFS`);
  const perf = (section) => section.startsWith("Performance");
  return { bench, find, music, perf };
}

/** True when the bench marks `name` as the only best value of the row. */
function soleBest(row, name) {
  return row.best.length === 1 && row.best[0] === name;
}

function figureValue(key, data) {
  const { bench, find, music, perf } = data;
  const ours = bench.ours;
  const [kind, target] = key.split("-");
  const t = target ? `-${target}` : null;
  switch (kind) {
    case "over": {
      const row = find(music(t), "tracks over the ceiling as set");
      return { value: String(row.values[ours]), unit: `of ${bench.tracks}`, row };
    }
    case "reach": {
      const row = find(music(t), "tracks the limiter cannot make that loud");
      return { value: String(bench.tracks - row.values[ours]), unit: `of ${bench.tracks}`, row };
    }
    case "latency": {
      const row = find(perf, "reported latency");
      return { value: row.values[ours].toFixed(2), unit: "ms", row };
    }
    case "speed": {
      const row = find(perf, "real-time factor");
      return { value: String(Math.round(row.values[ours])), unit: "×", row };
    }
    default:
      return fail(`stage.figures: unknown value "${key}"`);
  }
}

// The rows of the table, in the order a listener cares about. [kind, target, label, unit, format]
const TABLE_ROWS = [
  ["over", "-8", "Songs over the ceiling at −8 LUFS", "of 12", (v) => String(v)],
  ["over", "-11", "Songs over the ceiling at −11 LUFS", "of 12", (v) => String(v)],
  ["reach", "-8", "Songs it cannot make −8 LUFS loud", "of 12", (v) => String(v)],
  ["reach", "-11", "Songs it cannot make −11 LUFS loud", "of 12", (v) => String(v)],
  ["latency", null, "Delay", "ms", (v) => v.toFixed(2)],
  ["speed", null, "Speed", "× real time, higher is better", (v) => String(Math.round(v))],
];

const METRIC_PREFIX = {
  over: "tracks over the ceiling as set",
  reach: "tracks the limiter cannot make that loud",
  latency: "reported latency",
  speed: "real-time factor",
};

function benchTable(data) {
  const { bench, find, music, perf } = data;
  const names = bench.limiters;
  const head = names
    .map((n) => `<th scope="col" role="columnheader"${n === bench.ours ? ' class="is-ours"' : ""}>${esc(n)}</th>`)
    .join("");
  const body = TABLE_ROWS.map(([kind, target, label, unit, format]) => {
    const row = find(target ? music(target) : perf, METRIC_PREFIX[kind]);
    if (kind === "over" || kind === "reach") unit = `of ${bench.tracks}`;
    const cells = names
      .map((n) => {
        const v = row.values[n];
        const cls = [row.best.includes(n) ? "is-best" : "", n === bench.ours ? "is-ours" : ""].filter(Boolean).join(" ");
        const text = typeof v === "number" ? format(v) : "—";
        return `<td role="cell"${cls ? ` class="${cls}"` : ""}>${esc(text)}</td>`;
      })
      .join("");
    return `<tr role="row"><th scope="row" role="rowheader">${esc(label)} <span class="bench-table__unit">(${esc(unit)})</span></th>${cells}</tr>`;
  }).join("");
  // Explicit roles: the phone layout turns rows into grids, which drops the native table semantics.
  return `<table role="table"><caption class="visually-hidden">Benchmark results, ${bench.tracks} songs, ceiling ${signed(bench.ceiling_db, 0)} dBTP. Bold: the best value of each row.</caption><thead role="rowgroup"><tr role="row"><th scope="col" role="columnheader"><span class="visually-hidden">Measure</span></th>${head}</tr></thead><tbody role="rowgroup">${body}</tbody></table>`;
}

// ------------------------------------------------------------------ the plugin window (editor.rs)

// Geometry and colors of crates/ui/src/editor.rs, on its 700 x 496 base.
const G = {
  LEFT: 32, RIGHT: 668, HEADER_Y: 33, RULE_TOP: 66, COLUMN_END: 212, SHORT_TERM_LABEL: 102,
  MOMENTARY_Y: 198, STATS_Y: [258, 290, 322], DRIVE_X: 272, CEILING_X: 358, FADER_LABEL: 102,
  TRACK_TOP: 132, TRACK_BOTTOM: 268, FADER_VALUE: 300, DIVIDER_X: 418, MONITOR_X: 444,
  METER_X0: 474, METER_X1: 626, IN_Y: 100, OUT_Y: 131, SCALE_Y: 164, GR_LABEL: 210,
  TRACE_TOP: 235, TRACE_BOTTOM: 300, TRACE_RIGHT: 646, RULE_MIDDLE: 356,
  SECONDARY: [[32, 212], [260, 440], [488, 668]], SECONDARY_LABEL: 388, SLIDER_Y: 420,
  RULE_BOTTOM: 450, FOOTER_Y: 474, SWITCHES_X: [32, 150, 262, 358], PRESET_CENTER: 476,
};
const INK = {
  SURFACE: "#080808", TEXT: "#E5E5E5", SECONDARY: "#ADADAD", AUX: "#808080", SEPARATOR: "#202020",
  RAIL: "#191919", RAIL_FILL: "#4A4A4A", CAP: "#363636", CAP_EDGE: "#5C5C5C", MARK: "#D2D2D2",
  TICK: "#3A3A3A", GREEN: "#54C87D", YELLOW: "#D5CD53", ORANGE: "#D99752", RED: "#D65D54",
};
const METER_SCALE = [[-60, 0], [-24, 0.42], [-12, 0.6], [0, 1]];
// crates/dsp PRESETS: name, ceiling, release, lookahead, true peak, adaptive.
const PRESETS = [
  ["Balanced", -1.0, 2.0, 0.75, true, true],
  ["Transparent", -1.0, 150.0, 1.5, true, true],
  ["Loud", -0.3, 40.0, 0.75, true, true],
  ["Punchy", -0.5, 25.0, 0.5, true, false],
  ["DJ Master", -0.5, 50.0, 0.75, true, true],
  ["Broadcast", -2.0, 100.0, 1.5, true, true],
];

function meterFraction(db) {
  if (db <= METER_SCALE[0][0]) return 0;
  for (let i = 1; i < METER_SCALE.length; i++) {
    const [d1, f1] = METER_SCALE[i];
    const [d0, f0] = METER_SCALE[i - 1];
    if (db <= d1) return f0 + ((f1 - f0) * (db - d0)) / (d1 - d0);
  }
  return 1;
}

const meterX = (db) => G.METER_X0 + (G.METER_X1 - G.METER_X0) * meterFraction(db);
// Baseline of text egui centers on y (Inter: ascent 0.969, descent 0.242 of the size).
const mid = (y, size) => +(y + 0.3637 * size).toFixed(2);
const r2 = (v) => +v.toFixed(2);

function txt(x, y, size, text, { weight = 400, fill = INK.AUX, anchor = "start", attrs = "" } = {}) {
  return `<text x="${r2(x)}" y="${mid(y, size)}" font-size="${size}" font-weight="${weight}" fill="${fill}"${anchor !== "start" ? ` text-anchor="${anchor}"` : ""}${attrs}>${text}</text>`;
}

/** A value with its smaller unit after it (editor.rs `number`), anchored at its right or center. */
function numberText(x, y, size, value, unit, { anchor = "end", fill = INK.TEXT, attr = "" } = {}) {
  const unitSize = Math.max(size * 0.55, 9.5);
  const unitSpan = unit ? `<tspan dx="4" font-size="${r2(unitSize)}" font-weight="400" fill="${INK.AUX}" data-unit>${unit}</tspan>` : "";
  return `<text x="${r2(x)}" y="${mid(y, size)}" font-size="${size}" font-weight="500" fill="${fill}" text-anchor="${anchor}"${attr}><tspan data-value>${value}</tspan>${unitSpan}</text>`;
}

function zonedBar(x0, y, x1, height, key, zones) {
  const rects = zones.map(([, color], i) => `<rect data-zone="${i}" x="${x0}" y="${y}" width="0" height="${height}" fill="${color}"/>`).join("");
  return `<g data-bar="${key}"><rect x="${x0}" y="${y}" width="${x1 - x0}" height="${height}" fill="${INK.RAIL}"/>${rects}</g>`;
}

function capShape(cx, cy, w, h, markHorizontal) {
  const half = markHorizontal ? [w * 0.28, 0] : [0, h * 0.28];
  return `<rect x="${r2(cx - w / 2)}" y="${r2(cy - h / 2 + 2)}" width="${w}" height="${h}" rx="3" fill="rgb(0 0 0 / 0.59)"/>`
    + `<rect data-cap-face x="${r2(cx - w / 2)}" y="${r2(cy - h / 2)}" width="${w}" height="${h}" rx="3" fill="${INK.CAP}" stroke="#1E1E1E" stroke-width="1"/>`
    + `<line x1="${r2(cx - w / 2 + 2)}" y1="${r2(cy - h / 2 + 1)}" x2="${r2(cx + w / 2 - 2)}" y2="${r2(cy - h / 2 + 1)}" stroke="${INK.CAP_EDGE}" stroke-width="1"/>`
    + `<line x1="${r2(cx - half[0])}" y1="${r2(cy - half[1])}" x2="${r2(cx + half[0])}" y2="${r2(cy + half[1])}" stroke="${INK.MARK}" stroke-width="1"/>`;
}

function fader(key, name, cx, position, value, unit) {
  const travel = G.TRACK_BOTTOM - G.TRACK_TOP;
  const y = G.TRACK_BOTTOM - travel * position;
  let ticks = "";
  for (let k = 0; k < 5; k++) {
    const ty = G.TRACK_BOTTOM - (travel * k) / 4;
    ticks += `<line x1="${cx - 13}" y1="${ty}" x2="${cx - 8}" y2="${ty}"/><line x1="${cx + 8}" y1="${ty}" x2="${cx + 13}" y2="${ty}"/>`;
  }
  return `<g class="ml-fader" data-fader="${key}" data-cx="${cx}">`
    + txt(cx, G.FADER_LABEL, 13, name, { weight: 500, fill: INK.TEXT, anchor: "middle" })
    + `<g stroke="${INK.TICK}" stroke-width="1">${ticks}</g>`
    + `<rect x="${cx - 1.5}" y="${G.TRACK_TOP}" width="3" height="${travel}" rx="1.5" fill="${INK.RAIL}"/>`
    + `<rect data-fill x="${cx - 1.5}" y="${r2(y)}" width="3" height="${r2(G.TRACK_BOTTOM - y)}" rx="1.5" fill="${INK.RAIL_FILL}"/>`
    + `<g data-cap transform="translate(0 ${r2(y - G.TRACK_BOTTOM)})">${capShape(cx, G.TRACK_BOTTOM, 34, 14, true)}</g>`
    + `<rect class="ml-hit" x="${cx - 26}" y="${G.TRACK_TOP - 10}" width="52" height="${travel + 20}" fill="transparent"/>`
    + numberText(cx, G.FADER_VALUE, 17, value, unit, { anchor: "middle", attr: ` data-fader-value="${key}"` })
    + `</g>`;
}

function slider(key, name, [x0, x1], n, value, unit) {
  const r0 = x0 + 6;
  const r1 = x1 - 5;
  const x = r0 + (r1 - r0) * n;
  return `<g class="ml-slider" data-slider="${key}" data-r0="${r0}" data-r1="${r1}">`
    + txt(x0, G.SECONDARY_LABEL, 12.5, name, { fill: INK.SECONDARY })
    + numberText(x1, G.SECONDARY_LABEL - 1, 18, value, unit, { attr: ` data-slider-value="${key}"` })
    + `<rect x="${r0}" y="${G.SLIDER_Y - 1.5}" width="${r1 - r0}" height="3" rx="1.5" fill="${INK.RAIL}"/>`
    + `<rect data-fill x="${r0}" y="${G.SLIDER_Y - 1.5}" width="${r2(x - r0)}" height="3" rx="1.5" fill="${INK.RAIL_FILL}"/>`
    + `<g data-cap transform="translate(${r2(x - r0)} 0)">${capShape(r0, G.SLIDER_Y, 22, 16, false)}</g>`
    + `<rect class="ml-hit" x="${r0 - 8}" y="${G.SLIDER_Y - 11}" width="${r1 - r0 + 16}" height="22" fill="transparent"/>`
    + `</g>`;
}

function checkbox(key, x, name, on) {
  const y = G.FOOTER_Y;
  return `<g class="ml-check" data-check="${key}" data-on="${on}">`
    + `<rect class="ml-check__off" x="${x + 0.6}" y="${y - 6.4}" width="12.8" height="12.8" rx="2.4" fill="none" stroke="${INK.AUX}" stroke-width="1.2"/>`
    + `<g class="ml-check__on"><rect x="${x}" y="${y - 7}" width="14" height="14" rx="3" fill="#CCCCCC"/>`
    + `<polyline points="${x + 3.5},${y + 0.2} ${x + 6.2},${y + 3} ${x + 10.8},${y - 3.2}" fill="none" stroke="#161616" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></g>`
    + txt(x + 22, y, 13, name, { attrs: ' class="ml-check__label"' })
    + `<rect class="ml-hit" x="${x - 3}" y="${y - 11}" width="${28 + name.length * 7.4}" height="22" fill="transparent"/>`
    + `</g>`;
}

function powerIcon() {
  const [x, y, r] = [G.RIGHT - 8, G.HEADER_Y, 7];
  const a0 = (-50 * Math.PI) / 180;
  const a1 = (230 * Math.PI) / 180;
  const p0 = [x + r * Math.cos(a0), y + r * Math.sin(a0)];
  const p1 = [x + r * Math.cos(a1), y + r * Math.sin(a1)];
  return `<g class="ml-power" data-power><path d="M${r2(p0[0])} ${r2(p0[1])} A${r} ${r} 0 1 1 ${r2(p1[0])} ${r2(p1[1])}" fill="none" stroke-width="1.6" stroke-linecap="round"/>`
    + `<line x1="${x}" y1="${y - r - 1.5}" x2="${x}" y2="${y - 1}" stroke-width="1.6" stroke-linecap="round"/>`
    + `<rect class="ml-hit" x="${x - 14}" y="${y - 14}" width="28" height="28" fill="transparent"/></g>`;
}

function chevron(x, y, dir) {
  return `<polyline points="${x - 2.5 * dir},${y - 5} ${x + 2.5 * dir},${y} ${x - 2.5 * dir},${y + 5}" fill="none" stroke="${INK.AUX}" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>`;
}

function pluginSvg(track, logoRel) {
  const logo = svgSize(logoRel);
  const logoWidth = (30 * logo.width) / logo.height;
  const hr = (y) => `<line x1="${G.LEFT}" y1="${y}" x2="${G.RIGHT}" y2="${y}"/>`;
  const drive = track.drive_db;
  const levelZones = [[-12, INK.GREEN], [-6, INK.YELLOW], [-1, INK.ORANGE], [0, INK.RED]];
  const momentaryZones = [[-18, INK.GREEN], [-12, INK.YELLOW], [-8, INK.ORANGE], [0, INK.RED]];
  const dash = [];
  for (const [, label] of [[0, "0"], [0.5, "6"], [1, "12"]]) {
    const y = G.TRACE_TOP + (G.TRACE_BOTTOM - G.TRACE_TOP) * ({ 0: 0, 6: 0.5, 12: 1 })[label];
    dash.push(`<line class="ml-grid" x1="${G.MONITOR_X}" y1="${y}" x2="${G.TRACE_RIGHT}" y2="${y}"/>`);
    dash.push(txt(G.RIGHT - 4, y, 10, label, { anchor: "middle", attrs: ` data-grid-label="${label}"` }));
  }
  const scale = [-24, -12, -6, 0]
    .map((db) => {
      const x = r2(meterX(db));
      return `<line x1="${x}" y1="${G.SCALE_Y - 9}" x2="${x}" y2="${G.SCALE_Y - 6}" stroke="${INK.AUX}"/>` + txt(x, G.SCALE_Y, 10, db === 0 ? "0" : signed(db, 0), { anchor: "middle" });
    })
    .join("");
  const ceilingX = r2(meterX(-1));
  const lufsIdle = `${MINUS}${MINUS}.${MINUS}`;
  const flat = Array.from({ length: 2 }, (_, i) => `${i ? "L" : "M"}${i ? G.TRACE_RIGHT : G.MONITOR_X} ${G.TRACE_TOP}`).join(" ");
  const releaseN = ((2 - 1) / 999) ** 0.25;
  const lookaheadN = (0.75 - 0.5) / 9.5;

  return `<svg class="ml-plugin__svg" viewBox="0 0 700 496" role="presentation" aria-hidden="true" focusable="false">
<rect width="700" height="496" fill="${INK.SURFACE}"/>
<image href="${logoRel}" x="${G.LEFT}" y="${G.HEADER_Y - 15}" width="${r2(logoWidth)}" height="30"/>
<g stroke="${INK.SEPARATOR}" stroke-width="1">${hr(G.RULE_TOP)}${hr(G.RULE_MIDDLE)}${hr(G.RULE_BOTTOM)}<line x1="${G.DIVIDER_X}" y1="90" x2="${G.DIVIDER_X}" y2="330"/></g>
<g class="ml-presets"><g class="ml-arrow" data-preset-step="-1">${chevron(G.PRESET_CENTER - 72, G.HEADER_Y, -1)}<rect class="ml-hit" x="${G.PRESET_CENTER - 85}" y="${G.HEADER_Y - 13}" width="26" height="26" fill="transparent"/></g>
${txt(G.PRESET_CENTER, G.HEADER_Y, 13.5, PRESETS[0][0], { weight: 500, fill: INK.TEXT, anchor: "middle", attrs: " data-preset-name" })}
<g class="ml-arrow" data-preset-step="1">${chevron(G.PRESET_CENTER + 72, G.HEADER_Y, 1)}<rect class="ml-hit" x="${G.PRESET_CENTER + 59}" y="${G.HEADER_Y - 13}" width="26" height="26" fill="transparent"/></g></g>
${powerIcon()}
${txt(G.LEFT, G.SHORT_TERM_LABEL, 12.5, "Short-term")}
<text x="${G.LEFT - 2}" y="${r2(118 + 0.969 * 60)}" fill="${INK.TEXT}"><tspan font-size="60" data-short-term>${lufsIdle}</tspan><tspan dx="6" dy="2" font-size="10.5" fill="${INK.AUX}">LUFS</tspan></text>
${zonedBar(G.LEFT, G.MOMENTARY_Y, G.COLUMN_END, 4, "momentary", momentaryZones)}
<line data-peak="momentary" x1="-10" y1="${G.MOMENTARY_Y - 4}" x2="-10" y2="${G.MOMENTARY_Y + 8}" stroke="${INK.TEXT}" stroke-width="1.5"/>
${txt(G.LEFT, G.MOMENTARY_Y + 18, 10.5, "Momentary")}
${txt(G.COLUMN_END, G.MOMENTARY_Y + 18, 10.5, `${MINUS}36 → 0`, { anchor: "end" })}
${["Integrated", "Peak", "PLR"].map((name, i) => txt(G.LEFT, G.STATS_Y[i], 12.5, name, { fill: INK.SECONDARY })).join("")}
${numberText(G.COLUMN_END, G.STATS_Y[0], 16, lufsIdle, "LUFS", { attr: ' data-stat="integrated"' })}
${numberText(G.COLUMN_END, G.STATS_Y[1], 16, `${MINUS}∞`, "dBTP", { attr: ' data-stat="peak"' })}
${numberText(G.COLUMN_END, G.STATS_Y[2], 16, lufsIdle, "dB", { attr: ' data-stat="plr"' })}
${fader("drive", "Drive", G.DRIVE_X, drive / 30, signed(drive, 1, true), "dB")}
${fader("ceiling", "Ceiling", G.CEILING_X, 29 / 30, signed(-1, 1), "dBTP")}
${txt(G.MONITOR_X, G.IN_Y + 4.5, 11.5, "IN", { fill: INK.SECONDARY })}
${zonedBar(G.METER_X0, G.IN_Y, G.METER_X1, 4, "in-0", levelZones)}${zonedBar(G.METER_X0, G.IN_Y + 8, G.METER_X1, 4, "in-1", levelZones)}
<line data-peak="in-0" x1="-10" y1="${G.IN_Y - 1}" x2="-10" y2="${G.IN_Y + 5}" stroke="${INK.TEXT}" stroke-width="1.5"/><line data-peak="in-1" x1="-10" y1="${G.IN_Y + 7}" x2="-10" y2="${G.IN_Y + 13}" stroke="${INK.TEXT}" stroke-width="1.5"/>
${txt(G.RIGHT, G.IN_Y + 5, 13.5, `${MINUS}∞`, { weight: 500, fill: INK.TEXT, anchor: "end", attrs: ' data-level="in"' })}
${txt(G.MONITOR_X, G.OUT_Y + 4.5, 11.5, "OUT", { fill: INK.SECONDARY })}
${zonedBar(G.METER_X0, G.OUT_Y, G.METER_X1, 4, "out-0", levelZones)}${zonedBar(G.METER_X0, G.OUT_Y + 8, G.METER_X1, 4, "out-1", levelZones)}
<line data-peak="out-0" x1="-10" y1="${G.OUT_Y - 1}" x2="-10" y2="${G.OUT_Y + 5}" stroke="${INK.TEXT}" stroke-width="1.5"/><line data-peak="out-1" x1="-10" y1="${G.OUT_Y + 7}" x2="-10" y2="${G.OUT_Y + 13}" stroke="${INK.TEXT}" stroke-width="1.5"/>
<line x1="${ceilingX}" y1="${G.OUT_Y - 3}" x2="${ceilingX}" y2="${G.OUT_Y + 15}" stroke="${INK.TEXT}" stroke-width="1.5"/>
${txt(G.RIGHT, G.OUT_Y + 5, 13.5, `${MINUS}∞`, { weight: 500, fill: INK.TEXT, anchor: "end", attrs: ' data-level="out"' })}
${txt(G.MONITOR_X, G.SCALE_Y, 10, "dBFS")}${scale}
${txt(G.MONITOR_X, G.GR_LABEL, 12.5, "Gain reduction", { fill: INK.SECONDARY })}
${numberText(G.RIGHT, G.GR_LABEL - 2, 22, "0.0", "dB", { attr: " data-reduction" })}
<rect x="${G.MONITOR_X}" y="${G.TRACE_TOP}" width="${G.TRACE_RIGHT - G.MONITOR_X}" height="${G.TRACE_BOTTOM - G.TRACE_TOP}" fill="#0C0C0C"/>
<g stroke="#2A2A2A" stroke-width="1" stroke-dasharray="2 3">${dash.filter((d) => d.startsWith("<line")).join("")}</g>
${dash.filter((d) => d.startsWith("<text")).join("")}
${txt(G.MONITOR_X, G.TRACE_BOTTOM + 16, 10, `${MINUS}6 s`)}${txt(G.TRACE_RIGHT, G.TRACE_BOTTOM + 16, 10, "now", { anchor: "end" })}
<path data-trace-fill d="${flat} L${G.TRACE_RIGHT} ${G.TRACE_TOP} Z" fill="rgb(255 255 255 / 0.02)"/>
<path data-trace d="${flat}" fill="none" stroke="#D8D8D8" stroke-width="1.3" stroke-linejoin="round"/>
<circle data-trace-dot cx="${G.TRACE_RIGHT}" cy="${G.TRACE_TOP}" r="2.5" fill="${INK.TEXT}"/>
${slider("release", "Release", G.SECONDARY[0], releaseN, "2.0", "ms")}
${slider("lookahead", "Lookahead", G.SECONDARY[1], lookaheadN, "0.75", "ms")}
${slider("guard", "Guard", G.SECONDARY[2], 1, "Off", "")}
${checkbox("truepeak", G.SWITCHES_X[0], "True Peak", true)}${checkbox("adaptive", G.SWITCHES_X[1], "Adaptive", true)}${checkbox("listen", G.SWITCHES_X[2], "Listen", false)}${checkbox("match", G.SWITCHES_X[3], "Match", false)}
<text x="${G.RIGHT}" y="${mid(G.FOOTER_Y, 12.5)}" font-size="12.5" text-anchor="end"><tspan fill="${INK.AUX}">Latency</tspan><tspan dx="8" fill="${INK.SECONDARY}">1.29 ms</tspan></text>
<g stroke="${INK.TICK}" stroke-width="1"><line x1="696" y1="494" x2="698" y2="492"/><line x1="692" y1="494" x2="698" y2="488"/></g>
</svg>`;
}

// ------------------------------------------------------------------ VirtualDJ skin (crates/vdj/skin)

function vdjSkin(track) {
  const drive = track.drive_db;
  const faderX = (n) => r2(10 + n * (254 - 10));
  const sprite = "assets/vdj/skin.svg";
  const part = (x, y, w, h, sx, sy, attrs = "") =>
    `<svg x="${x}" y="${y}" width="${w}" height="${h}" viewBox="${sx} ${sy} ${w} ${h}"${attrs}><image href="${sprite}" width="320" height="885"/></svg>`;
  return `<svg class="ml-vdj__svg" viewBox="0 0 320 184" role="presentation" aria-hidden="true" focusable="false">
<image href="${sprite}" width="320" height="885"/>
<g class="ml-vdj__power" data-vdj-power>${part(290, 15, 18, 18, 290, 215, ' class="ml-vdj__on"')}<rect class="ml-hit" x="286" y="11" width="26" height="26" fill="transparent"/></g>
<g class="ml-vdj__arrow" data-preset-step="-1">${part(110, 16, 16, 16, 110, 216, ' class="ml-vdj__hover"')}<rect class="ml-hit" x="106" y="12" width="24" height="24" fill="transparent"/></g>
<g class="ml-vdj__arrow" data-preset-step="1">${part(214, 16, 16, 16, 214, 216, ' class="ml-vdj__hover"')}<rect class="ml-hit" x="210" y="12" width="24" height="24" fill="transparent"/></g>
<text x="170" y="29" text-anchor="middle" font-size="15" fill="#E5E5E5" data-preset-name>Balanced</text>
<text x="264" y="77" text-anchor="end" font-size="15" fill="#E5E5E5" data-vdj-value="drive">+${drive.toFixed(1)} dB</text>
<text x="264" y="133" text-anchor="end" font-size="15" fill="#E5E5E5" data-vdj-value="ceiling">-1.0 dBTP</text>
<g class="ml-vdj__slider" data-vdj-slider="drive" data-y="89">${part(faderX(drive / 30), 89, 10, 14, 0, 790, " data-knob")}<rect class="ml-hit" x="4" y="83" width="266" height="26" fill="transparent"/></g>
<g class="ml-vdj__slider" data-vdj-slider="ceiling" data-y="145">${part(faderX(29 / 30), 145, 10, 14, 0, 790, " data-knob")}<rect class="ml-hit" x="4" y="139" width="266" height="26" fill="transparent"/></g>
<svg x="296" y="64" width="6" height="95" viewBox="30 790 6 95" preserveAspectRatio="none"><clipPath id="ml-vdj-level"><rect data-vdj-level x="30" y="885" width="6" height="0"/></clipPath><image href="${sprite}" width="320" height="885" clip-path="url(#ml-vdj-level)"/></svg>
</svg>`;
}

// ------------------------------------------------------------------ terminal (ANSI to spans)

function ansiHtml(text) {
  const CLASSES = { 2: "t-dim", 1: "t-bold", 32: "t-green", 33: "t-yellow", 31: "t-red", 36: "t-cyan" };
  let out = "";
  let open = [];
  let last = 0;
  const re = /\x1b\[([0-9;]*)m/g;
  let m;
  const flush = (chunk) => {
    if (!chunk) return;
    out += open.length ? `<span class="${open.join(" ")}">${esc(chunk)}</span>` : esc(chunk);
  };
  while ((m = re.exec(text))) {
    flush(text.slice(last, m.index));
    last = re.lastIndex;
    for (const code of (m[1] || "0").split(";").map(Number)) {
      if (code === 0) open = [];
      else if (CLASSES[code] && !open.includes(CLASSES[code])) open.push(CLASSES[code]);
    }
  }
  flush(text.slice(last));
  return out;
}

// ------------------------------------------------------------------ demo tracks

function demoTracks(rel) {
  const demo = readJson(rel);
  if (!Array.isArray(demo.tracks) || demo.tracks.length === 0) fail(`${rel} has no tracks`);
  return demo;
}

/** The meters at one moment of a track (a poster frame for the plugin window before playback). */
function stillOf(track, seconds) {
  const meters = readJson(track.meters);
  const i = Math.min(meters.frames - 1, Math.round(seconds * meters.fps));
  const at = (series) => series[i] / 10;
  const window = (series, n) => series.slice(Math.max(0, i - n + 1), i + 1);
  const holdMax = (series, s) => Math.max(...window(series, Math.round(s * meters.fps))) / 10;
  return {
    // Peak envelope from 24 seconds of measured stereo input. Never fetch MP3s on page load.
    envelope: Array.from({ length: 112 }, (_, bin) => {
      const from = Math.floor(bin * meters.frames / 112);
      const to = Math.floor((bin + 1) * meters.frames / 112);
      const peak = Math.max(...meters.in[0].slice(from, to), ...meters.in[1].slice(from, to));
      return Math.max(1, Math.round(48 * 10 ** (peak / 200)));
    }),
    frame: i,
    shortTerm: at(meters.st.on),
    momentary: at(meters.mom.on),
    momentaryPeak: holdMax(meters.mom.on, 1.5),
    integrated: at(meters.int.on),
    truePeak: holdMax(meters.tp.on, 1.5),
    in: [holdMax(meters.in[0], 0.05), holdMax(meters.in[1], 0.05)],
    inPeak: [holdMax(meters.in[0], 1.5), holdMax(meters.in[1], 1.5)],
    out: [holdMax(meters.out[0], 0.05), holdMax(meters.out[1], 0.05)],
    outPeak: [holdMax(meters.out[0], 1.5), holdMax(meters.out[1], 1.5)],
    reduction: holdMax(meters.gr, 1.5),
    trace: window(meters.gr, 288),
  };
}

// ------------------------------------------------------------------ brand marks (site/CREDITS.md)

// The build bundles this module, so the folder comes from the engine root, not import.meta.url.
const LOGO_DIR = () => join(process.env.GVASTE_ROOT ?? process.cwd(), "kit", "miniloud", "logos");

function logoSvg(name, className = "brand-logo") {
  return readFileSync(join(LOGO_DIR(), `${name}.svg`), "utf8")
    .replace(/<title>[^<]*<\/title>/, "")
    .replace("<svg ", `<svg class="${className}" aria-hidden="true" focusable="false" `)
    .trim();
}

function download(block) {
  const d = block?.download ?? {};
  return {
    other: d.other ?? "",
    notesJson: jsonScript(d.notes ?? {}),
  };
}

// ------------------------------------------------------------------ sections

function prepareStage(raw) {
  const block = raw.stage ?? fail("stage is required when the stage section is selected");
  const title = need(block, "title", "stage");
  const bench = benchData(raw.bench?.data ?? "assets/data/bench.json");
  const n = bench.bench.limiters.length;
  const figures = (block.figures ?? []).map((item, index) => {
    const f = figureValue(need(item, "value", `stage.figures[${index}]`), bench);
    const extra = item.best && soleBest(f.row, bench.bench.ours) ? String(item.best).replace("{n}", n) : "";
    return { value: f.value, unit: f.unit, label: need(item, "label", `stage.figures[${index}]`), extra };
  });
  if (figures.length && (figures.length < 2 || figures.length > 4)) fail("stage.figures needs 2 to 4 items");
  const demo = demoTracks(raw.hear?.demo ?? "assets/demo/demo.json");
  const first = demo.tracks[0];
  const actions = block.actions.filter((action) => !action.download || raw.install.available);
  return {
    ...block,
    title,
    lede: block.lede ?? "",
    note: raw.install.available ? (block.note ?? "") : (block.previewNote ?? block.note ?? ""),
    formatsLine: (block.formats ?? []).map(esc).join(' <span aria-hidden="true">·</span> ').replace("®", "<sup>®</sup>"),
    actions: actions.map((a, i) => ({
      label: need(a, "label", `stage.actions[${i}]`),
      href: need(a, "href", `stage.actions[${i}]`),
      primary: a.primary === true,
      download: a.download === true,
      iconSvg: a.icon ? logoSvg(a.icon, "button-logo") : "",
    })),
    dl: download(block),
    preview: !raw.install.available,
    mascotSvg: inlineSvg("assets/brand/mascot.svg", "mascot-body"),
    figures,
    hasFigures: figures.length > 0,
    play: block.play ?? "Listen",
    trackTitle: first.title,
    trackArtist: first.artist,
  };
}

function prepareHear(raw) {
  const block = raw.hear ?? fail("hear is required when the hear section is selected");
  const demo = demoTracks(need(block, "demo", "hear"));
  const tracks = demo.tracks.map((t, index) => ({
    ...t,
    index,
    checked: index === 0,
    beforeLufs: signed(t.before.lufs, 1),
    afterLufs: signed(t.after.lufs, 1),
    beforePeak: signed(t.before.true_peak_dbtp, 2, true),
    afterPeak: signed(t.after.true_peak_dbtp, 2, true),
    drive: signed(t.drive_db, 1, true),
    still: stillOf(t, 12),
  }));
  // Same inputs on both sides: the MINILOUD file is the original excerpt, processed; both are
  // encoded with the same settings. This is the comparison contract (provenance.sameInput).
  const config = {
    drives: demo.drives_db,
    ceiling: demo.ceiling_dbtp,
    presets: PRESETS,
    tracks: tracks.map((t) => ({
      slug: t.slug, title: t.title, artist: t.artist, duration: t.duration_s,
      original: t.original, miniloud: t.miniloud, meters: t.meters, drive: t.drive_db,
      before: t.before, after: t.after, still: t.still,
    })),
  };
  return {
    ...block,
    title: need(block, "title", "hear"),
    tracks,
    first: tracks[0],
    duration: `0:${String(Math.round(tracks[0].duration_s)).padStart(2, "0")}`,
    pluginSvg: pluginSvg(tracks[0], "assets/brand/logo.svg"),
    wordmarkSvg: inlineSvg("assets/brand/wordmark.svg", "ml-onoff__wordmark"),
    configJson: jsonScript(config),
  };
}

const BADGE_ICONS = {
  plug: '<path d="M9 7V3M15 7V3M7 7h10v4a5 5 0 0 1-10 0zM12 16v5"/>',
  disc: '<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="2.5"/>',
  app: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18"/>',
  terminal: '<path d="M5 7l5 5-5 5M12 18h7"/>',
  desktop: '<rect x="3" y="4" width="18" height="12" rx="1.5"/><path d="M8 20h8M12 16v4"/>',
};

/** The Process files mock: three views of the app's batch panel, from measured data
 * (tools/batch-mock.mjs). "Folder" is shown mid-run at "7 of 12", with the waveform of the file in
 * progress; one row is shown as skipped, with a reason the batch engine really gives. "CDJ USB" and
 * "Convert" show the file list before Start; their statuses follow the app's rules per extension
 * (crates/standalone: usb::supported, convert::extension). Their extensions are an example mix. */
const MOCK_EXTENSIONS = ["flac", "flac", "m4a", "flac", "wav", "flac", "flac", "mp3", "flac", "flac", "m4a", "flac"];
const LOSSLESS = new Set(["flac", "wav", "aif", "aiff"]);

/** One waveform as the app draws it: a vertical line per column, min to max. viewBox 0 0 N 40. */
function wavePath(wave) {
  return wave.map(([lo, hi], i) => `M${i + 0.5} ${(20 - hi * 0.18).toFixed(1)}V${(20 - lo * 0.18).toFixed(1)}`).join("");
}

function clock(seconds) {
  const s = Math.floor(seconds);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

function batchMock(rel) {
  const data = readJson(rel);
  const OPEN_AT = 6;
  const SHARE = 0.42;
  const SKIPPED = 3;
  const files = data.files.map((f, i) => {
    const result = `${signed(f.before, 1)} → ${signed(f.after, 1)} LUFS`;
    const skipped = i === SKIPPED;
    const reason = skipped ? "6 channels (mono and stereo only)" : "";
    const state = skipped && i < OPEN_AT ? "skipped" : i < OPEN_AT ? "done" : i === OPEN_AT ? "working" : "waiting";
    const statusHtml =
      state === "done" ? `<i class="ml-batch__ok"></i>${esc(result)}`
      : state === "working" ? `<span class="ml-batch__bar"><i style="width:${SHARE * 100}%"></i></span>${SHARE * 100}%`
      : state === "skipped" ? `Skipped: ${esc(reason)}`
      : "Waiting";
    const name = skipped ? f.name.replace(/\.mp3$/, " (stems).wav") : f.name;
    return { name, state, result: skipped ? "" : result, reason, statusHtml, seconds: f.seconds, path: wavePath(f.wave) };
  });
  const titles = data.files.map((f) => f.name.replace(/\.mp3$/, ""));
  const usbFiles = titles.map((t, i) => {
    const ext = MOCK_EXTENSIONS[i % MOCK_EXTENSIONS.length];
    const lossless = LOSSLESS.has(ext);
    return { name: `Contents\\GVASTE\\${t}.${ext}`, status: lossless ? ext.toUpperCase() : `${ext.toUpperCase()} · unchanged`, lossless };
  });
  const convertFiles = titles.map((t, i) => {
    const ext = MOCK_EXTENSIONS[i % MOCK_EXTENSIONS.length];
    return { name: `${t}.${ext}`, status: ext === "flac" ? "FLAC · keep / resample" : `${ext.toUpperCase()} → WAV` };
  });
  const lossless = usbFiles.filter((f) => f.lossless).length;
  const active = files[OPEN_AT];
  return {
    folder: data.folder,
    format: data.format,
    drive: signed(data.drive_db, 1, true).replace(MINUS, "-"),
    count: files.length,
    doneCount: OPEN_AT,
    finished: `${OPEN_AT - 1} done · 1 skipped`,
    percent: Math.round((100 * (OPEN_AT + SHARE)) / files.length),
    files,
    active: { name: active.name, path: active.path, share: SHARE * 100, clock: `${clock(active.seconds * SHARE)} / ${clock(active.seconds)}` },
    columns: data.files[0].wave.length,
    usb: { files: usbFiles, lossless, other: usbFiles.length - lossless },
    convert: { files: convertFiles, lossy: convertFiles.filter((f) => !f.status.startsWith("FLAC")).length },
  };
}

function prepareFormats(raw) {
  const block = raw.formats ?? fail("formats is required when the formats section is selected");
  const demo = demoTracks(raw.hear?.demo ?? "assets/demo/demo.json");
  const track = demo.tracks[0];
  const transcript = readJson(need(block.cli ?? {}, "transcript", "formats.cli"));
  const steps = transcript.steps.map((step) => ({
    command: step.command,
    outputHtml: ansiHtml(step.ansi),
  }));
  return {
    ...block,
    title: need(block, "title", "formats"),
    systemIcon: logoSvg("windows", "badge-logo"),
    badges: (block.badges ?? []).map((b, i) => ({
      name: need(b, "name", `formats.badges[${i}]`),
      note: b.note ?? "",
      iconSvg: b.icon === "windows" ? logoSvg("windows", "badge-logo") : `<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">${BADGE_ICONS[b.icon] ?? BADGE_ICONS.app}</svg>`,
    })),
    vdjSvg: vdjSkin(track),
    appDrive: signed(track.drive_db, 1, true).replace(MINUS, "-"),
    batch: batchMock(block.app?.batch ?? "assets/demo/batch.json"),
    steps,
    windowTitle: block.cli?.window ?? "Terminal",
  };
}

function prepareBench(raw) {
  const block = raw.bench ?? fail("bench is required when the bench section is selected");
  const data = benchData(need(block, "data", "bench"));
  const tracks = readJson(need(block, "tracks", "bench"));
  const { bench } = data;
  if (tracks.limiters.join() !== bench.limiters.join()) fail("bench-tracks.json does not match bench.json; run tools/bench-tracks.mjs");
  const others = bench.limiters.filter((n) => n !== bench.ours);
  const summary = {};
  for (const kind of ["over", "reach"]) {
    for (const target of bench.targets_lufs) {
      const row = data.find(data.music(String(target)), METRIC_PREFIX[kind]);
      summary[`${kind}${target}`] = { values: row.values, best: row.best, metric: row.metric };
    }
  }
  for (const kind of ["latency", "speed"]) {
    const row = data.find(data.perf, METRIC_PREFIX[kind]);
    summary[kind] = { values: row.values, best: row.best };
  }
  const chart = {
    ours: bench.ours,
    limiters: bench.limiters,
    tracks: bench.tracks,
    ceiling: bench.ceiling_db,
    tolerance: tracks.tp_tolerance_db,
    targets: bench.targets_lufs,
    perTrack: tracks.targets,
    summary,
  };
  return {
    ...block,
    title: need(block, "title", "bench"),
    available: raw.install.available,
    othersCount: others.length,
    tableHtml: benchTable(data),
    note: `${bench.tracks} songs, 48 kHz, ceiling ${signed(bench.ceiling_db, 0)} dBTP. The 8× FIR meter allows up to ${tracks.tp_tolerance_db} dB over the ceiling. Each limiter uses its defaults except drive, ceiling and true-peak mode. Bold values lead the row.`,
    chartJson: jsonScript(chart),
  };
}

function prepareInstall(raw) {
  const block = raw.install ?? fail("install is required when the install section is selected");
  const main = need(block, "main", "install");
  return {
    ...block,
    title: block.available ? block.title : block.preview.title,
    lede: block.available ? block.lede : block.preview.lede,
    licenseText: block.available ? "" : readText("../LICENSE.md"),
    main: { label: need(main, "label", "install.main"), href: need(main, "href", "install.main"), other: main.other ?? "" },
    actionIcon: block.action?.icon ? logoSvg(block.action.icon, "button-logo") : "",
    separate: { title: block.separate?.title ?? "", items: (block.separate?.items ?? []).map((a, i) => ({ name: need(a, "name", `install.separate.items[${i}]`), file: need(a, "file", `install.separate.items[${i}]`), href: block.available ? need(a, "href", `install.separate.items[${i}]`) : "" })) },
    paths: { title: block.paths?.title ?? "", items: (block.paths?.items ?? []).map((p, i) => ({ name: need(p, "name", `install.paths.items[${i}]`), step: need(p, "step", `install.paths.items[${i}]`), to: p.to ?? "", then: p.then ?? "" })) },
    other: need(block, "other", "install"),
    license: need(block, "license", "install"),
  };
}

/** The header shows the logo lockup (brand.lockup, an SVG next to site.yaml) inline, so it stays
 * sharp and its mascot can blink. */
export function decorateView(view, raw) {
  const lockup = raw?.brand?.lockup;
  if (!lockup) return view;
  return { ...view, brand: { ...view.brand, lockupSvg: inlineSvg(lockup, "brand-lockup__svg") } };
}

export const MINILOUD_PREPARERS = {
  stage: (raw) => prepareStage(raw),
  hear: (raw) => prepareHear(raw),
  formats: (raw) => prepareFormats(raw),
  bench: (raw) => prepareBench(raw),
  install: (raw) => prepareInstall(raw),
};
