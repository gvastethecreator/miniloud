//! `miniloud-cli`: MINILOUD for scripts and agents. Measures audio files, processes them with a
//! preset, explicit settings or a loudness target (the app's engine, `miniloud-batch`), and lists
//! the presets and the parameter schema.
//!
//! Rules for callers: `--json` puts one JSON object per file on stdout and nothing else there
//! (progress and human text go to stderr); the exit code is 0 when every file was done, 1 when
//! some were skipped or failed, 2 for a usage error, 130 after Ctrl+C; nothing ever prompts;
//! replacing originals without a backup needs `--no-backup` spelled out.

mod interrupt;
mod term;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use std::{fs, thread};

use lexopt::prelude::*;
use miniloud_batch::{self as batch, Format, Levels, Match, Mode, Plan, Problem, Step, DRIVE_RANGE, TARGET_TOLERANCE};
use miniloud_core::params::{preset_values, Kind, ParamId, Params, PRESETS};
use miniloud_core::{folders, user_presets};
use miniloud_dsp::{Settings, GUARD_OFF_DB};
use serde::Serialize;

use term::{clock, cut_middle, db, pad, signed, ColorChoice, ProgressLine, Style};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Widest file name shown in a result line.
const NAME_CHARS: usize = 44;
const SUPPORTED: &str = "FLAC, WAV, AIFF, MP3, M4A and Ogg";
/// The header's second line stays near this many characters (the folder is cut to fit).
const LINE_CHARS: usize = 100;

const HELP: &str = "\
MINILOUD true-peak limiter for audio files, from the command line.

Usage: miniloud-cli <command> [options] <files|folders>...

Commands:
  analyze    Measure loudness, true peak and PLR; changes nothing
  process    Limit files with a preset, settings or a loudness target
  presets    List the factory and user presets
  schema     Every parameter with its key, range, unit and default, as JSON

Options:
  -h, --help       This help; miniloud-cli <command> --help has the options
  -V, --version

Examples:
  miniloud-cli analyze \"D:\\music\\set\" --recursive
  miniloud-cli process track.flac --target-lufs -9 --out loud
  miniloud-cli process \"D:\\music\\set\" --preset \"DJ Master\" --drive 6 --in-place --backup \"D:\\backup\"

Free and open source (MINILOUD License: MIT terms, credit the source, no resale).
";

const HELP_ANALYZE: &str = "\
Usage: miniloud-cli analyze [options] <files|folders>...

Measures each file: integrated loudness (LUFS), true peak (dBTP), sample peak (dBFS), PLR,
length, sample rate and channels. Nothing is written.

Options:
  -r, --recursive    Include subfolders
  -j, --jobs N       Files measured at once (default: cores - 1, at most 8)
      --json         One JSON object per line on stdout, nothing else there
      --color WHEN   auto (default), always or never; NO_COLOR is honoured
  -h, --help

JSON fields: input, status (done | failed | cancelled), integrated_lufs, true_peak_dbtp,
sample_peak_dbfs, plr_lu, duration_s, sample_rate, channels, error.
Exit code: 0 every file measured, 1 some failed, 2 usage error, 130 stopped with Ctrl+C.
Ctrl+C once stops after dropping the files in progress; twice quits at once.

Examples:
  miniloud-cli analyze track.flac
  miniloud-cli analyze \"D:\\music\\set\" -r
  miniloud-cli analyze mix.wav --json
";

const HELP_PROCESS: &str = "\
Usage: miniloud-cli process [options] <files|folders>... (--out DIR | --in-place --backup DIR | --in-place --no-backup)

Runs each file through MINILOUD. The output is lossless (FLAC, WAV or AIFF) with the input's
length, sample rate, channels, tags and cover art. Lossy sources (MP3, M4A, Ogg) can only be
exported with --out, as FLAC.

Where the results go (one is required):
      --out DIR            New copies under DIR, keeping the folder structure. Existing outputs block the batch.
      --in-place           Replace the originals (FLAC, WAV and AIFF; the rest is skipped)
      --backup DIR         With --in-place: verify backups under DIR. Keep each .miniloud receipt.
      --no-backup          With --in-place: replace with no copy (no way back)

Settings (default: the Balanced preset with no drive):
      --preset NAME        A factory preset (Balanced, Transparent, Loud, Punchy, DJ Master,
                           Broadcast; drive stays as it is) or a user preset by name
      --settings FILE      A key=value file, the format of user presets and the plugin state
      --target-lufs L      Per file, find the drive that reaches L LUFS integrated
      --drive DB           Gain before limiting, 0 to 30
      --ceiling DB         Output ceiling, -30 to 0 (dBTP with true peak on)
      --release MS         Release time, 1 to 1000
      --lookahead MS       Look-ahead, 0.5 to 10
      --true-peak on|off   Inter-sample peak detection
      --adaptive on|off    Adaptive release
      --max-reduction DB   Reduction guard, 3 to 24, or off
                           Later settings win: preset, then file, then flags.

Output:
      --format FMT         same (default), flac, wav or aiff
      --no-tags            Do not copy tags and cover art
  -r, --recursive          Include subfolders
  -j, --jobs N             Files processed at once (default: cores - 1, at most 8)
  -n, --dry-run            Show what would be done and where; write nothing
      --json               One JSON object per line on stdout, nothing else there
      --color WHEN         auto (default), always or never; NO_COLOR is honoured
  -h, --help

JSON fields: input, output, status (done | skipped | failed | planned | cancelled),
loudness_before_lufs, loudness_after_lufs, true_peak_after_dbtp, drive_db, max_reduction_db,
target_lufs, note, error.
Exit code: 0 every file done, 1 some skipped or failed, 2 usage error, 130 stopped with Ctrl+C.
Ctrl+C once stops: the files in progress are dropped (no temporary file stays, originals are
untouched) and the rest report cancelled; twice quits at once and can leave a .miniloud-tmp file.

Examples:
  miniloud-cli process track.flac --target-lufs -9 --out loud
  miniloud-cli process \"D:\\music\\set\" -r --preset \"DJ Master\" --drive 6 --in-place --backup \"D:\\backup\"
  miniloud-cli process mix.wav --ceiling -1 --drive 4 --format flac --out processed --dry-run
";

const HELP_PRESETS: &str = "\
Usage: miniloud-cli presets [--json]

Lists the factory presets and the user presets saved by the app or the plugin, with their values.
Both work with process --preset NAME.

Options:
      --json         One JSON object on stdout
      --color WHEN   auto (default), always or never
  -h, --help

Examples:
  miniloud-cli presets
  miniloud-cli presets --json
";

const HELP_SCHEMA: &str = "\
Usage: miniloud-cli schema [--json]

Prints every parameter with its key (as used in settings files), flag, unit, range and default,
plus the exit codes, as JSON. --json prints it on one line.

Examples:
  miniloud-cli schema
  miniloud-cli schema --json
";

/// A problem with the command line: what is wrong, and what to do.
struct Usage(String, String);

type Cli<T> = Result<T, Usage>;

fn usage(what: impl Into<String>, hint: impl Into<String>) -> Usage {
    Usage(what.into(), hint.into())
}

impl From<lexopt::Error> for Usage {
    fn from(e: lexopt::Error) -> Self {
        usage(e.to_string(), "Run miniloud-cli <command> --help for the options.")
    }
}

fn main() {
    interrupt::install();
    let code = match run() {
        Ok(code) => code,
        Err(Usage(what, hint)) => {
            eprintln!("miniloud-cli: {what}");
            eprintln!("  {hint}");
            2
        }
    };
    std::process::exit(code);
}

fn run() -> Cli<i32> {
    let mut parser = lexopt::Parser::from_env();
    let mut command = None;
    // Only the command comes first; its options are read by the command.
    if let Some(arg) = parser.next()? {
        match arg {
            Short('h') | Long("help") => {
                print!("{HELP}");
                return Ok(0);
            }
            Short('V') | Long("version") => {
                println!("miniloud-cli {VERSION}");
                return Ok(0);
            }
            Value(name) => command = Some(name.string()?),
            _ => return Err(arg.unexpected().into()),
        }
    }
    match command.as_deref() {
        Some("analyze") => analyze(parser),
        Some("process") => process(parser),
        Some("presets") => presets(parser),
        Some("schema") => schema(parser),
        Some(other) => Err(usage(format!("unknown command '{other}'"), "Commands: analyze, process, presets, schema. Run miniloud-cli --help.")),
        None => {
            eprint!("{HELP}");
            Ok(2)
        }
    }
}

// ------------------------------------------------------------------ shared pieces

/// Options every file command has.
struct Common {
    inputs: Vec<PathBuf>,
    recursive: bool,
    jobs: Option<usize>,
    json: bool,
    color: ColorChoice,
}

impl Common {
    fn new() -> Self {
        Self { inputs: Vec::new(), recursive: false, jobs: None, json: false, color: ColorChoice::Auto }
    }

    fn workers(&self) -> usize {
        self.jobs.unwrap_or_else(|| thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1)).clamp(1, 8))
    }
}

fn parse_jobs(parser: &mut lexopt::Parser) -> Cli<usize> {
    let n: usize = parser.value()?.parse().map_err(|_| usage("--jobs expects a number", "Give the files to work on at once, 1 or more."))?;
    Ok(n.max(1))
}

fn parse_color(parser: &mut lexopt::Parser) -> Cli<ColorChoice> {
    let text = parser.value()?.string()?;
    ColorChoice::parse(&text).ok_or_else(|| usage(format!("--color does not take '{text}'"), "Use auto, always or never."))
}

/// One file to work on, and the plan it belongs to (one plan per input path: outputs keep paths
/// relative to that input).
struct Job {
    plan: Arc<Plan>,
    src: PathBuf,
    /// The path shown: relative to the input folder, or the file name.
    label: String,
}

/// An input path that cannot be worked on: the absolute path, the path as given, and why.
struct Failure {
    input: String,
    label: String,
    error: String,
}

/// Turns the input paths into jobs. Paths that do not exist or are not audio come back as
/// failures, so a batch goes on without them.
fn collect(common: &Common, mode: &Mode, format: Format, keep_tags: bool, skip: &[&Path]) -> Cli<(Vec<Job>, Vec<Failure>)> {
    if common.inputs.is_empty() {
        return Err(usage("no files or folders given", "Give at least one audio file or a folder."));
    }
    let (mut jobs, mut failures) = (Vec::new(), Vec::new());
    for given in &common.inputs {
        let input = std::path::absolute(given).unwrap_or_else(|_| given.clone());
        let mut fail = |error: String| failures.push(Failure { input: input.display().to_string(), label: given.display().to_string(), error });
        if !input.exists() {
            fail("not found".to_owned());
            continue;
        }
        let (root, files) = if input.is_file() {
            if !batch::is_audio(&input) {
                fail(format!("not a supported audio file ({SUPPORTED})"));
                continue;
            }
            (input.parent().map(Path::to_path_buf).unwrap_or_default(), vec![input.clone()])
        } else {
            let files = batch::scan(&input, common.recursive, skip);
            if files.is_empty() {
                eprintln!("miniloud-cli: no audio files in {}{}", given.display(), if common.recursive { "" } else { " (subfolders need --recursive)" });
            }
            (input.clone(), files)
        };
        let plan = Arc::new(Plan { root, files: files.clone(), mode: mode.clone(), format, keep_tags });
        for src in files {
            let label = src.strip_prefix(&plan.root).map_or_else(|_| src.display().to_string(), |r| r.display().to_string());
            jobs.push(Job { plan: plan.clone(), src, label });
        }
    }
    Ok((jobs, failures))
}

/// Runs `work` on every job with `workers` threads. Results reach `deliver` on this thread as
/// they finish, while a progress line on stderr shows what is in flight. `work` reads `cancel`
/// itself: once it is set the remaining jobs come back at once as cancelled. The first time it is
/// seen set, one line on stderr says the run is stopping.
fn run_pool<T: Send>(jobs: &[Job], workers: usize, cancel: &AtomicBool, style: &Style, work: impl Fn(usize, &dyn Fn(String)) -> T + Sync, mut deliver: impl FnMut(usize, T)) {
    let total = jobs.len();
    let next = AtomicUsize::new(0);
    let active: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());
    let (tx, rx) = mpsc::channel();
    let mut progress = ProgressLine::new();
    thread::scope(|s| {
        for _ in 0..workers.min(total).max(1) {
            let tx = tx.clone();
            let (next, active, work) = (&next, &active, &work);
            s.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    break;
                }
                if let Ok(mut a) = active.lock() {
                    a.push((i, String::new()));
                }
                let result = work(i, &|stage| {
                    if let Ok(mut a) = active.lock() {
                        if let Some(entry) = a.iter_mut().find(|(j, _)| *j == i) {
                            entry.1 = stage;
                        }
                    }
                });
                if let Ok(mut a) = active.lock() {
                    a.retain(|(j, _)| *j != i);
                }
                if tx.send((i, result)).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut finished = 0;
        let mut announced = false;
        loop {
            if !announced && cancel.load(Ordering::Relaxed) {
                announced = true;
                progress.clear();
                eprintln!("{}", style.dim("stopping: files in progress are dropped, originals untouched (Ctrl+C again quits at once)"));
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok((i, result)) => {
                    finished += 1;
                    progress.clear();
                    deliver(i, result);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            let in_flight = active.lock().map(|a| a.iter().map(|(j, stage)| format!("{} {stage}", cut_middle(&jobs[*j].label, 32))).collect::<Vec<_>>().join(" · ")).unwrap_or_default();
            progress.set(&format!("  {finished}/{total} · {in_flight}"));
        }
    });
    progress.clear();
}

/// One result line on stdout, flushed at once so it lands before the next progress redraw.
fn print_line(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The name column: as wide as the longest name shown, up to `NAME_CHARS`.
fn name_width(jobs: &[Job], failures: &[Failure]) -> usize {
    jobs.iter().map(|j| j.label.as_str()).chain(failures.iter().map(|f| f.label.as_str())).map(|l| l.chars().count().min(NAME_CHARS)).max().unwrap_or(4).max(4)
}

fn count(files: usize) -> String {
    format!("{files} file{}", if files == 1 { "" } else { "s" })
}

/// The first line of a file command: "MINILOUD 0.1.0 · process · 5 files".
fn header(style: &Style, command: &str, files: usize, dry_run: bool) -> String {
    let dry = if dry_run { style.dim(" · dry run") } else { String::new() };
    format!("{} {} {} {}{dry}", style.dim("MINILOUD"), VERSION, style.dim(&format!("· {command} ·")), count(files))
}

/// A path as the reader knows it: relative inside the current directory, else absolute.
fn shown(path: &Path) -> String {
    match std::env::current_dir().ok().and_then(|cwd| path.strip_prefix(cwd).ok().map(Path::to_path_buf)) {
        Some(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Some(rel) => rel.display().to_string(),
        None => path.display().to_string(),
    }
}

/// The second line: where the results go, then the settings ("→ review-out · Balanced · ..."). A
/// long folder is cut in the middle so the line stays near `LINE_CHARS`.
fn destination_line(mode: &Mode, settings: &str) -> String {
    let (lead, folder) = match mode {
        Mode::Export(dir) => ("→ ", Some(dir)),
        Mode::ReplaceWithBackup(dir) => ("→ in place, backups in ", Some(dir)),
        Mode::Replace => ("→ in place, no backup", None),
    };
    let fixed = lead.chars().count() + 3 + settings.chars().count();
    let folder = folder.map(|dir| cut_middle(&shown(dir), LINE_CHARS.saturating_sub(fixed).max(24))).unwrap_or_default();
    format!("  {lead}{folder} · {settings}")
}

/// A number for JSON, rounded to two decimals; silence (-inf) becomes absent.
fn num(value: f32) -> Option<f64> {
    value.is_finite().then(|| (f64::from(value) * 100.0).round() / 100.0)
}

/// The counts of a run.
#[derive(Default)]
struct Counts {
    done: usize,
    skipped: usize,
    failed: usize,
    cancelled: usize,
}

/// "3 done · 1 skipped · 1 failed · 2 cancelled · 0:12", colored where it matters.
fn summary(style: &Style, counts: &Counts, done_word: &str, started: Instant) -> String {
    let mut parts = vec![format!("{} {done_word}", counts.done)];
    if counts.skipped > 0 {
        parts.push(style.yellow(&format!("{} skipped", counts.skipped)));
    }
    if counts.failed > 0 {
        parts.push(style.red(&format!("{} failed", counts.failed)));
    }
    if counts.cancelled > 0 {
        parts.push(style.yellow(&format!("{} cancelled", counts.cancelled)));
    }
    parts.push(clock(started.elapsed().as_secs_f64()));
    parts.join(" · ")
}

// ------------------------------------------------------------------ analyze

#[derive(Serialize, Default)]
struct Measured {
    input: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    integrated_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    true_peak_dbtp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_peak_dbfs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plr_lu: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip)]
    levels: Option<Levels>,
    /// For a cancelled file: it was being read when the run stopped (else it never began).
    #[serde(skip)]
    started: bool,
}

fn analyze(mut parser: lexopt::Parser) -> Cli<i32> {
    let mut common = Common::new();
    while let Some(arg) = parser.next()? {
        match arg {
            Short('r') | Long("recursive") => common.recursive = true,
            Short('j') | Long("jobs") => common.jobs = Some(parse_jobs(&mut parser)?),
            Long("json") => common.json = true,
            Long("color") => common.color = parse_color(&mut parser)?,
            Value(path) => common.inputs.push(PathBuf::from(path)),
            Short('h') | Long("help") => {
                print!("{HELP_ANALYZE}");
                return Ok(0);
            }
            _ => return Err(arg.unexpected().into()),
        }
    }
    let (jobs, failures) = collect(&common, &Mode::Replace, Format::Same, false, &[])?;
    if jobs.is_empty() && failures.is_empty() {
        return Err(usage("nothing to measure", "Give audio files, or a folder with some (add --recursive for its subfolders)."));
    }
    let style = Style::for_stdout(common.color);
    let json = common.json;
    let started = Instant::now();
    let name_width = name_width(&jobs, &failures);
    if !json {
        println!("{}", header(&style, "analyze", jobs.len() + failures.len(), false));
        println!("{}", style.dim(&format!("  {}    LUFS    dBTP    peak     PLR   length    rate  ch", pad("file", name_width))));
    }
    let mut counts = Counts::default();
    let mut show = |m: Measured, label: &str| {
        match m.status {
            "done" => counts.done += 1,
            "cancelled" => counts.cancelled += 1,
            _ => counts.failed += 1,
        }
        if json {
            print_line(&serde_json::to_string(&m).unwrap_or_default());
            return;
        }
        if m.status == "cancelled" && !m.started {
            return; // only counted: a line for every file that never began would drown the rest
        }
        let name = pad(&cut_middle(label, NAME_CHARS), name_width);
        let line = match m.levels {
            Some(l) => format!("  {name}  {:>6}  {:>6}  {:>6}  {:>6}  {:>7}  {:>6}  {:>2}", db(l.integrated_lufs), db(l.true_peak_db), db(l.sample_peak_db), db(l.plr()), clock(l.seconds()), l.rate, l.channels),
            None if m.status == "cancelled" => format!("  {name}  {}", style.yellow("cancelled")),
            None => format!("  {name}  {}", style.red(&format!("failed · {}", m.error.as_deref().unwrap_or("")))),
        };
        print_line(&line);
    };
    for f in &failures {
        show(Measured { input: f.input.clone(), status: "failed", error: Some(f.error.clone()), ..Default::default() }, &f.label);
    }
    let cancel = &interrupt::CANCEL;
    let work = |i: usize, stage: &dyn Fn(String)| -> Measured {
        let job = &jobs[i];
        let input = job.src.display().to_string();
        if cancel.load(Ordering::Relaxed) {
            return Measured { input, status: "cancelled", ..Default::default() };
        }
        match batch::analyze(&job.src, cancel, &|share| stage(format!("{:.0}%", share * 100.0))) {
            Ok(l) => Measured {
                input,
                status: "done",
                integrated_lufs: num(l.integrated_lufs),
                true_peak_dbtp: num(l.true_peak_db),
                sample_peak_dbfs: num(l.sample_peak_db),
                plr_lu: num(l.plr()),
                duration_s: num(l.seconds() as f32),
                sample_rate: Some(l.rate),
                channels: Some(l.channels),
                error: None,
                levels: Some(l),
                started: true,
            },
            Err(Problem::Cancelled) => Measured { input, status: "cancelled", started: true, ..Default::default() },
            Err(problem) => Measured { input, status: "failed", error: Some(problem.reason().to_owned()), ..Default::default() },
        }
    };
    run_pool(&jobs, common.workers(), cancel, &Style::for_stderr(common.color), work, |i, m| show(m, &jobs[i].label));
    let line = summary(&style, &counts, "measured", started);
    if json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    Ok(exit_code(&counts))
}

// ------------------------------------------------------------------ process

#[derive(Serialize, Default)]
struct Processed {
    input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    loudness_before_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loudness_after_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    true_peak_after_dbtp: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    drive_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_reduction_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip)]
    report: Option<batch::Report>,
    /// For a cancelled file: it was being worked on when the run stopped (else it never began).
    #[serde(skip)]
    started: bool,
}

struct ProcessArgs {
    common: Common,
    out: Option<PathBuf>,
    in_place: bool,
    backup: Option<PathBuf>,
    no_backup: bool,
    preset: Option<String>,
    settings: Option<PathBuf>,
    target: Option<f32>,
    drive: Option<f32>,
    ceiling: Option<f32>,
    release: Option<f32>,
    lookahead: Option<f32>,
    true_peak: Option<bool>,
    adaptive: Option<bool>,
    max_reduction: Option<f32>,
    format: Format,
    keep_tags: bool,
    dry_run: bool,
}

fn parse_process(mut parser: lexopt::Parser) -> Cli<Option<ProcessArgs>> {
    let mut a = ProcessArgs {
        common: Common::new(),
        out: None,
        in_place: false,
        backup: None,
        no_backup: false,
        preset: None,
        settings: None,
        target: None,
        drive: None,
        ceiling: None,
        release: None,
        lookahead: None,
        true_peak: None,
        adaptive: None,
        max_reduction: None,
        format: Format::Same,
        keep_tags: true,
        dry_run: false,
    };
    fn number(parser: &mut lexopt::Parser, flag: &str) -> Cli<f32> {
        let text = parser.value()?.string()?;
        text.trim().parse::<f32>().map_err(|_| usage(format!("{flag} expects a number, not '{text}'"), "Run miniloud-cli process --help for the ranges."))
    }
    fn switch(parser: &mut lexopt::Parser, flag: &str) -> Cli<bool> {
        let text = parser.value()?.string()?;
        match text.to_ascii_lowercase().as_str() {
            "on" | "1" | "true" | "yes" => Ok(true),
            "off" | "0" | "false" | "no" => Ok(false),
            _ => Err(usage(format!("{flag} expects on or off, not '{text}'"), "Run miniloud-cli process --help for the options.")),
        }
    }
    while let Some(arg) = parser.next()? {
        match arg {
            Short('r') | Long("recursive") => a.common.recursive = true,
            Short('j') | Long("jobs") => a.common.jobs = Some(parse_jobs(&mut parser)?),
            Long("json") => a.common.json = true,
            Long("color") => a.common.color = parse_color(&mut parser)?,
            Value(path) => a.common.inputs.push(PathBuf::from(path)),
            Short('h') | Long("help") => {
                print!("{HELP_PROCESS}");
                return Ok(None);
            }
            Long("out") => a.out = Some(PathBuf::from(parser.value()?)),
            Long("in-place") => a.in_place = true,
            Long("backup") => a.backup = Some(PathBuf::from(parser.value()?)),
            Long("no-backup") => a.no_backup = true,
            Long("preset") => a.preset = Some(parser.value()?.string()?),
            Long("settings") => a.settings = Some(PathBuf::from(parser.value()?)),
            Long("target-lufs") => a.target = Some(number(&mut parser, "--target-lufs")?),
            Long("drive") => a.drive = Some(number(&mut parser, "--drive")?),
            Long("ceiling") => a.ceiling = Some(number(&mut parser, "--ceiling")?),
            Long("release") => a.release = Some(number(&mut parser, "--release")?),
            Long("lookahead") => a.lookahead = Some(number(&mut parser, "--lookahead")?),
            Long("true-peak") => a.true_peak = Some(switch(&mut parser, "--true-peak")?),
            Long("adaptive") => a.adaptive = Some(switch(&mut parser, "--adaptive")?),
            Long("max-reduction") => {
                let text = parser.value()?.string()?;
                a.max_reduction = Some(if text.eq_ignore_ascii_case("off") {
                    GUARD_OFF_DB
                } else {
                    text.trim().parse::<f32>().map_err(|_| usage(format!("--max-reduction expects a number or off, not '{text}'"), "Give 3 to 24 dB, or off."))?
                });
            }
            Long("format") => {
                let text = parser.value()?.string()?;
                a.format = match text.to_ascii_lowercase().as_str() {
                    "same" => Format::Same,
                    "flac" => Format::Flac,
                    "wav" => Format::Wav,
                    "aiff" | "aif" => Format::Aiff,
                    _ => return Err(usage(format!("--format does not take '{text}'"), "Use same, flac, wav or aiff.")),
                };
            }
            Long("no-tags") => a.keep_tags = false,
            Short('n') | Long("dry-run") => a.dry_run = true,
            _ => return Err(arg.unexpected().into()),
        }
    }
    Ok(Some(a))
}

/// The settings the flags describe: defaults, then the preset, the file, then each flag.
fn resolve_settings(a: &ProcessArgs) -> Cli<Settings> {
    let params = Params::default();
    if let Some(name) = &a.preset {
        match factory_preset(name) {
            Some(preset) => {
                for (id, value) in preset_values(preset) {
                    params.set_normalized(id, value);
                }
            }
            None => match user_presets::load(name) {
                Some(text) => {
                    params.load(&text);
                }
                None => return Err(usage(format!("no preset named '{name}'"), "Run miniloud-cli presets to list them.")),
            },
        }
    }
    if let Some(file) = &a.settings {
        let text = fs::read_to_string(file).map_err(|e| usage(format!("cannot read {}: {e}", file.display()), "Give a key=value settings file (see miniloud-cli schema)."))?;
        params.load(&text);
    }
    // Flags, each checked against its parameter's range.
    let set = |id: ParamId, plain: f32, flag: &str| -> Cli<()> {
        let def = id.def();
        if let Kind::Float { min, max, .. } = def.kind {
            if !(min..=max).contains(&plain) {
                // + 0.0 turns -0.0 into 0.0, so the drive range never reads "-0".
                let (lo, hi) = if id == ParamId::Threshold { (-max + 0.0, -min + 0.0) } else { (min, max) };
                return Err(usage(format!("{flag} must be between {lo} and {hi} {}", def.unit), "Run miniloud-cli process --help for the ranges."));
            }
        }
        params.set_normalized(id, def.to_normalized(plain));
        Ok(())
    };
    if let Some(drive) = a.drive {
        set(ParamId::Threshold, -drive, "--drive")?;
    }
    if let Some(ceiling) = a.ceiling {
        set(ParamId::Output, ceiling, "--ceiling")?;
    }
    if let Some(release) = a.release {
        set(ParamId::Release, release, "--release")?;
    }
    if let Some(lookahead) = a.lookahead {
        set(ParamId::Lookahead, lookahead, "--lookahead")?;
    }
    if let Some(on) = a.true_peak {
        set(ParamId::TruePeak, on as u8 as f32, "--true-peak")?;
    }
    if let Some(on) = a.adaptive {
        set(ParamId::Adaptive, on as u8 as f32, "--adaptive")?;
    }
    if let Some(limit) = a.max_reduction {
        set(ParamId::MaxReduction, limit, "--max-reduction")?;
    }
    Ok(params.settings())
}

/// A factory preset by name, ignoring case, spaces, dashes and underscores ("dj-master").
fn factory_preset(name: &str) -> Option<&'static miniloud_dsp::Preset> {
    let key = |s: &str| s.to_lowercase().replace([' ', '-', '_'], "");
    PRESETS.iter().find(|p| key(p.name) == key(name))
}

/// The settings in words for the header: preset or custom values, drive and ceiling.
fn describe(settings: &Settings, target: Option<f32>) -> String {
    let character = PRESETS
        .iter()
        .find(|p| (p.output_db - settings.output_db).abs() < 1e-3 && (p.release_ms - settings.release_ms).abs() < 1e-3 && (p.lookahead_ms - settings.lookahead_ms).abs() < 1e-3 && p.true_peak == settings.true_peak && p.adaptive == settings.adaptive_release)
        .map_or_else(|| format!("release {:.0} ms · lookahead {:.2} ms", settings.release_ms, settings.lookahead_ms), |p| p.name.to_owned());
    let drive = match target {
        Some(t) => format!("target {t:.1} LUFS"),
        None => format!("drive {} dB", signed(-settings.threshold_db)),
    };
    let unit = if settings.true_peak { "dBTP" } else { "dB" };
    let mut text = format!("{character} · {drive} · ceiling {:.1} {unit}", settings.output_db);
    if settings.max_reduction_db < GUARD_OFF_DB {
        text.push_str(&format!(" · guard {:.0} dB", settings.max_reduction_db));
    }
    text
}

/// The same folder, whichever way it was written.
fn same_place(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
    canon(a) == canon(b)
}

/// Why the target was not reached, in one line.
fn target_note(found: &Match, target: f32) -> String {
    if found.passes == 0 {
        "silent file: nothing to bring to the target".to_owned()
    } else if found.drive_db >= DRIVE_RANGE.1 - 1e-3 {
        format!("target {target:.1} not reached: {} LUFS at +{:.0} dB drive, the most", db(found.lufs), DRIVE_RANGE.1)
    } else if found.drive_db <= DRIVE_RANGE.0 + 1e-3 {
        format!("already {} LUFS with no drive, louder than the target {target:.1}", db(found.lufs))
    } else {
        format!("target {target:.1} not reached after {} passes: {} LUFS", found.passes, db(found.lufs))
    }
}

fn process(parser: lexopt::Parser) -> Cli<i32> {
    let Some(a) = parse_process(parser)? else { return Ok(0) };
    let hint = "Run miniloud-cli process --help for the options.";
    let mode = match (&a.out, a.in_place, &a.backup, a.no_backup) {
        (Some(_), true, _, _) => return Err(usage("--out and --in-place cannot both be given", hint)),
        (Some(dir), false, None, false) => Mode::Export(std::path::absolute(dir).unwrap_or_else(|_| dir.clone())),
        (Some(_), false, _, _) => return Err(usage("--backup and --no-backup only go with --in-place", hint)),
        (None, true, Some(_), true) => return Err(usage("--backup and --no-backup cannot both be given", hint)),
        (None, true, Some(dir), false) => Mode::ReplaceWithBackup(std::path::absolute(dir).unwrap_or_else(|_| dir.clone())),
        (None, true, None, true) => Mode::Replace,
        (None, true, None, false) => return Err(usage("--in-place needs --backup DIR or --no-backup", "Keep the originals with --backup DIR, or spell out --no-backup to replace them for good.")),
        (None, false, _, _) => return Err(usage("say where the results go", "Use --out DIR, or --in-place with --backup DIR or --no-backup.")),
    };
    let settings = resolve_settings(&a)?;
    if a.target.is_some() && a.drive.is_some() {
        return Err(usage("--target-lufs finds the drive itself; --drive cannot be given too", hint));
    }
    if let Some(target) = a.target {
        if !(-60.0..=0.0).contains(&target) {
            return Err(usage(format!("--target-lufs {target} is out of range"), "Give a loudness between -60 and 0 LUFS (streaming about -14, club -9 to -8)."));
        }
    }
    let common = &a.common;
    let skip: Vec<&Path> = match &mode {
        Mode::Export(dir) | Mode::ReplaceWithBackup(dir) => vec![dir.as_path()],
        Mode::Replace => Vec::new(),
    };
    let (jobs, failures) = collect(common, &mode, a.format, a.keep_tags, &skip)?;
    if let Mode::Export(dir) | Mode::ReplaceWithBackup(dir) = &mode {
        if jobs.iter().any(|j| same_place(dir, &j.plan.root)) {
            let which = if matches!(mode, Mode::Export(_)) { "output" } else { "backup" };
            return Err(usage(format!("the {which} folder is the source folder"), "Give another folder, or a subfolder of it."));
        }
    }
    if jobs.is_empty() && failures.is_empty() {
        return Err(usage("nothing to process", "Give audio files, or a folder with some (add --recursive for its subfolders)."));
    }

    let style = Style::for_stdout(common.color);
    let json = common.json;
    let started = Instant::now();
    let name_width = name_width(&jobs, &failures);
    if !json {
        println!("{}", header(&style, "process", jobs.len() + failures.len(), a.dry_run));
        println!("{}", style.dim(&destination_line(&mode, &describe(&settings, a.target))));
    }

    let mut counts = Counts::default();
    let ceiling = settings.output_db;
    let mut show = |p: Processed, label: &str| {
        match p.status {
            "done" | "planned" => counts.done += 1,
            "skipped" => counts.skipped += 1,
            "cancelled" => counts.cancelled += 1,
            _ => counts.failed += 1,
        }
        if json {
            print_line(&serde_json::to_string(&p).unwrap_or_default());
            return;
        }
        if p.status == "cancelled" && !p.started {
            return; // only counted: a line for every file that never began would drown the rest
        }
        let name = pad(&cut_middle(label, NAME_CHARS), name_width);
        let line = match (p.status, &p.report) {
            ("done", Some(r)) => {
                let after = format!("{:>6}", db(r.output.integrated_lufs));
                let after = if p.note.is_some() { style.yellow(&after) } else { style.green(&after) };
                let peak = db(r.output.true_peak_db);
                let peak = if r.output.true_peak_db > ceiling + 0.1 { style.red(&peak) } else { peak };
                let note = p.note.as_deref().map(|n| format!(" · {}", style.yellow(n))).unwrap_or_default();
                format!(
                    "  {name}  {:>6} → {after} LUFS · {peak} dBTP · max reduction {:.1} dB · drive {} dB{note}",
                    db(r.input.integrated_lufs),
                    r.reduction_db,
                    signed(p.drive_db.unwrap_or(0.0) as f32)
                )
            }
            ("planned", _) => format!("  {name}  {} {}", style.dim("→"), p.output.as_deref().unwrap_or("")),
            ("skipped", _) => format!("  {name}  {}", style.yellow(&format!("skipped · {}", p.error.as_deref().unwrap_or("")))),
            ("cancelled", _) => format!("  {name}  {}", style.yellow("cancelled")),
            _ => format!("  {name}  {}", style.red(&format!("failed · {}", p.error.as_deref().unwrap_or("")))),
        };
        print_line(&line);
    };
    for f in &failures {
        show(Processed { input: f.input.clone(), status: "failed", error: Some(f.error.clone()), ..Default::default() }, &f.label);
    }

    let cancel = &interrupt::CANCEL;
    if let Err(problem) = batch::validate(jobs.iter().map(|j| (j.plan.as_ref(), j.src.as_path())), cancel) {
        let error = format!("Batch stopped before writing. {problem}");
        if json {
            for job in &jobs {
                let status = if problem == Problem::Cancelled { "cancelled" } else { "failed" };
                show(Processed { input: job.src.display().to_string(), status, error: Some(error.clone()), ..Default::default() }, &job.label);
            }
        } else {
            eprintln!("{error}");
        }
        return Ok(if problem == Problem::Cancelled { interrupt::EXIT_CODE } else { 1 });
    }
    let replacing = !matches!(mode, Mode::Export(_));
    let work = |i: usize, stage: &dyn Fn(String)| -> Processed {
        let job = &jobs[i];
        let dest = batch::destination(&job.plan, &job.src);
        let mut p = Processed { input: job.src.display().to_string(), output: Some(dest.display().to_string()), status: "done", ..Default::default() };
        if cancel.load(Ordering::Relaxed) {
            p.status = "cancelled";
            p.output = None;
            return p;
        }
        let skip_lossy = replacing && !batch::is_lossless(&job.src);
        if a.dry_run || skip_lossy {
            if skip_lossy {
                p.status = "skipped";
                p.error = Some("lossy files can only be exported (use --out)".to_owned());
                p.output = None;
            } else {
                p.status = "planned";
                if let Some(backup) = batch::backup(&job.plan, &job.src) {
                    p.output = Some(format!("{} (backup {})", dest.display(), backup.display()));
                }
            }
            return p;
        }
        let mut settings = settings;
        if let Some(target) = a.target {
            p.target_lufs = num(target);
            let searching = |step: Step, share: f32| {
                let percent = share * 100.0;
                stage(match step {
                    Step::Decoding => format!("decoding {percent:.0}%"),
                    Step::Measuring => format!("measuring {percent:.0}%"),
                    Step::Pass(pass) => format!("pass {pass} {percent:.0}%"),
                });
            };
            let found = match batch::find_drive(&job.src, settings, target, TARGET_TOLERANCE, cancel, &searching) {
                Ok(found) => found,
                Err(problem) => return problem_result(p, problem),
            };
            settings.threshold_db = -found.drive_db;
            if !found.reached {
                p.note = Some(target_note(&found, target));
            }
        }
        match batch::process(&job.plan, &job.src, settings, cancel, &|share| stage(format!("{:.0}%", share * 100.0))) {
            Ok(report) => {
                p.loudness_before_lufs = num(report.input.integrated_lufs);
                p.loudness_after_lufs = num(report.output.integrated_lufs);
                p.true_peak_after_dbtp = num(report.output.true_peak_db);
                p.drive_db = num(-settings.threshold_db + 0.0);
                p.max_reduction_db = num(report.reduction_db);
                p.report = Some(report);
                p
            }
            Err(problem) => problem_result(p, problem),
        }
    };
    run_pool(&jobs, common.workers(), cancel, &Style::for_stderr(common.color), work, |i, p| show(p, &jobs[i].label));
    let line = summary(&style, &counts, if a.dry_run { "planned" } else { "done" }, started);
    if json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
    Ok(exit_code(&counts))
}

/// 130 after Ctrl+C, else 1 when some files were skipped or failed, else 0.
fn exit_code(counts: &Counts) -> i32 {
    if counts.cancelled > 0 {
        interrupt::EXIT_CODE
    } else if counts.skipped + counts.failed > 0 {
        1
    } else {
        0
    }
}

fn problem_result(mut p: Processed, problem: Problem) -> Processed {
    p.status = match problem {
        Problem::Skipped(_) => "skipped",
        Problem::Failed(_) => "failed",
        Problem::Cancelled => "cancelled",
    };
    p.started = true;
    p.error = (p.status != "cancelled").then(|| problem.reason().to_owned());
    p.output = None;
    p
}

// ------------------------------------------------------------------ presets and schema

#[derive(Serialize)]
struct PresetRow {
    name: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    drive_db: Option<f64>,
    ceiling_db: f64,
    release_ms: f64,
    lookahead_ms: f64,
    true_peak: bool,
    adaptive: bool,
    /// Absent when the guard is off (factory presets leave it as it is).
    #[serde(skip_serializing_if = "Option::is_none")]
    max_reduction_db: Option<f64>,
}

fn presets(mut parser: lexopt::Parser) -> Cli<i32> {
    let (mut json, mut color) = (false, ColorChoice::Auto);
    while let Some(arg) = parser.next()? {
        match arg {
            Long("json") => json = true,
            Long("color") => color = parse_color(&mut parser)?,
            Short('h') | Long("help") => {
                print!("{HELP_PRESETS}");
                return Ok(0);
            }
            _ => return Err(arg.unexpected().into()),
        }
    }
    let round = |v: f32| (f64::from(v) * 100.0).round() / 100.0;
    let mut rows: Vec<PresetRow> = PRESETS
        .iter()
        .map(|p| PresetRow { name: p.name.to_owned(), kind: "factory", drive_db: None, ceiling_db: round(p.output_db), release_ms: round(p.release_ms), lookahead_ms: round(p.lookahead_ms), true_peak: p.true_peak, adaptive: p.adaptive, max_reduction_db: None })
        .collect();
    let folder = folders::settings().map(|d| d.join("Presets"));
    for name in user_presets::list() {
        let Some(text) = user_presets::load(&name) else { continue };
        let params = Params::default();
        params.load(&text);
        let s = params.settings();
        rows.push(PresetRow {
            name,
            kind: "user",
            drive_db: Some(round(-s.threshold_db + 0.0)),
            ceiling_db: round(s.output_db),
            release_ms: round(s.release_ms),
            lookahead_ms: round(s.lookahead_ms),
            true_peak: s.true_peak,
            adaptive: s.adaptive_release,
            max_reduction_db: (s.max_reduction_db < GUARD_OFF_DB).then(|| round(s.max_reduction_db)),
        });
    }
    if json {
        let value = serde_json::json!({ "presets": rows, "user_folder": folder.as_ref().map(|f| f.display().to_string()) });
        println!("{value}");
        return Ok(0);
    }
    let style = Style::for_stdout(color);
    let on_off = |b: bool| if b { "on" } else { "off" };
    println!("{} {} {}", style.dim("MINILOUD"), VERSION, style.dim("· presets"));
    println!("{}", style.dim("  factory           ceiling   release   lookahead   true peak   adaptive"));
    for r in rows.iter().filter(|r| r.kind == "factory") {
        println!("  {:<16}  {:>7}  {:>8}  {:>10}  {:>10}  {:>9}", r.name, format!("{:.1} dB", r.ceiling_db), format!("{:.0} ms", r.release_ms), format!("{:.2} ms", r.lookahead_ms), on_off(r.true_peak), on_off(r.adaptive));
    }
    let users: Vec<&PresetRow> = rows.iter().filter(|r| r.kind == "user").collect();
    println!("{}", style.dim(&format!("  user {}", folder.as_ref().map(|f| format!("({})", f.display())).unwrap_or_default())));
    if users.is_empty() {
        println!("  {}", style.dim("none yet: save one in the app or the plugin"));
    }
    for r in users {
        let guard = r.max_reduction_db.map_or("off".to_owned(), |v| format!("{v:.0} dB"));
        println!(
            "  {:<16}  drive {} dB · ceiling {:.1} dB · release {:.0} ms · lookahead {:.2} ms · true peak {} · adaptive {} · max reduction {guard}",
            r.name,
            signed(r.drive_db.unwrap_or(0.0) as f32),
            r.ceiling_db,
            r.release_ms,
            r.lookahead_ms,
            on_off(r.true_peak),
            on_off(r.adaptive)
        );
    }
    Ok(0)
}

fn schema(mut parser: lexopt::Parser) -> Cli<i32> {
    let mut json = false;
    while let Some(arg) = parser.next()? {
        match arg {
            Long("json") => json = true,
            Short('h') | Long("help") => {
                print!("{HELP_SCHEMA}");
                return Ok(0);
            }
            _ => return Err(arg.unexpected().into()),
        }
    }
    // Bypass is left out: files are always processed.
    let flags = [(ParamId::Threshold, "--drive"), (ParamId::Output, "--ceiling"), (ParamId::Release, "--release"), (ParamId::Lookahead, "--lookahead"), (ParamId::TruePeak, "--true-peak"), (ParamId::Adaptive, "--adaptive"), (ParamId::MaxReduction, "--max-reduction")];
    let parameters: Vec<serde_json::Value> = flags
        .iter()
        .map(|&(id, flag)| {
            let def = id.def();
            let mut v = serde_json::json!({ "key": def.key, "name": def.name, "flag": flag, "unit": def.unit });
            match def.kind {
                Kind::Float { min, max, off, .. } => {
                    v["type"] = "float".into();
                    v["min"] = min.into();
                    v["max"] = max.into();
                    v["default"] = def.default.into();
                    if let Some(off) = off {
                        v["off_at"] = off.into();
                        v["note"] = "the guard is off at or above off_at; the flag also takes 'off'".into();
                    }
                    if id == ParamId::Threshold {
                        v["note"] = "--drive D stores threshold = -D: drive goes from 0 to 30 dB".into();
                    }
                }
                Kind::Bool => {
                    v["type"] = "bool".into();
                    v["default"] = (def.default >= 0.5).into();
                }
            }
            v
        })
        .collect();
    let value = serde_json::json!({
        "parameters": parameters,
        "settings_file": "one key=value line per parameter key, as user presets and the plugin state are saved; missing keys keep their defaults",
        "presets": PRESETS.iter().map(|p| p.name).collect::<Vec<_>>(),
        "target": { "flag": "--target-lufs", "tolerance_lu": TARGET_TOLERANCE, "drive_range_db": [DRIVE_RANGE.0, DRIVE_RANGE.1] },
        "formats": { "input": ["flac", "wav", "aif", "aiff", "mp3", "m4a", "aac", "ogg"], "output": ["same", "flac", "wav", "aiff"] },
        "exit_codes": { "0": "every file done", "1": "some files skipped or failed", "2": "usage error", "130": "stopped with Ctrl+C" },
    });
    if json {
        println!("{value}");
    } else {
        println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
    }
    Ok(0)
}
