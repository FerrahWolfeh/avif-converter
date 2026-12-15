use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use color_eyre::eyre::Result;
use threadpool::ThreadPool;

use crate::name_fun::Name;
use crate::utils::{calculate_tread_count, parse_files, sys_threads};

#[cfg(feature = "ssim")]
use crate::ssim::{calculate_psnr, calculate_ssim_and_diff};

/// Events emitted by the encoding pipeline to any consumer (TUI or CLI printer).
#[derive(Debug, Clone)]
pub enum ConvEvent {
    /// Emitted once right after file discovery — before any encoding begins.
    /// Consumers should use this to pre-populate a file list (all as Queued).
    FileList { files: Vec<(String, u64)> },
    /// Emitted once before any work starts, carrying the total file count.
    Started { total: usize },
    /// Emitted on the worker thread the moment a file begins encoding.
    FileBegin { name: String },
    /// Emitted when a single file finishes encoding successfully.
    FileDone {
        name: String,
        /// The filename (basename) of the created AVIF.
        output_name: String,
        /// Full path to the created AVIF (empty PathBuf in benchmark mode).
        output_path: std::path::PathBuf,
        orig_size: u64,
        enc_size: u64,
        elapsed: Duration,
        ssim: Option<f64>,
        psnr: Option<f64>,
    },
    /// Emitted when a single file fails.
    FileError { name: String, error: String },
    /// Emitted once when all threads have finished.
    Complete {
        #[allow(dead_code)]
        successful: usize,
        total_orig: u64,
        total_enc: u64,
        elapsed: Duration,
    },
}

/// All tunable parameters for a single encode run.
#[derive(Debug, Clone)]
pub struct EncodeOpts {
    pub quality: u8,
    pub speed: u8,
    pub bit_depth: u8,
    pub threads: usize,
    pub name_type: Name,
    pub keep: bool,
    pub remove_alpha: bool,
    pub benchmark: bool,
    pub output_file: Option<PathBuf>,
    pub depth: Option<usize>,
    pub priority: crate::cli::ThreadNice,
    pub quiet: bool,
    /// Cancellation flag: set to true to stop submitting new files.
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "ssim")]
    pub ssim: bool,
    #[cfg(feature = "ssim")]
    #[allow(dead_code)]
    pub ssim_save: bool,
    #[cfg(feature = "ssim")]
    pub window_size: u8,
}

/// Run an encode pipeline over a set of paths, streaming [`ConvEvent`]s over `tx`.
///
/// This blocks until all worker threads finish; events are delivered asynchronously
/// as files complete rather than all at the end.
pub fn run_pipeline(paths: &[PathBuf], opts: EncodeOpts, tx: Sender<ConvEvent>) -> Result<()> {
    let mut files = parse_files(paths, opts.depth);

    if files.is_empty() {
        let _ = tx.send(ConvEvent::Started { total: 0 });
        let _ = tx.send(ConvEvent::Complete {
            successful: 0,
            total_orig: 0,
            total_enc: 0,
            elapsed: Duration::ZERO,
        });
        return Ok(());
    }

    files.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    let total = files.len();

    // Emit the full file list so consumers can pre-populate their UI.
    let _ = tx.send(ConvEvent::FileList {
        files: files
            .iter()
            .map(|f| (f.metadata.filename.clone(), f.metadata.size))
            .collect(),
    });

    let _ = tx.send(ConvEvent::Started { total });

    let job_num = calculate_tread_count(opts.threads, total);
    let pool = ThreadPool::with_name("Encoder Thread".to_string(), job_num.spawn_threads);
    let start = Instant::now();

    for item in files {
        let tx = tx.clone();
        let opts = opts.clone();
        let file_threads = if total == 1 {
            sys_threads(opts.threads)
        } else {
            job_num.task_threads
        };

        // Stop submitting new files if cancellation was requested.
        if opts.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }

        pool.execute(move || {
            crate::cli::Args::set_encoder_priority_internal(opts.priority);
            let orig_size = item.metadata.size;
            let name = item.metadata.filename.clone();
            let enc_start = Instant::now();
            let mut item = item;

            // Signal to the UI that this file has moved from Queued → Encoding.
            let _ = tx.send(ConvEvent::FileBegin { name: name.clone() });

            let result = item.convert_to_avif_stored(
                opts.quality,
                opts.speed,
                file_threads,
                opts.bit_depth,
                opts.remove_alpha,
                None,
            );

            match result {
                Err(e) => {
                    let _ = tx.send(ConvEvent::FileError {
                        name,
                        error: e.to_string(),
                    });
                }
                Ok(enc_size) => {
                    #[cfg(feature = "ssim")]
                    let (ssim_val, psnr_val) = if opts.ssim {
                        let original = &item.bitmap.clone();
                        let encoded_bmp = item.get_avif_bitmap();
                        let (s, _diff) = calculate_ssim_and_diff(
                            original,
                            &encoded_bmp,
                            opts.quiet,
                            opts.window_size,
                        );
                        let p = calculate_psnr(original, &encoded_bmp);
                        (Some(s), Some(p))
                    } else {
                        (None, None)
                    };

                    #[cfg(not(feature = "ssim"))]
                    let (ssim_val, psnr_val): (Option<f64>, Option<f64>) = (None, None);

                    if !opts.benchmark {
                        match item.save_avif(opts.output_file.clone(), opts.name_type, opts.keep) {
                            Err(e) => {
                                let _ = tx.send(ConvEvent::FileError {
                                    name,
                                    error: e.to_string(),
                                });
                            }
                            Ok(out_path) => {
                                let output_name = out_path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                let _ = tx.send(ConvEvent::FileDone {
                                    name,
                                    output_name,
                                    output_path: out_path,
                                    orig_size,
                                    enc_size,
                                    elapsed: enc_start.elapsed(),
                                    ssim: ssim_val,
                                    psnr: psnr_val,
                                });
                            }
                        }
                    } else {
                        let _ = tx.send(ConvEvent::FileDone {
                            name,
                            output_name: String::new(),
                            output_path: std::path::PathBuf::new(),
                            orig_size,
                            enc_size,
                            elapsed: enc_start.elapsed(),
                            ssim: ssim_val,
                            psnr: psnr_val,
                        });
                    }
                }
            }
        });
    }

    pool.join();

    let _ = tx.send(ConvEvent::Complete {
        successful: 0,
        total_orig: 0,
        total_enc: 0,
        elapsed: start.elapsed(),
    });

    Ok(())
}
