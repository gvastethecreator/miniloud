# Limiter benchmark

Measures MINILOUD and other limiter plugins the same way, so no limiter is the reference.

The published comparison is in [published/](published/): the report, the data behind the
[website](https://miniloud.gvaste.dev/), and each product's name, maker, version and settings. It covers
LoudMax, kHs Limiter, Wave Breaker and Limited-Z, all free to download. Their plugin files are not part
of this repository. Those names are trademarks of their owners and are used only to identify what was
measured; no endorsement is implied.

## What it measures

- **Music at equal loudness.** Each limiter gets the drive that brings each track to -11 and to -8 LUFS
  integrated, with a -1 dBTP ceiling and true-peak limiting on where the limiter has it. If a limiter lets
  the true peak exceed the ceiling by more than 0.02 dB, the bench lowers the ceiling up to three times
  and matches loudness again. Music distortion is scored only within 0.05 LU and the peak tolerance. The overshoot before that is reported too ("as set").
- **Modulation distortion.** What is left of the output after removing a gain that changes slower than
  20 Hz. A limiter is ideally a slowly changing gain; everything faster spreads the spectrum. Lower is cleaner.
  The music rows use the power mean over the tracks every limiter reaches within both tolerances.
- **Synthetic signals.** A drum-and-bass program, a dense 31-tone multitone at equal RMS (TD+N), steady sines
  (THD+N at 50 Hz, 1 kHz and 10 kHz), SMPTE IMD, and an inter-sample-peak sine at fs/4.
- **Release** after short and long bursts (for information), **latency** and **CPU** (audio-thread time in the
  same run for every limiter).
- **Dynamics and stereo costs.** Version 6 adds the 5th-to-95th percentile span of the output/input
  level change and the RMS change in left/right balance, using 50 ms windows. These are information,
  not scored wins. The fitted distortion residual can hide slow pumping and constant pan changes.
  Balance does not measure phase, mono cancellation or all spatial effects.
  It can also be nonzero when both channels receive the same changing gain: their window energies
  weight that gain differently. Use a common-gain control before interpreting it as image movement.

True peak is estimated with an 8x long-FIR reference meter (1025 taps). Both reference
meters refine every local magnitude maximum with a parabolic fit and retain the
original sample peaks and the reconstruction boundaries. Every limiter runs with
its starting settings except drive, ceiling, true-peak limiting where available and LoudMax’s fader link (off).

The comparison host returns an aligned window with the same length as its input.
A filter can produce audio after that window. Measuring its zero-extended edges
does not measure that omitted plugin output. The published results describe only that aligned window.

Limited-Z uses the free build's discrete ceiling selector:
-0.1, -0.5 or -1 dB. Its continuous control can report host writes without applying
them to audio, and the maker sells that control as a paid feature.
The selector cannot lower the ceiling below -1 dB; failure to meet the target
within that range is reported, not corrected with an unsupported setting.
Numeric discrete controls use the plugin's declared normalized steps. Centering
a displayed-value interval is only valid for continuous controls: a midpoint
between selector steps can show one option while the processor applies another.

The robustness command also checks a 16x FFT reconstruction, retaining the complete output and
2048 zero samples at each end. This catches near-Nyquist peaks that the finite FIR can miss.
It uses the larger reading for its tested ceiling checks and reports both readings for synthetic
stress. With `--music`, the music checks decide the rate and mono results; synthetic stress remains
reported separately. The scored comparison and its existing caches still use the FIR reference;
a pass there does not establish compliance with the additional FFT check.

The synthetic signal and some music excerpts can exceed the ceiling. The command
exits with a failure when any check misses its limit.

FFT interpolation assumes a periodic signal. Padding separates its end and start.
This is an independent numerical check, not ITU meter certification. See the
[SciPy reconstruction method](https://docs.scipy.org/doc/scipy/reference/generated/scipy.signal.resample.html)
and [ITU-R BS.1770-5, Annex 2](https://www.itu.int/dms_pubrec/itu-r/rec/bs/R-REC-BS.1770-5-202311-I!!PDF-E.pdf).

The peak gate applies to the limiter's reconstructed output. Later sample-rate conversion,
filtering or PCM conversion can change that peak. Measure again after the final processing
stage when validating a delivery ceiling; passing this gate does not certify those later stages.

Benchmark version 5 measures both file boundaries and the interpolation tail. Earlier versions
discarded the first and last 128 samples and could miss the largest peak. Version 5 invalidates
the old comparison cache; archived reports and HQ renders need remeasurement before their peak
compliance can be compared with a new run. A distortion score alone does not establish a listening
preference or superiority over untested products.

Version 6 also centers numerical parameter settings within their displayed rounding interval.
The old search selected an edge: a displayed -12.00 dB could mean -12.005 dB internally. Endpoints
still use the exact raw endpoint. Cached version 5 comparisons are not mixed with new results.

Version 7 fixes peak selection in both reference meters. Earlier versions refined
only the largest grid value, but a lower grid peak can have a higher fitted vertex.
Archived reports and caches remain historical; peak compliance and comparisons
that depend on ceiling trims need remeasurement before reuse. Version 7 prevents
the comparison runner from reusing those earlier caches.
A refreshed comparison must repeat ceiling and drive selection and scoring:
replacing only the peak column does not update eligibility or rankings.

Version 8 corrects numeric discrete controls and the free ceiling map of Limited-Z.
It also identifies cached plugin and input contents by SHA-256 and includes the
control mappings in the key. Continuous controls keep the version-6 display-interval
centering; JUCE's `INT_MAX` step count denotes a continuous control even when its
hosted discrete flag is true. The version-7 peak and distortion formulas are unchanged.
Previous rankings remain historical and require new selection and renders.

Equal integrated LUFS does not guarantee a unique Drive setting. Relative gating can include a
new quiet block as Drive rises, which can lower the integrated reading while output energy rises.
The music result checks measured loudness after the search. For short or gapped research signals,
also compare the included blocks and a control that keeps those blocks fixed. Label that control
separately from integrated LUFS; do not infer a DSP discontinuity from the gated reading alone.
See the measurement-gate definition in [EBU Tech 3341, section 2.3](https://tech.ebu.ch/files/live/sites/tech/files/shared/tech/tech3341v2_0.pdf).

## Run it

Requires Python 3.12+. To compare with other limiters, copy `limiters.local.toml.example` to
`limiters.local.toml` (git-ignored) and list the plugins there; without it only MINILOUD is measured, and
missing plugins are skipped in local reports. Use the example entries in order for publication.
Point them to your installed VST3s.
For publication, run the command below with `--public --refresh` to replace
`published/` using fresh measurements. Commit those files together before syncing the website.

- `report.md` lists the results, date, host and product versions.
- `bench.json` records the same rows, plugin identities, binary hashes, starting settings
  and control mappings. The drive parameter receives drive times its sign.
- `bench-tracks.json` lists songs in selection order without paths, titles or audio.
  Each entry gives the original peak relative to the ceiling, then the final requested drive
  and ceiling in dB (rounded), measured LUFS, compliance and distortion. The bench tries
  at most three ceiling trims after the initial pass. Requested values can be quantized by the plugin.

For CPU, the bench times all plugins in three rounds at +6 dB drive and −1 dB ceiling,
using the median audio-thread speed. Background threads are excluded. Timing varies by machine.
The December 2026 run logged connection warnings when loading kHs Limiter and OpenSSL
errors while processing with Wave Breaker. Both processed audio and passed the control map
check. Logging may affect timing, so treat speed as specific to this host and session.
The multitone, sine, IMD and release tests request a 0 dB ceiling with true-peak mode off.
The inter-sample test requests +6 dB drive with true-peak limiting on where available.

```
python -m venv bench\.venv
bench\.venv\Scripts\python -m pip install -r bench\requirements.txt
cargo xtask bundle
cd bench
.venv\Scripts\python -m mlbench.run --music D:\Music --tracks 12
```

`--music` takes one lossless track per subfolder (genre), 30 s from 40 % into the track, normalized to -16 LUFS.
Without it, only the synthetic rows are measured. `--public` requires music and the complete free comparison set.
The report is written to `results/report.md` and `results/report.json` (`report-public.*` with `--public`).
Results of other limiters are cached in `results/limiters/` for the day while
input and plugin SHA-256 hashes, targets and control mappings stay the same; MINILOUD is measured on every run.
Older cache identities do not match this schema. Archived reports remain unchanged;
results measured with other versions or mappings are not comparable.

Other tools:

- `python -m unittest mlbench.test_metrics`: checks the peak-selection regression in both reference meters.
- `python -m mlbench.robustness`: sample rates, block sizes, mono, silence and extreme input for MINILOUD.
- `python -m mlbench.probe PATH`: shows what a plugin's parameters display, to write its entry in `limiters.local.toml`.
- `python -m mlbench.check_maps`: checks every available limiter's parameter map at one setting. It exits with an error if no plugins are available or any check raises an exception.
