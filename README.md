<p align="center"><img src="brand/miniloud-logo.svg" alt="MINILOUD" width="360"></p>

MINILOUD is a true-peak loudness limiter. It makes a mix louder and controls sample and inter-sample peaks
against the ceiling you set. It shows what that cost: loudness, gain reduction and peak level.

It runs as a VST3 and CLAP plugin, as a native VirtualDJ effect, and as a standalone app that can also
process whole folders of audio files.

[Compare three tracks in your browser](https://miniloud.gvaste.dev/) or [build the Windows
plugins and app](#build-from-source). The demo plays recordings. It does not upload your audio.

## What it does

- **True-peak detection.** A 4x inter-sample peak detector targets the ceiling (default -1 dBTP).
- **Short, per-channel release.** The gain dips around each peak (2 ms release),
  and a peak on one side does not duck the other. Steady bass notes are held, so they are not rippled.
- **Low latency.** 1.3 ms at 48 kHz with the default look-ahead (0.75 ms).
- **Honest monitoring.** Listen to what the limiter removes (delta), or compare with bypass at the same loudness (match).
- **Batch processing** (standalone app). Process a file or a folder in place, with backups, or export to another
  folder or format. Use **Target loudness per file** to set a LUFS goal instead of a fixed drive. This mode
  searches one track at a time with 0 to 30 dB of drive. A **Miss** marks a result more than 0.05 LU from
  the goal. USB processing and compatibility conversion are separate modes.
  Select a file in the queue to see its waveform and processing progress. Output is lossless
  (WAV, AIFF, FLAC); the waveform is an overview, not a player.
- **CDJ USB processing** (standalone app). Choose the root of a VirtualDJ/rekordbox export. Make a processed copy,
  back up and verify the complete export before replacement, or confirm replacement without backup. Close
  VirtualDJ/rekordbox first. Libraries and paths are preserved; WAV/AIFF PCM containers and FLAC tags/cover art
  are kept. MP3/M4A stay unchanged. Saved waveform/gain analysis is not refreshed. Cancellation keeps completed
  replacements; it does not roll back the whole USB. Check the result on your player before using it for a set.
- **Compatibility conversion** (standalone app). With **Keep FLAC** enabled, 44.1/48 kHz, 16/24-bit mono/stereo
  FLAC files are copied byte for byte. FLAC outside those limits stays FLAC after conversion; other formats become
  WAV. Converted files use 24 bits and the selected 44.1 or 48 kHz rate. Turn **Keep FLAC** off to make all files WAV
  for the original CDJ-2000NXS. Untouched copies need no FFmpeg; conversion uses FFmpeg/libsoxr on PATH and float
  PCM to measure resampling peaks before integer output. Limiter settings do not apply. Tags, custom FLAC fields
  and cover art are kept. Existing outputs are never overwritten. This mode produces audio copies; it does not
  migrate playlists or cues. A VirtualDJ re-export rebuilds library references and technical metadata. Replacing
  a file at the same path without rebuilding the library is still under hardware evaluation.
  Compatible copies retain their original sample rate and bit depth.

The CDJ-2000NXS does not support FLAC. The CDJ-2000NXS2 and XDJ-1000MK2 do; the latter supports FLAC/ALAC only up
to 48 kHz / 24 bit. Keeping a USB library intact does not convert an unsupported audio format into a supported one.

Current limit: the full-band synthetic stress signal can exceed the selected ceiling at 48 kHz
by about 0.12 dB with the FIR reference and 0.29 dB with the full-band FFT reference. Two of ten
preserved music excerpts also exceed the FFT ceiling, by about 0.001 and 0.041 dB. Check exported
files with an independent meter when a strict ceiling is required.

## Controls

| Control | Range | Default | What it does |
|---|---|---|---|
| Threshold | -30..0 dB | 0 dB | How hard the limiter is driven: -6 dB raises the input by 6 dB. |
| Output | -30..0 dB | -1 dB | The ceiling (dBTP when True Peak is on). |
| Release | 1..1000 ms | 2 ms | How fast the gain recovers after a peak. |
| Adaptive Release | on / off | on | Holds the gain over each period of steady bass and tones. Off: release after every peak. |
| Look-ahead | 0.5..10 ms | 0.75 ms | Longer is smoother on transients and adds latency. |
| True Peak | on / off | on | Detect peaks between samples. |
| Max Reduction | 3..24 dB | off | Lowers the drive slowly when the average reduction stays above this. |

Six factory presets (Balanced, Transparent, Loud, Punchy, DJ Master, Broadcast) and your own presets.

In CLAP, a look-ahead change that alters latency takes effect after the host restarts the plugin's
processing. The plugin requests this restart automatically.

## Install (Windows)

There is no public Windows release yet. After [building from source](#build-from-source), use the files in `target/bundled`.

- **VST3:** copy `MiniLoud.vst3` to `C:\Program Files\Common Files\VST3`.
- **CLAP:** copy `MiniLoud.clap` to `C:\Program Files\Common Files\CLAP`.
- **VirtualDJ:** copy `miniloud_vdj.dll` to `Documents\VirtualDJ\Plugins64\SoundEffect`.
- **Standalone:** run `MINILOUD.exe`.
- **Command line:** put `miniloud-cli.exe` anywhere on your `PATH`.

Linux and macOS builds are planned but not tested yet.

## Command line

`miniloud-cli` measures and processes files with the same engine, for scripts and AI agents.

```
miniloud-cli analyze "D:\music\set" --recursive
miniloud-cli process track.flac --target-lufs -9 --out loud
miniloud-cli process "D:\music\set" -r --preset "DJ Master" --target-lufs -8 --in-place --backup "D:\backup" --dry-run
```

`--target-lufs` searches for the closest loudness within the drive range. `--json` prints
one JSON object per file; exit codes are 0 (all done), 1 (some skipped or failed), 2 (usage error)
and 130 (cancelled). Originals are only replaced with `--in-place` and an explicit `--backup DIR` or
`--no-backup`. `skills/miniloud/SKILL.md` is a ready-made skill that teaches an AI agent to use it.

### Protecting originals

The app and CLI check batch paths before processing. List each source once. Give each file a separate
output or backup path. Existing exports block the batch. Use a new folder when changing output formats.
A dry run checks paths and existing backups without writing audio. Folder scans skip links and junctions.

Keep each backup with its adjacent `.miniloud` receipt. MINILOUD compares new copies byte for byte.
On later runs it checks the source path, lengths and checksums of the oldest copy and the last result.
If a receipt is missing or the files changed, choose a fresh backup folder. A failed or interrupted run
can also require a new folder. Completed files stay processed. If a lossless file has a known frame count,
MINILOUD rejects a mismatch before replacing that file.

## Build from source

Requires Rust (stable).

```
cargo xtask bundle
```

The plugins and the app are written to `target/bundled`. `cargo xtask release` also packs one zip per
format into `target/release-assets`, for a GitHub release.

## Benchmark

`bench/` measures MINILOUD and other limiters the same way: every limiter gets the drive that makes the
music equally loud, with the same true-peak ceiling, and the report compares distortion, true-peak
accuracy, latency and CPU. See [bench/README.md](bench/README.md) to run it with your own music.

The [12-song comparison](site/assets/data/bench.json) uses an 8× FIR meter with 0.02 dB tolerance.
It covers a different set of inputs from the [stress tests](#what-it-does).

## Website

Edit [site/site.yaml](site/site.yaml) and the templates under [site/kit](site/kit).
Use Node.js 22.23.4 or later and the pnpm version in [site/package.json](site/package.json).

```powershell
cd site
pnpm install --frozen-lockfile
pnpm run build
pnpm run preview
```

Open [the local preview](http://127.0.0.1:8767/miniloud/). Check the audio, the comparison chart
and the links before committing the source and regenerated `docs/` together. Keep `docs/.nojekyll`
so GitHub Pages serves `_astro/`. Leave `install.available` off until the public repository,
installer and all five ZIP links work.

GitHub Pages can serve `/docs` from `main` at `https://gvastethecreator.github.io/miniloud/`.
Once that source is enabled, pushing changes to `main` updates Pages. No custom workflow is needed.
The [current demo](https://miniloud.gvaste.dev/) uses a separate Cloudflare deployment at the
domain root. Only run `pnpm run deploy` to publish there. If Pages becomes the primary site,
update `project.url` and `project.ogImage` before rebuilding.

## License

The [MINILOUD License](LICENSE.md) is based on the MIT License with two added conditions.

- Use it for anything, including paid work. Change it and share it.
- If you put its code in another work, credit the source.
- Do not sell MINILOUD itself (the plugins, app, command line tool or installer, changed or not).

Third-party components and trademarks are listed in [NOTICE.md](NOTICE.md) and [site/CREDITS.md](site/CREDITS.md).

## Author

GVASTE — [GitHub](https://github.com/gvastethecreator) · [Instagram](https://instagram.com/gvastethecreator)
