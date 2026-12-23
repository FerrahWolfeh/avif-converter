use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use color_eyre::eyre::{bail, eyre, Result};

use crate::cli::ThreadNice;
use crate::core::preview::LivePreview;
use crate::encoders::avif::encode::{EncodeProgress, Encoder, GridMode};
use crate::image_file::ImageFile;
use crate::name_fun::Name;
use crate::utils::sys_threads;

/// Events emitted by the encoding pipeline. Every per-file event carries the
/// source path, which is the file's identity (file names are not unique).
#[derive(Debug, Clone)]
pub enum ConvEvent {
    /// A worker picked up this file. `progress` fills in as it encodes, and
    /// `preview` too when [`EncodeOpts::preview`] is on.
    Begin {
        path: PathBuf,
        progress: Arc<EncodeProgress>,
        preview: Option<Arc<LivePreview>>,
    },
    /// The file was encoded (and saved, unless in benchmark mode).
    Done {
        path: PathBuf,
        /// Where the AVIF was written; `None` in benchmark mode.
        output: Option<PathBuf>,
        orig_size: u64,
        enc_size: u64,
        /// Load + encode time; excludes scoring and saving.
        elapsed: Duration,
        /// SSIMULACRA 2 against the source, if requested.
        score: Option<f64>,
    },
    Error {
        path: PathBuf,
        error: String,
    },
    /// The encode was cancelled early.
    Cancelled {
        path: PathBuf,
    },
    /// All workers stopped. `cancelled` is true if the run was stopped early.
    Finished {
        elapsed: Duration,
        cancelled: bool,
    },
}

/// All tunable parameters for a single encode run.
#[derive(Debug, Clone)]
pub struct EncodeOpts {
    pub quality: u8,
    pub speed: u8,
    pub bit_depth: u8,
    pub grid: GridMode,
    /// 0 = all available cores.
    pub threads: usize,
    pub name_type: Name,
    /// Delete each source once its AVIF is saved.
    pub replace: bool,
    /// Write over an existing file with the output's name.
    pub overwrite: bool,
    pub remove_alpha: bool,
    pub benchmark: bool,
    pub output_file: Option<PathBuf>,
    pub priority: ThreadNice,
    /// When set, no new file is started. Files already encoding finish.
    pub cancel: Arc<AtomicBool>,
    /// Decode the result and compute its SSIMULACRA 2 score.
    pub score: bool,
    /// Draw each image as it encodes, for the TUI.
    pub preview: bool,
}

impl EncodeOpts {
    /// Options from the encoding flags: saves files, no metrics.
    pub fn from_args(globals: &crate::cli::EncodeArgs) -> Self {
        EncodeOpts {
            quality: globals.quality,
            speed: globals.speed,
            bit_depth: globals.bit_depth,
            grid: globals.grid,
            threads: globals.threads,
            name_type: globals.name_type,
            replace: globals.replace,
            overwrite: globals.overwrite,
            remove_alpha: globals.remove_alpha,
            benchmark: false,
            output_file: None,
            priority: globals.priority,
            cancel: Arc::new(AtomicBool::new(false)),
            score: false,
            preview: false,
        }
    }

    /// Rejects option combinations that would lose data, such as several
    /// inputs all written to the same output file.
    pub fn validate(&self, file_count: usize) -> Result<()> {
        if let Some(out) = &self.output_file {
            if file_count > 1 && !out.is_dir() {
                bail!(
                    "--output-file {} is not a directory, but there are {file_count} inputs",
                    out.display()
                );
            }
        }
        Ok(())
    }
}

/// Encode `files`, streaming [`ConvEvent`]s over `tx`. Blocks until done.
///
/// Files are processed by `min(cores, files)` workers; each encode gets an
/// equal share of the cores for rav1e's own tile threads.
pub fn run_pipeline(files: Vec<PathBuf>, opts: EncodeOpts, tx: Sender<ConvEvent>) {
    let start = Instant::now();
    let cores = sys_threads(opts.threads);
    let workers = cores.min(files.len()).max(1);
    let threads_per_file = (cores / workers).max(1);
    let next = AtomicUsize::new(0);
    let outputs = super::plan::outputs(&files, &opts);

    std::thread::scope(|s| {
        for i in 0..workers {
            let (files, outputs, opts, tx, next) = (&files, &outputs, &opts, tx.clone(), &next);
            std::thread::Builder::new()
                .name(format!("encoder-{i}"))
                .spawn_scoped(s, move || {
                    opts.priority.apply_to_current_thread();
                    loop {
                        if opts.cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = files.get(i) else {
                            break;
                        };
                        if let Err(error) = &outputs[i] {
                            let _ = tx.send(ConvEvent::Error {
                                path: path.clone(),
                                error: error.clone(),
                            });
                            continue;
                        }
                        let progress = Arc::new(EncodeProgress::default());
                        let preview = opts.preview.then(Arc::<LivePreview>::default);
                        let _ = tx.send(ConvEvent::Begin {
                            path: path.clone(),
                            progress: Arc::clone(&progress),
                            preview: preview.clone(),
                        });
                        let event = catch_unwind(AssertUnwindSafe(|| {
                            encode_one(path, opts, threads_per_file, Arc::clone(&progress), preview)
                        }))
                        .unwrap_or_else(|panic| {
                            Err(eyre!("encoder panicked: {}", panic_msg(&panic)))
                        })
                        .unwrap_or_else(|e| {
                            if opts.cancel.load(Ordering::Relaxed) || progress.is_cancelled() {
                                ConvEvent::Cancelled { path: path.clone() }
                            } else {
                                ConvEvent::Error {
                                    path: path.clone(),
                                    error: e.to_string(),
                                }
                            }
                        });
                        let _ = tx.send(event);
                    }
                })
                .expect("failed to spawn encoder thread");
        }
    });

    let _ = tx.send(ConvEvent::Finished {
        elapsed: start.elapsed(),
        cancelled: opts.cancel.load(Ordering::Relaxed),
    });
}

fn encode_one(
    path: &Path,
    opts: &EncodeOpts,
    threads: usize,
    progress: Arc<EncodeProgress>,
    preview: Option<Arc<LivePreview>>,
) -> Result<ConvEvent> {
    let started = Instant::now();
    let mut image = ImageFile::new_from_path(path)?;
    let orig_size = image.metadata.size;

    let encoder = Encoder::new()
        .with_num_threads(threads)
        .with_quality(opts.quality.into())
        .with_alpha_quality(opts.quality.into())
        .with_speed(opts.speed)
        .with_bit_depth(opts.bit_depth)
        .with_grid(opts.grid)
        .with_progress(Arc::clone(&progress));
    let encoder = match preview {
        Some(preview) => encoder.with_preview(preview),
        None => encoder,
    };
    let enc_size = image.convert_to_avif_stored(encoder, opts.remove_alpha)?;
    let elapsed = started.elapsed();

    let score = if opts.score {
        progress.set_scoring();
        Some(crate::metric::ssimulacra2(
            &image.bitmap,
            &image.get_avif_bitmap()?,
        )?)
    } else {
        None
    };

    let output = if opts.benchmark {
        None
    } else {
        progress.set_saving();
        Some(image.save_avif(
            opts.output_file.clone(),
            opts.name_type,
            opts.replace,
            opts.overwrite,
        )?)
    };

    Ok(ConvEvent::Done {
        path: path.to_path_buf(),
        output,
        orig_size,
        enc_size,
        elapsed,
        score,
    })
}

fn panic_msg(panic: &Box<dyn std::any::Any + Send>) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("unknown panic")
}
