use std::path::PathBuf;
use std::sync::mpsc;

use bytesize::ByteSize;
use clap::Args;
use color_eyre::Result;
use owo_colors::OwoColorize;

use crate::cli::Args as Globals;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
use crate::utils::parse_files;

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

    /// Output file (single input) or directory (any number of inputs).
    #[clap(short, long, conflicts_with = "name_type", value_name = "OUTPUT")]
    pub output_file: Option<PathBuf>,

    /// Send a desktop notification when all jobs finish.
    #[clap(short = 'N', long, default_value_t = false)]
    pub notify: bool,

    /// Compute SSIM and PSNR for the encoded image.
    #[cfg(feature = "ssim")]
    #[clap(long, default_value_t = false)]
    pub ssim: bool,

    /// Window size for SSIM calculation.
    #[cfg(feature = "ssim")]
    #[clap(long, default_value_t = 8, requires = "ssim")]
    pub window_size: u8,
}

impl Avif {
    /// Pipeline options from the command line.
    pub fn encode_opts(&self, globals: &Globals) -> EncodeOpts {
        EncodeOpts {
            benchmark: self.benchmark,
            output_file: self.output_file.clone(),
            #[cfg(feature = "ssim")]
            ssim: self.ssim,
            #[cfg(feature = "ssim")]
            window_size: self.window_size,
            ..EncodeOpts::from_globals(globals)
        }
    }
}

impl super::RunCmd for Avif {
    fn run(self, globals: &Globals) -> Result<()> {
        let files: Vec<PathBuf> = parse_files(&self.path, self.depth)
            .into_iter()
            .map(|f| f.metadata.path.clone())
            .collect();
        if files.is_empty() {
            println!("No image files found.");
            return Ok(());
        }

        let opts = self.encode_opts(globals);
        opts.validate(files.len())?;

        let total_files = files.len();
        if !globals.quiet {
            println!("Converting {total_files} file(s)...");
        }

        let (tx, rx) = mpsc::channel::<ConvEvent>();
        std::thread::spawn(move || run_pipeline(files, opts, tx));

        let mut success = 0usize;
        let mut total_orig = 0u64;
        let mut total_enc = 0u64;

        for event in rx {
            match event {
                ConvEvent::Begin { .. } => {}
                ConvEvent::Done {
                    path,
                    output,
                    orig_size,
                    enc_size,
                    elapsed,
                    ssim,
                    psnr,
                } => {
                    success += 1;
                    total_orig += orig_size;
                    total_enc += enc_size;
                    if globals.quiet {
                        continue;
                    }

                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    println!(
                        "  {name}  {} -> {}  ({})  {elapsed:.2?}",
                        ByteSize::b(orig_size).blue().bold(),
                        ByteSize::b(enc_size).green().bold(),
                        delta_str(orig_size, enc_size, 1),
                    );
                    if let Some(out) = output {
                        println!("    -> {}", out.display().cyan());
                    }
                    if let (Some(s), Some(p)) = (ssim, psnr) {
                        let psnr_str = format!("{p:.2} dB");
                        let psnr_str = if p < 35.0 {
                            psnr_str.red().to_string()
                        } else {
                            psnr_str.green().to_string()
                        };
                        println!("    SSIM: {s:.4}  PSNR: {psnr_str}");
                    }
                }
                ConvEvent::Error { path, error } => {
                    eprintln!("  {} {}: {error}", "x".red(), path.display());
                }
                ConvEvent::Finished { elapsed, .. } => {
                    if !globals.quiet && total_files > 1 && total_orig > 0 {
                        println!(
                            "\nDone: {success}/{total_files} files in {elapsed:.2?}\n\
                             Original: {}  ->  Encoded: {}  ({}, ~{:.1}x smaller)",
                            ByteSize::b(total_orig).blue().bold(),
                            ByteSize::b(total_enc).green().bold(),
                            delta_str(total_orig, total_enc, 2),
                            total_orig as f64 / total_enc.max(1) as f64,
                        );
                    }
                }
            }
        }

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

        Ok(())
    }
}

/// Size change as a coloured percentage: green if smaller, red if larger.
fn delta_str(orig: u64, enc: u64, decimals: usize) -> String {
    let delta = (enc as f64 / orig.max(1) as f64) * 100. - 100.;
    let s = format!("{delta:+.decimals$}%");
    if delta < 0. {
        s.green().to_string()
    } else {
        s.red().to_string()
    }
}
