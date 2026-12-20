"""Check each limiter's map: drive 12 dB, ceiling -1 dB, true peak on, on a loud program.
Usage: python -m mlbench.check_maps"""

from . import hosts, limiters, metrics as m, signals as s


def main():
    x = s.program(10.0)
    print(f"input: {m.lufs(x):.1f} LUFS")
    specs = limiters.available()
    if not specs:
        raise SystemExit("No plugins found. Run cargo xtask bundle first.")
    failed = False
    for spec in specs:
        try:
            lim = hosts.load(spec)
            lo, hi = lim.drive_range()
            y = lim.set(drive=12, ceiling=-1.0, true_peak=True).process(x)
            print(f"{spec.name:26} drive {lo:+.0f}..{hi:+.0f} dB | residual lag {lim.latency:5d} samples | "
                  f"reported {lim.plugin.reported_latency_samples} samples | "
                  f"{m.lufs(y):6.2f} LUFS | sample {m.sample_peak_db(y):+.2f} | TP {m.true_peak_db(y):+.2f} dBTP")
        except Exception as e:
            failed = True
            print(f"{spec.name:26} FAILED: {e}")
    if failed:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
