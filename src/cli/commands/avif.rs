use std::path::PathBuf;
use std::sync::mpsc;

use bytesize::ByteSize;
use clap::Args;
use color_eyre::eyre::bail;
use color_eyre::Result;
use log::debug;
use owo_colors::OwoColorize;

use crate::cli::Args as Globals;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};

#[derive(Args, Debug, Clone)]
#[clap(author, about, long_about = None)]
pub struct Avif {
    /// File or directory containing images to convert.
    #[clap(value_name = "PATH", required = true)]
    pub path: Vec<PathBuf>,

    /// How deep to search for images in directories.
    #[clap(long, value_name = "LEVEL")]
    pub depth: Option<usize>,

    /// Benchmark mode: encode but do not write output files.
    #[clap(long, default_value_t = false, conflicts_with = "output_file")]
    pub benchmark: bool,

    /// Write the converted file to a specific path (single-file mode only).
    #[clap(short, long, conflicts_with = "name_type", value_name = "OUTPUT")]
    pub output_file: Option<PathBuf>,

    /// Send a desktop notification when all jobs finish.
    #[clap(short = 'N', long, default_value_t = false)]
    pub notify: bool,

    /// Compute SSIM and PSNR for the encoded image.
    #[cfg(feature = "ssim")]
    #[clap(long, default_value_t = false)]
    pub ssim: bool,

    /// Save the SSIM difference heatmap next to the encoded file.
    #[cfg(feature = "ssim")]
    #[clap(long, default_value_t = false, requires = "ssim")]
    pub ssim_save: bool,

    /// Window size for SSIM calculation.
    #[cfg(feature = "ssim")]
    #[clap(long, default_value_t = 8, requires = "ssim")]
    pub window_size: u8,
}

impl super::RunCmd for Avif {
    fn run(self, globals: &Globals) -> Result<()> {
        if self.path.len() > 1 && self.output_file.is_some() {
            bail!("Cannot use --output-file with multiple inputs");
        }

        let opts = EncodeOpts {
            quality: globals.quality,
            speed: globals.speed,
            bit_depth: globals.bit_depth,
            threads: globals.threads,
            name_type: globals.name_type,
            keep: globals.keep,
            remove_alpha: globals.remove_alpha,
            benchmark: self.benchmark,
            output_file: self.output_file.clone(),
            depth: self.depth,
            priority: globals.priority,
            quiet: globals.quiet,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(feature = "ssim")]
            ssim: self.ssim,
            #[cfg(feature = "ssim")]
            ssim_save: self.ssim_save,
            #[cfg(feature = "ssim")]
            window_size: self.window_size,
        };

        let (tx, rx) = mpsc::channel::<ConvEvent>();
        let paths = self.path.clone();
        std::thread::spawn(move || {
            if let Err(e) = run_pipeline(&paths, opts, tx) {
                debug!("Pipeline error: {e}");
            }
        });

        let mut total_files = 0usize;
        let mut success = 0usize;
        let mut total_orig = 0u64;
        let mut total_enc = 0u64;

        for event in rx {
            match event {
                ConvEvent::FileList { files } => {
                    total_files = files.len();
                    if total_files == 0 {
                        println!("No image files found.");
                        return Ok(());
                    }
                    if !globals.quiet {
                        println!("Converting {} file(s)...", total_files);
                    }
                }
                // CLI path: Started and FileBegin are informational only
                ConvEvent::Started { .. } => {}
                ConvEvent::FileBegin { .. } => {}
                ConvEvent::FileDone {
                    name,
                    output_name,
                    output_path: _,
                    orig_size,
                    enc_size,
                    elapsed,
                    ssim,
                    psnr,
                } => {
                    success += 1;
                    total_orig += orig_size;
                    total_enc += enc_size;

                    if !globals.quiet {
                        let delta_pct = (enc_size as f64 / orig_size as f64) * 100. - 100.;
                        let pct_str = if delta_pct < 0. {
                            format!("{delta_pct:.1}%").green().to_string()
                        } else {
                            format!("+{delta_pct:.1}%").red().to_string()
                        };

                        println!(
                            "  {name}  {} -> {}  ({pct_str})  {elapsed:.2?}",
                            ByteSize::b(orig_size).blue().bold(),
                            ByteSize::b(enc_size).green().bold(),
                        );
                        if !output_name.is_empty() {
                            println!("    -> {}", output_name.cyan());
                        }

                        #[cfg(feature = "ssim")]
                        if let (Some(s), Some(p)) = (ssim, psnr) {
                            let psnr_str = if p < 35.0 {
                                format!("{p:.2} dB").red().to_string()
                            } else {
                                format!("{p:.2} dB").green().to_string()
                            };
                            println!("    SSIM: {s:.4}  PSNR: {psnr_str}");
                        }
                    }
                }
                ConvEvent::FileError { name, error } => {
                    eprintln!("  {} {}: {}", "x".red(), name, error);
                }
                ConvEvent::Complete {
                    total_orig: t_orig,
                    total_enc: t_enc,
                    elapsed,
                    ..
                } => {
                    if !globals.quiet && total_files > 1 {
                        let delta = (t_enc as f64 / t_orig as f64) * 100. - 100.;
                        let ratio = 1. / (t_enc as f64 / t_orig.max(1) as f64);
                        let delta_str = if delta < 0. {
                            format!("{delta:.2}%").green().to_string()
                        } else {
                            format!("+{delta:.2}%").red().to_string()
                        };
                        println!(
                            "\nDone: {}/{} files in {elapsed:.2?}\n\
                             Original: {}  ->  Encoded: {}  ({delta_str}, ~{ratio:.1}x smaller)",
                            success,
                            total_files,
                            ByteSize::b(t_orig).blue().bold(),
                            ByteSize::b(t_enc).green().bold(),
                        );
                    }
                }
            }
        }

        if self.notify {
            let con = crate::console::ConsoleMsg::new(globals.quiet, true);
            con.notify_text(&format!(
                "Converted {success}/{total_files}\n{} -> {}",
                ByteSize::b(total_orig),
                ByteSize::b(total_enc),
            ))?;
        }

        Ok(())
    }
}
