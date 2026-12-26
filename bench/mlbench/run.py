"""Compare limiters at equal loudness and write bench/results/report.md.

Usage: python -m mlbench.run [--music FOLDER] [--tracks N] [--public] [--refresh]

Writes results/report.md and results/report.json (report-public.* with --public). --public also
writes the tracked files in bench/published/, the single source of every published number.

MINILOUD and every installed limiter listed in `limiters.local.toml` (see its .example) are measured
with the starting settings, fixed controls and mappings in the report. Music and program rows use fixed loudness
targets (each limiter gets the drive that reaches them), so no limiter is the reference.

--music picks one lossless track per genre folder (fixed seed), takes 30 s from 40% into the track
and normalizes it to -16 LUFS. Results of other limiters are cached in results/limiters/ while the
inputs, plugins, targets and mappings stay the same on the same day; `ours` is measured every run.
--public lists only free limiters. --refresh ignores the cache.
"""

import argparse
import datetime
import hashlib
import json
import platform
from pathlib import Path

import numpy as np
import pedalboard

from . import hosts, limiters, metrics as m, signals as s

RESULTS = Path(__file__).resolve().parents[1] / "results"
CACHE = RESULTS / "limiters"
PUBLISHED = Path(__file__).resolve().parents[1] / "published"
#: Bump when a measurement changes, so cached results are not mixed with new ones.
BENCH_VERSION = 8
CEILING = -1.0
#: True peak this close over the ceiling still counts as compliant (dB).
TP_TOLERANCE = 0.02
#: Maximum final loudness error for a scored music or program result (LU).
LU_TOLERANCE = 0.05
#: Loudness targets for program and music (integrated LUFS; inputs sit at -16 LUFS).
TARGETS_LUFS = (-11.0, -8.0)
#: RMS targets for the dense multitone (dBFS, ceiling 0).
TARGETS_RMS = (-10.5, -9.5)
#: Fixed drives for steady sines and bursts (dB into the limiter).
DRIVES = (6, 12)
UNREACHED = "not reached"


def rms_db(y):
    return float(m.db(np.sqrt(np.mean(y[:, 24000:].astype(np.float64) ** 2))))


def match_drive(lim, x, target, measure, settings, low, high, tol=0.03):
    """Drive in [low, high] where measure(output) equals target; the output rises with drive.

    Returns (drive, reached). reached is False when even the highest drive stays below the target.
    """
    f = lambda d: measure(lim.set(drive=d, **settings).process(x)) - target
    fhi = f(high)
    if fhi < 0:
        return high, False
    flo = f(low)
    if flo > 0:
        return low, True
    lo, hi, side, d = low, high, 0, high
    for _ in range(24):  # Illinois regula falsi
        d = (lo * fhi - hi * flo) / (fhi - flo)
        fd = f(d)
        if abs(fd) < tol:
            break
        if fd < 0:
            lo, flo = d, fd
            if side == -1:
                fhi /= 2
            side = -1
        else:
            hi, fhi = d, fd
            if side == 1:
                flo /= 2
            side = 1
    return d, True


def match_compliant(lim, x, target, low, high):
    """Drive that reaches the loudness target, with the ceiling setting lowered (as an engineer would)
    up to three times, within its range, to stay within TP_TOLERANCE of CEILING.

    Distortion is scored only for compliant results. Keep the initial overshoot separately.
    """
    floor = lim.ceiling_range()[0]
    ceiling, nominal_over = CEILING, None
    for attempt in range(4):
        settings = dict(ceiling=ceiling, true_peak=True)
        drive, _ = match_drive(lim, x, target, m.lufs, settings, low, high)
        y = lim.set(drive=drive, **settings).process(x)
        over = m.true_peak_db(y) - CEILING
        if nominal_over is None:
            nominal_over = over
        if over <= TP_TOLERANCE or ceiling <= floor or attempt == 3:
            break
        # A lower ceiling needs at least as much drive for the same loudness.
        ceiling, low = max(ceiling - over - 0.01, floor), drive
    loudness = m.lufs(y)
    return {"drive": round(drive, 2), "reached": abs(loudness - target) <= LU_TOLERANCE,
            "compliant": over <= TP_TOLERANCE, "lufs": round(loudness, 2),
            "ceiling_set": round(ceiling, 2), "true_peak_over_nominal": round(nominal_over, 3),
            "true_peak_over": round(over, 3), "mod_dist_db": round(m.modulation_distortion_db(x, y), 1),
            "audible_db": round(m.audible_distortion_db(x, y), 1),
            **{key: round(value, 3) if value is not None else None
               for key, value in m.level_changes_db(x, y).items()}}


def envelope(lim, length):
    lim.set(drive=12, ceiling=0, true_peak=False)
    x, _, end = s.burst(1000, 0.3, length, 2.5, -24, 0)
    g = m.gain_envelope_db(x, lim.process(x))
    return round(m.release_time_ms(g, end, 1.0), 1)


def measure(lim, programs):
    """All metrics for one limiter (CPU is timed separately, never cached)."""
    low, high = lim.drive_range()
    low = max(low, 0.0)
    r = {"program": {}, "multitone": {}, "sines": {}, "smpte": {}, "release_1db_ms": {}}
    tp = dict(ceiling=CEILING, true_peak=True)
    for name, x in programs:
        for target in TARGETS_LUFS:
            r["program"][f"{name}@{target:g}"] = match_compliant(lim, x, target, low, high)
    x = s.multitone(2.5, 0.0)
    for target in TARGETS_RMS:
        settings = dict(ceiling=0, true_peak=False)
        drive, reached = match_drive(lim, x, target, rms_db, settings, low, high)
        y = lim.set(drive=drive, **settings).process(x)
        r["multitone"][f"{target:g}"] = {"drive": round(drive, 2), "reached": reached, "rms_db": round(rms_db(y), 2),
                                         "tdn_db": round(m.multitone_tdn_db(y), 1)}
    for drive in DRIVES:
        lim.set(drive=drive, ceiling=0, true_peak=False)
        for f in (50, 1000, 10000):
            r["sines"][f"{f}Hz@{drive}dB"] = round(m.thd_n_db(lim.process(s.sine(f, 1.6, 0.0)), f), 1)
        r["smpte"][f"{drive}dB"] = round(m.smpte_imd_db(lim.process(s.smpte(1.6, 0.0))), 1)
    lim.set(drive=6, **tp)
    r["isp_true_peak_over"] = round(m.true_peak_db(lim.process(s.isp_sine(1.0, -3.0))) - CEILING, 3)
    for length in (0.005, 0.05, 0.5):
        r["release_1db_ms"][f"{int(length * 1000)}ms"] = envelope(lim, length)
    lim.set(drive=6, **tp)
    lim.process(s.noise(0.1, -40))
    r["latency_ms"] = round(lim.plugin.reported_latency_samples / s.SR * 1000, 3)
    return r


def load_programs(music, count):
    programs = [("synthetic", s.program(30.0))]
    tracks = s.pick_tracks(music, count) if music else []
    for path in tracks:
        programs.append((f"{path.parent.relative_to(music).parts[0]} / {path.stem[:40]}", s.load_excerpt(path)))
    return programs, [str(t) for t in tracks]


def cache_key(spec, tracks):
    def identity(path):
        with Path(path).open("rb") as stream:
            return {"path": str(path), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}

    return {"bench": BENCH_VERSION, "tracks": [identity(t) for t in tracks],
            "targets": [TARGETS_LUFS, TARGETS_RMS, DRIVES, CEILING], "plugin": identity(spec.path),
            "mapping": {"drive": spec.drive, "ceiling": spec.ceiling,
                        "true_peak": spec.true_peak, "fixed": spec.fixed}}


def results_for(spec, programs, tracks, refresh):
    """Measured results for one limiter, from the cache when nothing changed."""
    CACHE.mkdir(parents=True, exist_ok=True)
    path = CACHE / f"{spec.name}.json"
    key = json.loads(json.dumps(cache_key(spec, tracks)))  # as stored: tuples become lists
    if not spec.ours and not refresh and path.exists():
        cached = json.loads(path.read_text(encoding="utf-8"))
        day = datetime.date.fromtimestamp(path.stat().st_mtime)
        if cached.get("key") == key and day == datetime.date.today():
            return cached["results"]
    print(f"measuring {spec.name} ...", flush=True)
    r = measure(hosts.load(spec), programs)
    path.write_text(json.dumps({"key": key, "results": r}, indent=1), encoding="utf-8")
    return r


def power_mean_db(values):
    """Power mean: tracks with almost no limiting (about -150 dB) must not hide the bad ones."""
    return round(float(10 * np.log10(np.mean([10 ** (v / 10) for v in values]))), 2) if values else None


def rows(results, music_names):
    """(section, metric, {limiter: value}, lower_is_better); lower None = information only."""
    names = list(results)
    for target in TARGETS_LUFS:
        keys = [f"{t}@{target:g}" for t in music_names]
        if not keys:
            break
        sec = f"Music, {len(keys)} tracks, equal loudness {target:g} LUFS"
        prog = lambda n, k: results[n]["program"][k]
        yield sec, "tracks the limiter cannot make that loud", {n: sum(not prog(n, k)["reached"] for k in keys) for n in names}, True
        # Score only complete comparisons: the actual output must meet both limits for every limiter.
        common = [k for k in keys if all(prog(n, k)["reached"] and prog(n, k)["compliant"] for n in names)]
        yield sec, f"audible distortion (noise-to-mask ratio), mean over the {len(common)} tracks every limiter reaches within the ceiling (dB)", {
            n: power_mean_db([prog(n, k)["audible_db"] for k in common]) for n in names}, True
        yield sec, f"modulation distortion, power mean over the {len(common)} tracks every limiter reaches within the ceiling (dB)", {
            n: power_mean_db([prog(n, k)["mod_dist_db"] for k in common]) for n in names}, True
        for field, label in (("envelope_span_db", "50 ms envelope gain span"),
                             ("stereo_balance_rms_db", "50 ms stereo balance error")):
            values = {}
            for n in names:
                measured = [prog(n, k)[field] for k in common if prog(n, k)[field] is not None]
                values[n] = round(float(np.mean(measured)), 3) if measured else None
            yield sec, f"{label}, mean over eligible common tracks (dB; information)", values, None
        yield sec, "tracks over the ceiling as set", {n: sum(prog(n, k)["true_peak_over_nominal"] > TP_TOLERANCE for k in keys) for n in names}, True
        yield sec, "tracks still over the ceiling after adjustment", {n: sum(not prog(n, k)["compliant"] for k in keys) for n in names}, True
        yield sec, "worst true peak over the ceiling as set (dB)", {n: round(max(prog(n, k)["true_peak_over_nominal"] for k in keys), 3) for n in names}, True
        yield sec, "lowest requested ceiling after adjustment (dB)", {n: min(prog(n, k)["ceiling_set"] for k in keys) for n in names}, None
    for target in TARGETS_LUFS:
        k = f"synthetic@{target:g}"
        sec = "Synthetic program, equal loudness"
        yield sec, f"{target:g} LUFS audible distortion, noise-to-mask ratio (dB)", {
            n: results[n]["program"][k]["audible_db"] if results[n]["program"][k]["reached"] and results[n]["program"][k]["compliant"] else UNREACHED for n in names}, True
        yield sec, f"{target:g} LUFS modulation distortion (dB)", {
            n: results[n]["program"][k]["mod_dist_db"] if results[n]["program"][k]["reached"] and results[n]["program"][k]["compliant"] else UNREACHED for n in names}, True
        yield sec, f"{target:g} LUFS true peak over the ceiling as set (dB)", {n: results[n]["program"][k]["true_peak_over_nominal"] for n in names}, True
    for k in results[names[0]]["multitone"]:
        yield "Dense multitone, equal RMS", f"{k} dBFS RMS: TD+N (dB)", {
            n: results[n]["multitone"][k]["tdn_db"] if results[n]["multitone"][k]["reached"] else UNREACHED for n in names}, True
    for k in results[names[0]]["sines"]:
        yield "Steady sines, fixed drive", f"THD+N {k} (dB)", {n: results[n]["sines"][k] for n in names}, True
    for k in results[names[0]]["smpte"]:
        yield "Steady sines, fixed drive", f"SMPTE IMD {k} (dB)", {n: results[n]["smpte"][k] for n in names}, True
    yield "True peak", "fs/4 inter-sample sine over the ceiling (dB)", {n: results[n]["isp_true_peak_over"] for n in names}, True
    for k in results[names[0]]["release_1db_ms"]:
        yield "Envelope (information)", f"release to 1 dB after a {k} burst (ms)", {n: results[n]["release_1db_ms"][k] for n in names}, None
    yield "Performance", "reported latency (ms)", {n: results[n]["latency_ms"] for n in names}, True
    yield "Performance", "real-time factor, audio-thread CPU (x)", {n: results[n]["realtime_factor"] for n in names}, False


#: Distortion below this is at the measurement's floor (float32 audio): all such values tie.
DIST_FLOOR_DB = -100.0


def best(metric, values, lower):
    """Names holding the best value, ties included: true peak within TP_TOLERANCE over the ceiling is
    compliant, distortion under DIST_FLOOR_DB is at the floor and ties within 0.05 dB, and CPU ties
    within 5 % (timing noise)."""
    if lower is None:
        return set()
    numeric = {n: v for n, v in values.items() if isinstance(v, (int, float))}
    if not numeric:
        return set()
    if "over the ceiling" in metric and "(dB)" in metric:
        numeric = {n: 0.0 if v <= TP_TOLERANCE else v for n, v in numeric.items()}
    distortion = any(w in metric for w in ("distortion", "TD+N", "THD+N", "IMD"))
    if distortion:
        numeric = {n: max(v, DIST_FLOOR_DB) for n, v in numeric.items()}
    target = min(numeric.values()) if lower else max(numeric.values())
    if "CPU" in metric:
        return {n for n, v in numeric.items() if v >= 0.95 * target}
    tol = 0.05 if distortion else 1e-3 * max(1.0, abs(target))
    return {n for n, v in numeric.items() if abs(v - target) <= tol}


def report(results, tracks, ours):
    """The report as Markdown, plus the same table as data (for the website)."""
    names = list(results)
    table = []
    lines = ["# Limiter benchmark", "",
             "Generated by `python -m mlbench.run`. 48 kHz stereo, block 512, pedalboard host.",
             "The accompanying JSON lists starting settings, control mappings and fixed controls.",
             f"Music and program rows: each limiter gets the drive that reaches {' and '.join(f'{t:g}' for t in TARGETS_LUFS)} LUFS integrated, "
             f"ceiling {CEILING} dB (true-peak limiting on where the limiter has it).",
             f"When the true peak goes more than {TP_TOLERANCE} dB over {CEILING} dBTP, the bench lowers the ceiling up to three times "
             "within its range and measures distortion at the final setting. Rows marked \"as set\" show the overshoot before that.",
             "Music excerpts: 30 s from 40% into each track, normalized to -16 LUFS before the limiter.",
             "Modulation distortion: output energy left after removing a gain that varies slower than 20 Hz (lower is cleaner). "
             "It counts all of it the same, so a hard clipper scores well.",
             "Audible distortion: the same residual against the masking threshold of the output (noise-to-mask ratio with "
             "elements inspired by PEAQ). It is a research metric, not a validated audibility threshold or a substitute for listening.",
             "Envelope gain span and stereo balance error use 50 ms RMS windows to expose changes the fitted residual can hide. "
             "They are information only: necessary gain reduction also changes dynamics, and level balance does not measure phase or every spatial effect.",
             f"True peak uses an 8x long-FIR reference including both file boundaries; up to {TP_TOLERANCE} dB over the ceiling counts as compliant. "
             f"Music and program distortion rows require a final loudness error of at most {LU_TOLERANCE} LU and a compliant true peak.",
             "A dash means there were no eligible tracks for the metric.",
             f"**Bold** marks the best value of each row (ties included; distortion under {DIST_FLOOR_DB:g} dB is at the measurement floor and CPU within 5 % ties).", ""]
    section = None
    wins = {n: 0 for n in names}
    scored = 0
    music_names = [p for p in (k.rsplit("@", 1)[0] for k in results[names[0]]["program"]) if p != "synthetic"]
    music_names = list(dict.fromkeys(music_names))
    for sec, metric, values, lower in rows(results, music_names):
        if sec != section:
            lines += ["", f"## {sec}", "", "| Metric | " + " | ".join(names) + " |", "|---|" + "---:|" * len(names)]
            section = sec
        top = best(metric, values, lower)
        if top:
            scored += 1
            for n in top:
                wins[n] += 1
        table.append({"section": sec, "metric": metric, "values": values, "lower_is_better": lower, "best": sorted(top)})
        cells = [f"**{values[n]}**" if n in top else "—" if values[n] is None else str(values[n]) for n in names]
        lines.append(f"| {metric} | " + " | ".join(cells) + " |")
    lines += ["", f"## Summary", "", f"Rows where each limiter has the best value (ties included), out of {scored}:", ""]
    for n in sorted(names, key=lambda n: -wins[n]):
        lines.append(f"- {n}: {wins[n]}")
    lines.append("")
    data = {"bench_version": BENCH_VERSION, "ceiling_db": CEILING, "targets_lufs": TARGETS_LUFS, "tracks": len(tracks),
            "limiters": names, "ours": ours, "rows": table, "wins": wins}
    return "\n".join(lines), data


def describe(spec, lim):
    """What was measured: the product as its own binary reports it, and every setting it started with."""
    defaults = {key: param.string_value for key, param in lim.plugin.parameters.items()}
    with spec.path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"name": spec.name, "host_name": lim.plugin.name, "maker": lim.plugin.manufacturer_name,
            "version": lim.plugin.version,
            "format": "VST3", "sha256": digest,
            "set": {"drive": spec.drive[0], "sign": spec.drive[1], "ceiling": list(spec.ceiling), "true_peak": spec.true_peak,
                    "fixed": spec.fixed},
            "defaults": defaults}


def per_track(results, data):
    """Per-song values for the chart. Songs are numbered in the bench's order, never named."""
    ours = results[data["ours"]]["program"]
    music = [k for k in dict.fromkeys(k.rsplit("@", 1)[0] for k in ours) if k != "synthetic"]
    if len(music) != data["tracks"]:
        raise ValueError("Track names must be unique in the measurement cache")
    targets = {
        f"{target:g}": {
            name: [results[name]["program"][f"{song}@{target:g}"] for song in music]
            for name in data["limiters"]
        }
        for target in TARGETS_LUFS
    }
    return {"date": data["date"], "ceiling_db": CEILING, "tp_tolerance_db": TP_TOLERANCE,
            "lu_tolerance": LU_TOLERANCE, "limiters": data["limiters"], "tracks": len(music),
            "targets": targets}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--music", type=Path)
    ap.add_argument("--tracks", type=int, default=12)
    ap.add_argument("--public", action="store_true", help="free limiters only")
    ap.add_argument("--refresh", action="store_true", help="measure every limiter again")
    args = ap.parse_args()

    specs = limiters.available(free_only=args.public)
    ours = next((s_.name for s_ in specs if s_.ours), None)
    if ours is None:
        raise SystemExit("MINILOUD bundle not found. Run: cargo xtask bundle")
    if args.public:
        example = Path(__file__).parents[1] / "limiters.local.toml.example"
        expected = [spec.name for spec in limiters.local_specs(example) if spec.free]
        if [spec.name for spec in specs if not spec.ours] != expected or not args.music:
            raise SystemExit("Public results require music and all named plugins from limiters.local.toml.example")
    programs, tracks = load_programs(args.music, args.tracks)
    if args.public and (not tracks or len(tracks) != args.tracks):
        raise SystemExit("Music selection incomplete")
    results = {spec.name: results_for(spec, programs, tracks, args.refresh) for spec in specs}
    write_reports(specs, results, tracks, ours, args.public)


def write_reports(specs, results, tracks, ours, public):
    """Time every plugin together and export the measurements without local paths or song names."""
    # CPU depends on the machine's state: every limiter is timed now, in turns, never from the cache.
    loaded = {spec.name: hosts.load(spec) for spec in specs}
    plugins = [describe(spec, loaded[spec.name]) for spec in specs]
    if public:
        for plugin in plugins:
            expected = "Limited-Z_v2" if plugin["name"] == "Limited-Z" else plugin["name"]
            if plugin["host_name"] != expected or not plugin["maker"] or not plugin["version"]:
                raise ValueError(f"Check the installed plugin for {plugin['name']}")
    for lim in loaded.values():
        lim.set(drive=6, ceiling=CEILING, true_peak=True)
    x = s.program(30.0)
    times = {n: [] for n in loaded}
    for _ in range(3):
        for n, lim in loaded.items():
            times[n].append(lim.realtime_factor(x, runs=3))
    for n in results:
        results[n] = dict(results[n], realtime_factor=round(float(np.median(times[n])), 1))
    text, data = report(results, tracks, ours)
    data = {"date": datetime.date.today().isoformat(),
            "host": f"pedalboard {pedalboard.__version__}, {s.SR // 1000} kHz stereo, block {hosts.BLOCK}, {platform.system()}",
            "material": f"{len(tracks)} lossless tracks, one per genre folder; 30 s from 40 % into each, "
                        "set to -16 LUFS before the limiter. Track names and audio are not published.",
            **data, "plugins": plugins}
    if not tracks:
        data["material"] = "Synthetic test signals only."
    products = [f"- {p['name']} — {p['maker']} {p['version']} ({p['format']})" for p in plugins]
    text = "\n".join([text, "## Test setup", "", data["date"], data["host"], data["material"], "", *products])
    name = "report-public" if public else "report"
    (RESULTS / f"{name}.md").write_text(text, encoding="utf-8")
    (RESULTS / f"{name}.json").write_text(json.dumps(data, indent=1), encoding="utf-8")
    if public:
        PUBLISHED.mkdir(exist_ok=True)
        for file, content in (("bench.json", json.dumps(data, indent=1)),
                              ("bench-tracks.json", json.dumps(per_track(results, data), indent=1)),
                              ("report.md", text)):
            (PUBLISHED / file).write_text(content + "\n", encoding="utf-8", newline="\n")
    print(text)


if __name__ == "__main__":
    main()
