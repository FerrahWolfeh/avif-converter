use std::path::PathBuf;
use std::sync::mpsc;

use bytesize::ByteSize;
use clap::Args;
use color_eyre::Result;
use owo_colors::{OwoColorize, Stream, Style};

use crate::cli::EncodeArgs;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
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
    /// result with the original. One file only; skips the TUI.
    #[cfg(feature = "viewer")]
    #[clap(long, default_value_t = false)]
    pub view: bool,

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
        if files.is_empty() {
            println!("No image files found.");
            return Ok(());
        }

        let opts = self.encode_opts();
        opts.validate(files.len())?;
        #[cfg(feature = "viewer")]
        if self.view && files.len() != 1 {
            color_eyre::eyre::bail!("--view takes one file, not {}", files.len());
        }

        let total_files = files.len();
        if !self.quiet {
            println!("Converting {total_files} file(s)...");
        }

        #[cfg(feature = "viewer")]
        if self.view {
            return self.run_with_window(files, opts);
        }

        let (tx, rx) = mpsc::channel::<ConvEvent>();
        std::thread::spawn(move || run_pipeline(files, opts, tx));
        let (success, total_orig, total_enc) = report(rx, self.quiet, total_files, |_| {});
        self.finish(success, total_files, total_orig, total_enc)
    }
}

impl Convert {
    /// Encodes one file with the viewer open: live while it encodes, the
    /// comparison once the AVIF is saved. The window runs on this thread;
    /// the terminal report goes on as usual.
    #[cfg(feature = "viewer")]
    fn run_with_window(&self, files: Vec<PathBuf>, mut opts: EncodeOpts) -> Result<()> {
        use crate::viewer::{self, Request};

        opts.preview = true;
        let (tx, rx) = mpsc::channel::<ConvEvent>();
        std::thread::spawn(move || run_pipeline(files, opts, tx));

        let (first_tx, first_rx) = mpsc::channel();
        let (next_tx, next_rx) = mpsc::channel();
        let quiet = self.quiet;
        let (success, total_orig, total_enc) = std::thread::scope(|s| {
            // The senders move in, so they close when the report ends.
            let reporter = s.spawn(move || {
                report(rx, quiet, 1, |event| match event {
                    ConvEvent::Begin {
                        path,
                        preview: Some(preview),
                        ..
                    } => {
                        let _ = first_tx.send(Request::Live {
                            original: path.clone(),
                            preview: preview.clone(),
                        });
                    }
                    // The window moves on to the file, unless the source
                    // was removed (--replace): the live picture is the same.
                    ConvEvent::Done {
                        path,
                        output: Some(output),
                        ..
                    } if path.is_file() => {
                        let _ = next_tx.send(Request::Files {
                            original: path.clone(),
                            encoded: output.clone(),
                        });
                    }
                    _ => {}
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
        self.finish(success, 1, total_orig, total_enc)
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

/// Prints each event as it comes; `on_event` sees it first. Returns the
/// files done and their total sizes before and after.
fn report(
    rx: mpsc::Receiver<ConvEvent>,
    quiet: bool,
    total_files: usize,
    mut on_event: impl FnMut(&ConvEvent),
) -> (usize, u64, u64) {
    let mut success = 0usize;
    let mut total_orig = 0u64;
    let mut total_enc = 0u64;

    for event in rx {
        on_event(&event);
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
                if quiet {
                    continue;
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
            ConvEvent::Error { path, error } => {
                eprintln!("  {} {}: {error}", cross(), path.display());
            }
            ConvEvent::Cancelled { .. } => {}
            ConvEvent::Finished { elapsed, .. } => {
                if !quiet && total_files > 1 && total_orig > 0 {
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
