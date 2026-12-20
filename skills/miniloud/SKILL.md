---
name: miniloud
description: Measure and limit audio files with MINILOUD from the command line (miniloud-cli): loudness analysis, true-peak limiting to a LUFS target or a preset, batch folders, JSON output for scripts and agents.
---

# MINILOUD command line

`miniloud-cli` is the MINILOUD true-peak limiter for files: the same engine as the app and the
plugins, with a loudness target search and machine-readable output. Use it when someone wants a
track or a folder louder (streaming, club, DJ sets), wants loudness or true-peak numbers, or wants
files brought to one level. Do not use it for lossy output (it writes FLAC, WAV or AIFF only).

Binary: `miniloud-cli.exe` (Windows; `target/bundled/` after `cargo xtask bundle`, or
`cargo build --release -p miniloud-cli`). Run `miniloud-cli <command> --help` for every option.

## Flow: analyze, process to a target, analyze again

```
miniloud-cli analyze track.flac
miniloud-cli process track.flac --target-lufs -9 --out loud
miniloud-cli analyze loud\track.flac
```

`analyze` measures integrated loudness (LUFS), true peak (dBTP), sample peak, PLR, length, sample
rate and channels; it writes nothing. `process --target-lufs L` finds, per file, the drive that
lands the output at L LUFS integrated (within 0.05 LU) at the chosen ceiling, then writes the file
and reports the drive it used and the loudness it reached. The second `analyze` confirms the result.
Long files are safe: above about 256 MB of decoded audio (about 12 minutes of stereo) each search
pass decodes the file again instead of holding it, so a 2 hour set needs only a few MB.

Presets set the limiter's character (release, look-ahead, ceiling), not the drive:
`--preset Balanced` (default), `Transparent`, `Loud`, `Punchy`, `"DJ Master"`, `Broadcast`, or a
user preset saved by the app. `miniloud-cli presets` lists them with their values; `miniloud-cli
schema` prints every parameter with key, range, unit and default as JSON.

## Suggested targets

| Use | Target | Ceiling |
|---|---|---|
| Streaming platforms | about -14 LUFS | -1 dBTP |
| Club, DJ sets, festival | -9 to -8 LUFS | -1 dBTP (`--ceiling -0.5` at most) |
| Broadcast (EBU R128) | -23 LUFS | -1 dBTP (`--preset Broadcast` uses -2) |

The default ceiling is -1 dBTP with true-peak detection on. A quiet or dynamic track may not reach a
loud target within the 30 dB drive range; the result then carries a `note` and the closest loudness.

## Safety

- Keep the originals unless told otherwise: use `--out DIR` (copies) or `--in-place --backup DIR`.
  `--in-place --no-backup` replaces files for good and must be asked for by name.
- On folders, run with `--dry-run` first: it lists every source, its destination and what would be
  skipped, and writes nothing. Add `--recursive` for subfolders.
- Lossy sources (MP3, M4A, Ogg) are only exported (`--out`, as FLAC); in place they are skipped.
- List each input once. Use distinct destinations. An existing export or a path conflict blocks the batch.
- Keep the `.miniloud` receipt beside each backup. If verification fails, choose a new backup folder.
- The output folder must not be the source folder. Tags and cover art are copied unless `--no-tags`.

```
miniloud-cli process "D:\music\set" --recursive --preset "DJ Master" --target-lufs -8 --out "D:\music\set-loud" --dry-run
miniloud-cli process "D:\music\set" --recursive --preset "DJ Master" --target-lufs -8 --out "D:\music\set-loud"
miniloud-cli process mix.wav --in-place --backup originals --drive 6 --ceiling -1
```

## Reading the output

Add `--json` for one JSON object per line on stdout and nothing else there (progress and the
summary go to stderr). Keys that do not apply are left out.

- `analyze`: `input`, `status` (`done` | `failed` | `cancelled`), `integrated_lufs`, `true_peak_dbtp`,
  `sample_peak_dbfs`, `plr_lu`, `duration_s`, `sample_rate`, `channels`, `error`.
- `process`: `input`, `output`, `status` (`done` | `skipped` | `failed` | `cancelled` | `planned` for
  a dry run), `loudness_before_lufs`, `loudness_after_lufs`, `true_peak_after_dbtp`, `drive_db`,
  `max_reduction_db` (the largest gain reduction), `target_lufs`, `note` (target not reached: why),
  `error`.

```
{"input":"X:\\in\\Himno.flac","output":"X:\\loud\\Himno.flac","status":"done","loudness_before_lufs":-16.31,"loudness_after_lufs":-12.0,"true_peak_after_dbtp":-1.05,"drive_db":6.18,"max_reduction_db":5.93,"target_lufs":-12.0}
```

Exit codes: `0` every file done, `1` some files skipped or failed (read `status` and `error` per
line), `2` usage error (message and hint on stderr), `130` stopped with Ctrl+C. Silence measures as
no value (`-inf`). The CLI never prompts; relative paths resolve from the current directory; output
folders are created. Ctrl+C once stops cleanly: the files in progress are dropped (no temporary file
stays, the originals are untouched) and the rest report `cancelled`; twice quits at once.
`--color auto|always|never` and `NO_COLOR` control the human output.

## License

MINILOUD is free under the MINILOUD License (MIT terms, credit the source, no resale). Any use is
allowed, paid work for clients included.
