use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use bytesize::ByteSize;
use clap::Args;
use color_eyre::Result;
use owo_colors::{OwoColorize, Stream, Style};
use serde_json::json;

use crate::cli::EncodeArgs;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
use crate::core::plan;
use crate::encoders::avif::encode::EncodeProgress;
use crate::utils::parse_files;

/// Converting images: the program's arguments when no command is given.
#[derive(Args, Debug, Clone)]
pub struct Convert {
    /// Images, or directories to search for them, to convert to AVIF.
    #[clap(value_name = "PATH", required = true)]
    pub path: Vec<PathBuf>,

    /// How deep to search for images in directories.
    #[clap(long, value_name = "LEVEL")]
    pub depth: Option<usize>,

    /// Benchmark mode: encode but do not write output files.
    #[clap(long, default_value_t = false, conflicts_with = "output_file")]
    pub benchmark: bool,

    /// Output file (single input) or directory (any number of inputs).
    #[clap(short, long, value_name = "OUTPUT")]
    pub output_file: Option<PathBuf>,

    /// Send a desktop notification when all jobs finish.
    #[clap(short = 'N', long, default_value_t = false)]
    pub notify: bool,

    /// Score each result with SSIMULACRA 2 (~90 visually lossless, 70 high,
    /// 50 medium). Decodes the output again, so it costs extra time.
    #[clap(long, default_value_t = false)]
    pub score: bool,

    /// Open a window that shows the encode as it goes, then compares the
    /// result with the original. With several files it moves on to the next
    /// one encoding as each finishes. Skips the TUI.
    #[cfg(feature = "viewer")]
    #[clap(long, default_value_t = false, conflicts_with = "dry_run")]
    pub view: bool,

    /// List what would be converted and where to, without encoding.
    #[clap(long, default_value_t = false)]
    pub dry_run: bool,

    /// Print one JSON object per line for each file and one for the whole
    /// run, instead of text. Skips the TUI.
    #[clap(long, default_value_t = false, conflicts_with = "quiet")]
    pub json: bool,

    /// Print errors only.
    #[clap(long, default_value_t = false)]
    pub quiet: bool,

    /// Print to the terminal instead of opening the TUI.
    #[clap(long, default_value_t = false)]
    pub no_tui: bool,

    #[command(flatten)]
    pub encode: EncodeArgs,
}

impl Convert {
    /// Pipeline options from the command line.
    pub fn encode_opts(&self) -> EncodeOpts {
        EncodeOpts {
            benchmark: self.benchmark,
            output_file: self.output_file.clone(),
            score: self.score,
            ..EncodeOpts::from_args(&self.encode)
        }
    }

    /// Whether the output is text or JSON rather than the TUI.
    pub fn prints(&self) -> bool {
        self.no_tui || self.json || self.dry_run
    }

    /// `--view` shows a window instead of the TUI.
    pub fn wants_window(&self) -> bool {
        #[cfg(feature = "viewer")]
        return self.view;
        #[cfg(not(feature = "viewer"))]
        false
    }

    /// Fails on paths that don't exist, before anything is converted. A
    /// command name among them means options came before the command
    /// (`-q 80 watch dir`), which clap reads as paths to convert.
    pub fn check_paths(&self) -> Result<()> {
        use clap::CommandFactory;
        let missing: Vec<&PathBuf> = self.path.iter().filter(|p| !p.exists()).collect();
        if missing.is_empty() {
            return Ok(());
        }
        let commands = crate::cli::Args::command();
        if let Some(cmd) = missing
            .iter()
            .find_map(|p| commands.find_subcommand(p.as_os_str()))
        {
            let name = cmd.get_name();
            color_eyre::eyre::bail!(
                "no file named `{name}`. To run the `{name}` command, put its \
                 options after it: avif-converter {name} [OPTIONS] ..."
            );
        }
        let list = missing
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        color_eyre::eyre::bail!(
            "{} not found: {list}",
            if missing.len() == 1 { "path" } else { "paths" }
        );
    }

    pub fn run(self) -> Result<()> {
        let files: Vec<PathBuf> = parse_files(&self.path, self.depth)
            .into_iter()
            .map(|f| f.metadata.path.clone())
            .collect();
        if files.is_empty() && !self.json {
            println!("No image files found.");
            return Ok(());
        }

        let opts = self.encode_opts();
        opts.validate(files.len())?;
        if self.dry_run {
            return self.print_plan(&files, &opts);
        }

        let total_files = files.len();
        if !self.quiet && !self.json {
            println!("Converting {total_files} file(s)...");
        }

        #[cfg(feature = "viewer")]
        if self.view {
            return self.run_with_window(files, opts);
        }

        let (tx, rx) = mpsc::channel::<ConvEvent>();
        std::thread::spawn(move || run_pipeline(files, opts, tx));
        let (success, total_orig, total_enc) = report(rx, self.style(), total_files, |_| {});
        self.finish(success, total_files, total_orig, total_enc)
    }
}

impl Convert {
    fn style(&self) -> Output {
        match (self.json, self.quiet) {
            (true, _) => Output::Json,
            (_, true) => Output::Quiet,
            _ => Output::Text,
        }
    }

    /// `--dry-run`: each source, its size and its output, or why it would
    /// fail. Only names and what is on disk are checked, not the images.
    fn print_plan(&self, files: &[PathBuf], opts: &EncodeOpts) -> Result<()> {
        let mut failures = 0;
        let mut total = 0;
        for (file, output) in files.iter().zip(plan::outputs(files, opts)) {
            let size = file.metadata().map_or(0, |m| m.len());
            total += size;
            let output = output.and_then(|o| match o {
                Some(o) if o.exists() && !opts.overwrite => Err(format!(
                    "{} already exists (--overwrite writes over it)",
                    o.display()
                )),
                o => Ok(o),
            });
            failures += usize::from(output.is_err());
            if self.json {
                let (output, error) = match &output {
                    Ok(o) => (o.as_deref().map(Path::to_string_lossy), None),
                    Err(e) => (None, Some(e)),
                };
                print_json(json!({
                    "event": "planned",
                    "source": file.to_string_lossy(),
                    "output": output,
                    "original_size": size,
                    "deletes_source": opts.replace && !opts.benchmark && error.is_none(),
                    "error": error,
                }));
                continue;
            }
            let size = size_str(size, Style::new().blue().bold());
            match output {
                Err(e) => println!("  {} {}  {size}: {e}", cross_out(), file.display()),
                Ok(output) => {
                    let output = match output {
                        Some(o) => o.display().to_string(),
                        None if opts.benchmark => "nothing saved".to_owned(),
                        None => format!("named by its {:?}", opts.name_type).to_lowercase(),
                    };
                    println!("  {}  {size}  -> {output}", file.display());
                }
            }
        }
        if !self.json {
            println!(
                "\nDry run: {} file(s), {}; {failures} would fail. q{} s{} {}-bit{}",
                files.len(),
                ByteSize::b(total),
                opts.quality,
                opts.speed,
                opts.bit_depth,
                if opts.replace && !opts.benchmark {
                    "; originals would be deleted"
                } else {
                    ""
                },
            );
        }
        Ok(())
    }

    /// Encodes with the viewer open: each file live while it encodes, and the
    /// comparison once there's no other to move on to. The window runs on this thread;
    /// the terminal report goes on as usual.
    #[cfg(feature = "viewer")]
    fn run_with_window(&self, files: Vec<PathBuf>, mut opts: EncodeOpts) -> Result<()> {
        use crate::viewer;

        let total_files = files.len();
        opts.preview = true;
        let (tx, rx) = mpsc::channel::<ConvEvent>();
        std::thread::spawn(move || run_pipeline(files, opts, tx));

        let (first_tx, first_rx) = mpsc::channel();
        let (next_tx, next_rx) = mpsc::channel();
        let style = self.style();
        let (success, total_orig, total_enc) = std::thread::scope(|s| {
            // The senders move in, so they close when the report ends.
            let reporter = s.spawn(move || {
                let mut following = Following::default();
                let mut first_tx = Some(first_tx);
                report(rx, style, total_files, |event| {
                    let Some(request) = following.next(event) else {
                        return;
                    };
                    let _ = match first_tx.take() {
                        Some(tx) => tx.send(request),
                        None => next_tx.send(request),
                    };
                })
            });
            // No Begin means the encode never started; its error is printed.
            if let Ok(first) = first_rx.recv() {
                if let Err(e) = viewer::watch(first, next_rx) {
                    eprintln!("  {} viewer: {e}", cross());
                }
            }
            reporter.join().expect("report thread panicked")
        });
        self.finish(success, total_files, total_orig, total_enc)
    }

    fn finish(
        &self,
        success: usize,
        total_files: usize,
        total_orig: u64,
        total_enc: u64,
    ) -> Result<()> {
        if self.notify {
            crate::console::notify(
                "Conversion completed",
                &format!(
                    "Converted {success}/{total_files}\n{} -> {}",
                    ByteSize::b(total_orig),
                    ByteSize::b(total_enc),
                ),
            )?;
        }

        let failed = total_files - success;
        if failed > 0 {
            // The errors were printed as they came; this sets the exit code.
            color_eyre::eyre::bail!("{failed} of {total_files} file(s) failed");
        }
        Ok(())
    }
}

/// What `--view` shows as a run goes on.
#[cfg(feature = "viewer")]
#[derive(Default)]
struct Following {
    /// The file whose encode is shown.
    shown: Option<PathBuf>,
    /// The others being encoded, oldest first.
    waiting: Vec<(PathBuf, Arc<crate::core::preview::LivePreview>)>,
}

#[cfg(feature = "viewer")]
impl Following {
    /// What to show after `event`, if that changes.
    fn next(&mut self, event: &ConvEvent) -> Option<crate::viewer::Request> {
        use crate::viewer::Request;
        let (path, output) = match event {
            ConvEvent::Begin { path, preview, .. } => {
                self.waiting.push((path.clone(), preview.clone()?));
                return self.move_on();
            }
            ConvEvent::Done { path, output, .. } => (path, output.as_ref()),
            ConvEvent::Error { path, .. } | ConvEvent::Cancelled { path } => (path, None),
            ConvEvent::Finished { .. } => return None,
        };
        self.waiting.retain(|(p, _)| p != path);
        if self.shown.as_ref() != Some(path) {
            return None;
        }
        self.shown = None;
        // With nothing else encoding, the saved file, unless the source was
        // removed (--replace): the live picture is the same.
        self.move_on().or_else(|| {
            Some(Request::Files {
                original: path.is_file().then(|| path.clone())?,
                encoded: output?.clone(),
            })
        })
    }

    /// The next encode, if none is shown.
    fn move_on(&mut self) -> Option<crate::viewer::Request> {
        if self.shown.is_some() || self.waiting.is_empty() {
            return None;
        }
        let (original, preview) = self.waiting.remove(0);
        self.shown = Some(original.clone());
        Some(crate::viewer::Request::Live { original, preview })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    Text,
    Quiet,
    Json,
}

/// One line on stdout. A reader that went away (`| head`) isn't an error.
fn print_json(value: serde_json::Value) {
    let _ = writeln!(std::io::stdout(), "{value}");
}

/// The line on stderr that shows how far the encodes are, when that is a
/// terminal.
struct ProgressLine {
    on: bool,
    total: usize,
    finished: usize,
    active: Vec<(PathBuf, Arc<EncodeProgress>)>,
}

impl ProgressLine {
    const EVERY: Duration = Duration::from_millis(100);

    fn follow(&mut self, event: &ConvEvent) {
        match event {
            ConvEvent::Begin { path, progress, .. } => {
                self.active.push((path.clone(), Arc::clone(progress)));
            }
            ConvEvent::Done { path, .. }
            | ConvEvent::Error { path, .. }
            | ConvEvent::Cancelled { path } => {
                self.active.retain(|(p, _)| p != path);
                self.finished += 1;
            }
            ConvEvent::Finished { .. } => {}
        }
    }

    fn text(&self, width: usize) -> String {
        let running: f32 = self.active.iter().map(|(_, p)| p.fraction()).sum();
        let percent = (self.finished as f32 + running) / self.total.max(1) as f32 * 100.;
        let names: Vec<_> = self
            .active
            .iter()
            .filter_map(|(p, _)| Some(p.file_name()?.to_string_lossy()))
            .collect();
        let line = format!(
            "  {percent:3.0}%  {}/{}  {}",
            self.finished,
            self.total,
            names.join(", ")
        );
        // Must stay on one line to be cleared. Wide letters take two cells.
        let mut cells = 0;
        line.chars()
            .map(|c| if c.is_control() { '?' } else { c })
            .take_while(|c| {
                cells += if c.is_ascii() { 1 } else { 2 };
                cells < width
            })
            .collect()
    }

    fn draw(&self) {
        if self.on && !self.active.is_empty() {
            let width = crossterm::terminal::size().map_or(80, |(w, _)| w.into());
            eprint!("\r\x1b[K{}", self.text(width));
        }
    }

    fn clear(&self) {
        if self.on {
            eprint!("\r\x1b[K");
        }
    }
}

/// Prints each event as it comes; `on_event` sees it first. Returns the
/// files done and their total sizes before and after.
fn report(
    rx: mpsc::Receiver<ConvEvent>,
    style: Output,
    total_files: usize,
    mut on_event: impl FnMut(&ConvEvent),
) -> (usize, u64, u64) {
    let mut success = 0usize;
    let mut total_orig = 0u64;
    let mut total_enc = 0u64;

    let mut progress = ProgressLine {
        on: style != Output::Quiet && std::io::stderr().is_terminal(),
        total: total_files,
        finished: 0,
        active: vec![],
    };

    loop {
        let event = match rx.recv_timeout(ProgressLine::EVERY) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => {
                progress.draw();
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        on_event(&event);
        progress.follow(&event);
        progress.clear();
        match event {
            ConvEvent::Begin { .. } => {}
            ConvEvent::Done {
                path,
                output,
                orig_size,
                enc_size,
                elapsed,
                score,
            } => {
                success += 1;
                total_orig += orig_size;
                total_enc += enc_size;
                match style {
                    Output::Text => {}
                    Output::Quiet => continue,
                    Output::Json => {
                        print_json(json!({
                            "event": "done",
                            "source": path.to_string_lossy(),
                            "output": output.as_deref().map(Path::to_string_lossy),
                            "original_size": orig_size,
                            "encoded_size": enc_size,
                            "seconds": elapsed.as_secs_f64(),
                            "score": score,
                        }));
                        continue;
                    }
                }

                let name = path.file_name().unwrap_or_default().to_string_lossy();
                println!(
                    "  {name}  {} -> {}  ({})  {elapsed:.2?}",
                    size_str(orig_size, Style::new().blue().bold()),
                    size_str(enc_size, Style::new().green().bold()),
                    delta_str(orig_size, enc_size, 1),
                );
                if let Some(out) = output {
                    println!(
                        "    -> {}",
                        out.display()
                            .if_supports_color(Stream::Stdout, |t| t.cyan())
                    );
                }
                if let Some(s) = score {
                    println!("    SSIMULACRA 2: {}", score_str(s));
                }
            }
            ConvEvent::Error { path, error } if style == Output::Json => print_json(json!({
                "event": "error",
                "source": path.to_string_lossy(),
                "error": error,
            })),
            ConvEvent::Error { path, error } => {
                eprintln!("  {} {}: {error}", cross(), path.display());
            }
            ConvEvent::Cancelled { .. } => {}
            ConvEvent::Finished { elapsed, .. } => {
                if style == Output::Json {
                    print_json(json!({
                        "event": "finished",
                        "files": total_files,
                        "converted": success,
                        "original_size": total_orig,
                        "encoded_size": total_enc,
                        "seconds": elapsed.as_secs_f64(),
                    }));
                } else if style == Output::Text && total_files > 1 && total_orig > 0 {
                    println!(
                        "\nDone: {success}/{total_files} files in {elapsed:.2?}\n\
                             Original: {}  ->  Encoded: {}  ({}, ~{:.1}x smaller)",
                        size_str(total_orig, Style::new().blue().bold()),
                        size_str(total_enc, Style::new().green().bold()),
                        delta_str(total_orig, total_enc, 2),
                        total_orig as f64 / total_enc.max(1) as f64,
                    );
                }
            }
        }
    }

    (success, total_orig, total_enc)
}

// Colours only where the stream is a terminal that takes them, and not
// under NO_COLOR (FORCE_COLOR turns them back on).

/// A size for stdout, in `style`.
fn size_str(bytes: u64, style: Style) -> String {
    ByteSize::b(bytes)
        .if_supports_color(Stream::Stdout, |t| t.style(style))
        .to_string()
}

/// The mark before an error, for stderr.
fn cross() -> String {
    "x".if_supports_color(Stream::Stderr, |t| t.red())
        .to_string()
}

/// The same mark for stdout.
fn cross_out() -> String {
    "x".if_supports_color(Stream::Stdout, |t| t.red())
        .to_string()
}

/// Score coloured by the usual SSIMULACRA 2 bands.
fn score_str(s: f64) -> String {
    let style = match s {
        s if s >= 85.0 => Style::new().green(),
        s if s >= 70.0 => Style::new().yellow(),
        _ => Style::new().red(),
    };
    format!("{s:.2}")
        .if_supports_color(Stream::Stdout, |t| t.style(style))
        .to_string()
}

/// Size change as a coloured percentage: green if smaller, red if larger.
fn delta_str(orig: u64, enc: u64, decimals: usize) -> String {
    let delta = (enc as f64 / orig.max(1) as f64) * 100. - 100.;
    let style = if delta < 0. {
        Style::new().green()
    } else {
        Style::new().red()
    };
    format!("{delta:+.decimals$}%")
        .if_supports_color(Stream::Stdout, |t| t.style(style))
        .to_string()
}

#[cfg(all(test, feature = "viewer"))]
mod tests {
    use super::*;
    use crate::viewer::Request;

    #[test]
    fn the_window_follows_the_queue() {
        // The sources must exist to be compared with.
        let path = |name: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
        let (a, b, c) = (path("Cargo.toml"), path("Cargo.lock"), path("LICENSE"));
        let begin = |path: &PathBuf| ConvEvent::Begin {
            path: path.clone(),
            progress: Default::default(),
            preview: Some(Default::default()),
        };
        let done = |path: &PathBuf| ConvEvent::Done {
            path: path.clone(),
            output: Some(path.with_extension("avif")),
            orig_size: 1,
            enc_size: 1,
            elapsed: Duration::ZERO,
            score: None,
        };
        let mut following = Following::default();
        let mut next = |event| match following.next(&event) {
            Some(Request::Live { original, .. }) => Some(("live", original)),
            Some(Request::Files { original, .. }) => Some(("files", original)),
            None => None,
        };
        assert_eq!(next(begin(&a)), Some(("live", a.clone())));
        assert_eq!(next(begin(&b)), None);
        assert_eq!(next(begin(&c)), None);
        // One in the background ends: nothing changes.
        assert_eq!(next(done(&b)), None);
        assert_eq!(next(done(&a)), Some(("live", c.clone())));
        assert_eq!(next(done(&c)), Some(("files", c.clone())));
        // A file that starts later takes over from a finished one.
        assert_eq!(next(begin(&b)), Some(("live", b.clone())));
        let error = "x".to_owned();
        assert_eq!(next(ConvEvent::Error { path: b, error }), None);
    }
}
