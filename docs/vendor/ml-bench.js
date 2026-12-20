/* MINILOUD page: the benchmark chart. Data: the JSON block next to the chart, built from
 * assets/data/bench.json and bench-tracks.json (free limiters only). Rows sort best first and
 * move when the view changes; each song is a dot that slides between views. Values on hover,
 * tap or focus. With reduced motion everything appears in place. */

const root = document.querySelector("[data-ml-bench]");
const dataEl = document.querySelector("[data-ml-bench-data]");
const data = dataEl ? JSON.parse(dataEl.textContent) : null;
const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");

const MINUS = "−";
const signed = (v, d = 1) => {
  const x = Math.abs(v) < 0.5 * 10 ** -d ? 0 : v;
  return (x < 0 ? MINUS : "") + Math.abs(x).toFixed(d);
};
const clamp = (v, lo, hi) => Math.min(Math.max(v, lo), hi);
const ROW_PITCH = 34;

function el(tag, className, attrs = {}) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
  return node;
}

// ------------------------------------------------------------------ the views

function views(d) {
  const n = d.tracks;
  const tol = d.tolerance;
  const song = (i) => `song ${i + 1}`;
  const reachedCount = (name, t) => d.perTrack[t][name].filter((r) => !r.reached).length;
  return {
    over: {
      tab: "Peaks over the ceiling",
      caption: `Each dot shows a song’s highest peak (8× FIR). We count peaks more than ${tol} dB above ${signed(d.ceiling, 0)} dBTP.`,
      targets: true,
      kind: "dots",
      domain: [-1.5, 1.2],
      ticks: [[-1.5, `${MINUS}1.5`, "minor"], [-1, `${MINUS}1`], [-0.5, `${MINUS}0.5`, "minor"], [0, "ceiling"], [0.5, "+0.5", "minor"], [1, "+1 dB"]],
      zone: [tol, 1.2],
      line: 0,
      order: (t) => (a, b) => d.summary[`over${t}`].values[a] - d.summary[`over${t}`].values[b] || worst(a, t) - worst(b, t),
      value: (name, t) => `${d.summary[`over${t}`].values[name]} of ${n}`,
      mean: () => null,
      dots: (name, t) => d.perTrack[t][name].map((r) => ({ v: r.tp_over_db, bad: r.tp_over_db > tol })),
      dotText: (name, t, i, { v }) => {
        const peak = v === 0 ? "at the ceiling" : `${Math.abs(v).toFixed(3)} dB ${v > 0 ? "above" : "below"} the ceiling`;
        return `${name}, ${song(i)} · ${peak}${v > 0 && v <= tol ? " (within tolerance)" : ""}`;
      },
      rowText: (name, t) => `${name}: ${d.summary[`over${t}`].values[name]} of ${n} songs above tolerance at ${t} LUFS.`,
      legend: [["", "a song"], ["is-zone", "above tolerance"]],
    },
    reach: {
      tab: "Not loud enough",
      caption: "Each square is a song. Red: the limiter could not make it that loud.",
      targets: true,
      kind: "cells",
      order: (t) => (a, b) => d.summary[`reach${t}`].values[a] - d.summary[`reach${t}`].values[b],
      value: (name, t) => `${d.summary[`reach${t}`].values[name]} of ${n}`,
      cells: (name, t) => d.perTrack[t][name].map((r) => !r.reached),
      rowText: (name, t) => `${name}: ${d.summary[`reach${t}`].values[name]} of ${n} songs could not get ${t} LUFS loud.`,
      legend: [],
    },
    latency: {
      tab: "Delay",
      caption: "The delay each limiter adds, at 48 kHz. Shorter is better for live use.",
      targets: false,
      kind: "bars",
      max: () => Math.max(...Object.values(d.summary.latency.values)) * 1.04,
      bar: (name) => d.summary.latency.values[name],
      order: () => (a, b) => d.summary.latency.values[a] - d.summary.latency.values[b],
      value: (name) => `${d.summary.latency.values[name].toFixed(2)} ms`,
      rowText: (name) => `${name}: ${d.summary.latency.values[name].toFixed(2)} milliseconds of delay.`,
      legend: [],
    },
    speed: {
      tab: "Speed",
      caption: "How many times faster than real time, on one core. Higher is lighter on the computer.",
      targets: false,
      kind: "bars",
      max: () => Math.max(...Object.values(d.summary.speed.values)) * 1.04,
      bar: (name) => d.summary.speed.values[name],
      order: () => (a, b) => d.summary.speed.values[b] - d.summary.speed.values[a],
      value: (name) => `${Math.round(d.summary.speed.values[name])}×`,
      rowText: (name) => `${name}: ${Math.round(d.summary.speed.values[name])} times faster than real time.`,
      legend: [],
    },
  };

  function worst(name, t) {
    return Math.max(...d.perTrack[t][name].map((r) => r.tp_over_db));
  }
}

// ------------------------------------------------------------------ chart

function build(d) {
  const V = views(d);
  const keys = Object.keys(V);
  const state = { view: "over", target: String(Math.max(...d.targets)), shown: false };
  const names = d.limiters;

  root.hidden = false;
  root.classList.add("is-waiting");
  root.replaceChildren();

  // Controls
  const controls = el("div", "bc-controls");
  const tablist = el("div", "bc-tabs", { role: "tablist", "aria-label": "What to compare" });
  const tabs = keys.map((key, i) => {
    const tab = el("button", "bc-tab", { type: "button", role: "tab", id: `bc-tab-${key}`, "aria-controls": "bc-panel", "aria-selected": String(i === 0), tabindex: i === 0 ? "0" : "-1" });
    tab.textContent = V[key].tab;
    tab.addEventListener("click", () => select(key));
    tab.addEventListener("keydown", (event) => {
      const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
      if (!step) return;
      event.preventDefault();
      const next = keys[(keys.indexOf(state.view) + step + keys.length) % keys.length];
      select(next);
      tabs[keys.indexOf(next)].focus();
    });
    tablist.append(tab);
    return tab;
  });
  const targetGroup = el("div", "bc-target", { role: "group", "aria-label": "Loudness" });
  const targetButtons = [...d.targets].sort((a, b) => a - b).map((t) => {
    const b = el("button", "", { type: "button", "aria-pressed": String(String(t) === state.target) });
    b.textContent = `${signed(t, 0)} LUFS${t === Math.max(...d.targets) ? ", very loud" : ""}`;
    b.dataset.target = String(t);
    b.addEventListener("click", () => {
      state.target = String(t);
      render(true);
    });
    targetGroup.append(b);
    return b;
  });
  controls.append(tablist, targetGroup);

  const panel = el("div", "", { role: "tabpanel", id: "bc-panel", "aria-labelledby": "bc-tab-over" });
  const caption = el("p", "bc-caption");
  const plot = el("div", "bc-plot", { role: "list", "aria-label": "Limiters" });
  plot.style.height = `${names.length * ROW_PITCH}px`;
  const rows = new Map();
  names.forEach((name) => {
    const row = el("div", `bc-row${name === d.ours ? " is-ours" : ""}`, { role: "listitem", tabindex: "0" });
    row.style.position = "absolute";
    row.style.left = "0";
    row.style.right = "0";
    row.style.top = "0";
    const label = el("span", "bc-name");
    label.textContent = name;
    const trackEl = el("div", "bc-track", { "aria-hidden": "true" });
    const zone = el("span", "bc-zone");
    const line = el("span", "bc-line");
    const bar = el("span", "bc-bar");
    const cells = el("span", "bc-cells");
    const cellEls = Array.from({ length: d.tracks }, () => cells.appendChild(el("i", "bc-cell")));
    const mean = el("span", "bc-mean");
    const dots = Array.from({ length: d.tracks }, (_, i) => {
      const dot = el("span", "bc-dot");
      dot.dataset.index = String(i);
      return dot;
    });
    trackEl.append(zone, line, bar, cells, mean, ...dots);
    const value = el("span", "bc-value num");
    row.append(label, trackEl, value);
    plot.append(row);
    rows.set(name, { row, zone, line, bar, cells, cellEls, mean, dots, value });

    const describe = () => {
      readout.textContent = V[state.view].rowText(name, state.target);
      row.classList.add("is-hot");
    };
    row.addEventListener("focus", describe);
    row.addEventListener("pointerenter", describe);
    row.addEventListener("pointerleave", () => row.classList.remove("is-hot"));
    row.addEventListener("blur", () => row.classList.remove("is-hot"));
    // Dense clusters overlap. Use the nearest centre instead of the last painted dot.
    let active = -1;
    const clearDot = () => {
      dots[active]?.classList.remove("is-hot");
      active = -1;
    };
    const showDot = (i) => {
      clearDot();
      active = i;
      dots[i].classList.add("is-hot");
      readout.textContent = V[state.view].dotText(name, state.target, i, dots[i]._value);
    };
    const nearest = (event) => {
      if (V[state.view].kind !== "dots") return;
      let distance = 9;
      let index = -1;
      dots.forEach((dot, i) => {
        const rect = dot.getBoundingClientRect();
        const d = Math.hypot(rect.left + rect.width / 2 - event.clientX, rect.top + rect.height / 2 - event.clientY);
        if (d < distance) { distance = d; index = i; }
      });
      if (index === active) return;
      if (index >= 0) showDot(index);
      else { clearDot(); describe(); }
    };
    trackEl.addEventListener("pointermove", nearest);
    trackEl.addEventListener("pointerdown", nearest);
    trackEl.addEventListener("pointerleave", clearDot);
    row.addEventListener("blur", clearDot);
    row.addEventListener("keydown", (event) => {
      if (V[state.view].kind !== "dots") return;
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
      event.preventDefault();
      const step = event.key === "ArrowRight" ? 1 : -1;
      showDot(((active < 0 && step < 0 ? 0 : active) + step + dots.length) % dots.length);
    });
    rows.get(name).clearDot = clearDot;
  });
  const axis = el("div", "bc-axis", { "aria-hidden": "true" });
  const ticks = el("div", "bc-ticks");
  axis.append(el("span"), ticks, el("span"));
  const foot = el("div", "bc-foot");
  const legend = el("p", "bc-legend", { "aria-hidden": "true" });
  const readout = el("p", "bc-readout", { "aria-live": "polite" });
  foot.append(legend, readout);
  panel.append(caption, plot, axis, foot);
  root.append(controls, panel);

  function select(key) {
    if (key !== state.view && state.shown) {
      plot.classList.remove("is-changing");
      void plot.offsetWidth;
      plot.classList.add("is-changing");
    }
    state.view = key;
    tabs.forEach((tab, i) => {
      const on = keys[i] === key;
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
    });
    panel.setAttribute("aria-labelledby", `bc-tab-${key}`);
    render(true);
  }

  /** Vertical offsets (px) so dots closer than about 2 % of the axis
   * sit side by side in height instead of on top of each other. */
  function spread(xs) {
    const order = xs.map((x, i) => [x, i]).sort((a, b) => a[0] - b[0]);
    const lifts = new Array(xs.length).fill(0);
    let group = [];
    const flush = () => {
      const k = group.length;
      const step = k > 1 ? Math.min(9, 20 / (k - 1)) : 0;
      group.forEach((i, j) => {
        lifts[i] = (j - (k - 1) / 2) * step;
      });
      group = [];
    };
    order.forEach(([x, i], n) => {
      if (group.length && x - order[n - 1][0] > 2.2) flush();
      group.push(i);
    });
    flush();
    return lifts;
  }

  function pct(v, [lo, hi]) {
    return (100 * (clamp(v, lo, hi) - lo)) / (hi - lo);
  }

  function render(animate) {
    const v = V[state.view];
    const t = state.target;
    targetGroup.hidden = !v.targets;
    targetButtons.forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.target === t)));
    caption.textContent = v.caption;
    readout.textContent = "";
    const order = [...names].sort(v.order(t));
    const reveal = state.shown;
    order.forEach((name, rank) => {
      const r = rows.get(name);
      r.clearDot();
      r.row.style.transform = `translateY(${rank * ROW_PITCH}px)`;
      r.value.textContent = v.value(name, t);
      r.row.setAttribute("aria-label", v.rowText(name, t));
      const delay = (i) => (animate && !reduced.matches ? `${rank * 60 + i * 18}ms` : "0ms");

      const dots = v.kind === "dots";
      r.zone.style.display = dots && v.zone ? "" : "none";
      r.line.style.display = dots && v.line !== null ? "" : "none";
      r.mean.style.display = dots && v.mean(name, t) !== null ? "" : "none";
      r.cells.style.display = v.kind === "cells" ? "" : "none";
      r.bar.style.display = v.kind === "bars" ? "" : "none";
      if (dots) {
        if (v.zone) {
          const a = pct(v.zone[0], v.domain);
          r.zone.style.left = `${a}%`;
          r.zone.style.width = `${pct(v.zone[1], v.domain) - a}%`;
        }
        if (v.line !== null) r.line.style.left = `${pct(v.line, v.domain)}%`;
        const m = v.mean(name, t);
        if (m !== null) {
          r.mean.style.setProperty("--delay", delay(12));
          r.mean.style.left = reveal ? `${pct(m, v.domain)}%` : "0%";
        }
        const dotsNow = v.dots(name, t);
        const lifts = spread(dotsNow.map((dot) => (dot.unreached ? 100 : pct(dot.v, v.domain))));
        dotsNow.forEach((dot, i) => {
          const node = r.dots[i];
          node.style.setProperty("--jy", `${lifts[i]}px`);
          node._value = dot;
          node.style.display = "";
          node.style.setProperty("--delay", delay(i));
          node.classList.toggle("is-bad", Boolean(dot.bad));
          node.classList.toggle("is-unreached", Boolean(dot.unreached));
          node.style.left = reveal ? (dot.unreached ? "100%" : `${pct(dot.v, v.domain)}%`) : "0%";
        });
      } else {
        r.dots.forEach((node) => {
          node.style.display = "none";
        });
      }
      if (v.kind === "cells") {
        v.cells(name, t).forEach((bad, i) => {
          r.cellEls[i].style.setProperty("--delay", delay(i));
          r.cellEls[i].classList.toggle("is-bad", reveal && bad);
        });
      }
      if (v.kind === "bars") {
        r.bar.style.setProperty("--delay", delay(0));
        r.bar.style.width = reveal ? `${(100 * v.bar(name)) / v.max()}%` : "0%";
      }
    });

    ticks.replaceChildren();
    if (v.kind === "dots") {
      v.ticks.forEach(([value, text, minor], i) => {
        const tick = el("span", `bc-tick${i === 0 ? " is-start" : ""}${minor ? " is-minor" : ""}${i === v.ticks.length - 1 && pct(value, v.domain) > 94 ? " is-end" : ""}`);
        tick.style.left = `${pct(value, v.domain)}%`;
        tick.textContent = text;
        ticks.append(tick);
      });
    }
    legend.replaceChildren(...v.legend.map(([cls, text]) => {
      const item = el("span");
      item.append(el("i", cls), document.createTextNode(text));
      return item;
    }));
  }

  // Slideshow: every ~6 s the next view, while the chart is on screen and not in use. The active
  // tab shows the time left as a thin bar. A tab click jumps there and starts the count again.
  const AUTO_MS = 6000;
  let elapsed = 0;
  let onScreen = false;
  let busy = false;
  let lastTick = null;
  const setProgress = () => {
    tabs.forEach((tab, i) => tab.style.setProperty("--progress", keys[i] === state.view ? (elapsed / AUTO_MS).toFixed(4) : "0"));
  };
  const restart = () => {
    elapsed = 0;
    setProgress();
  };
  tabs.forEach((tab) => tab.addEventListener("click", restart));
  targetButtons.forEach((b) => b.addEventListener("click", restart));
  root.addEventListener("pointerenter", () => { busy = true; });
  root.addEventListener("pointerleave", () => { busy = root.contains(document.activeElement); });
  root.addEventListener("focusin", () => { busy = true; });
  root.addEventListener("focusout", (event) => { if (!root.contains(event.relatedTarget)) busy = false; });
  function autoTick(now) {
    const dt = lastTick === null ? 0 : Math.min(now - lastTick, 100);
    lastTick = now;
    if (onScreen && state.shown && !busy && !document.hidden) {
      elapsed += dt;
      if (elapsed >= AUTO_MS) {
        elapsed = 0;
        select(keys[(keys.indexOf(state.view) + 1) % keys.length]);
      }
      setProgress();
    }
    if (onScreen) requestAnimationFrame(autoTick);
    else lastTick = null;
  }
  if (!reduced.matches && "IntersectionObserver" in window) {
    root.classList.add("is-auto");
    new IntersectionObserver((entries) => {
      const now = entries.some((e) => e.isIntersecting);
      if (now && !onScreen) {
        onScreen = true;
        requestAnimationFrame(autoTick);
      }
      onScreen = now;
    }, { threshold: 0.3 }).observe(root);
  }

  // Draw at rest (dots at the left edge), then play the entrance when the chart scrolls in.
  render(false);
  const showNow = () => {
    state.shown = true;
    root.classList.remove("is-waiting");
    if (!reduced.matches) root.classList.add("is-animated");
    requestAnimationFrame(() => render(true));
  };
  if (reduced.matches || !("IntersectionObserver" in window)) {
    showNow();
  } else {
    root.classList.add("is-animated");
    const io = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) {
        io.disconnect();
        showNow();
      }
    }, { threshold: 0.35 });
    io.observe(root);
  }
}

if (root && data) build(data);
