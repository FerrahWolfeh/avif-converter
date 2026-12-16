use self::commands::Commands;
use crate::encoders::avif::encode::GridMode;
use crate::name_fun::Name;
use clap::{Parser, ValueEnum};
use color_eyre::eyre::Result;
use log::{debug, error};
use thread_priority::{set_current_thread_priority, ThreadPriority, ThreadPriorityValue};

pub mod commands;

fn bit_values(s: &str) -> Result<u8, String> {
    const DEPTHS: [u8; 3] = [8, 10, 12];
    let depth: u8 = s
        .parse()
        .map_err(|_| format!("`{s}` isn't a valid number"))?;

    if DEPTHS.contains(&depth) {
        Ok(depth)
    } else {
        Err("bit depth must be either 8, 10 or 12".to_string())
    }
}

#[derive(Debug, Clone, Parser)]
#[command(
    name = "avif-converter",
    about = "AVIF Toolkit — convert, inspect and watch images",
    version
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Commands,

    #[clap(
        short,
        long,
        default_value_t = 70,
        value_name = "QUALITY",
        global = true
    )]
    pub quality: u8,

    #[clap(short, long, default_value_t = 4, value_name = "SPEED", global = true)]
    pub speed: u8,

    #[clap(short, long, value_enum, default_value_t = Name::MD5, global = true)]
    pub name_type: Name,

    /// Encoded image bit depth (8, 10, or 12).
    #[clap(
        short = 'd',
        long,
        default_value_t = 10,
        value_parser(bit_values),
        global = true
    )]
    pub bit_depth: u8,

    /// Split big images into a grid of tiles, which decoders with a size
    /// limit (Android's, for one) can open: auto (only when needed), off, or
    /// the largest tile side in pixels (a multiple of 64, e.g. 2048).
    #[clap(long, default_value = "auto", value_name = "GRID", global = true)]
    pub grid: GridMode,

    /// Number of threads. 0 = auto-detect CPU count.
    #[clap(
        short,
        long,
        default_value_t = 0,
        value_name = "THREADS",
        global = true
    )]
    pub threads: usize,

    /// Suppress console output.
    #[clap(long, default_value_t = false, global = true)]
    pub quiet: bool,

    /// Keep original file after conversion.
    #[clap(short, long, default_value_t = false, global = true)]
    pub keep: bool,

    #[clap(long, default_value_t = false, global = true)]
    pub remove_alpha: bool,

    /// Encoder thread priority.
    #[clap(short, long, value_enum, default_value_t = ThreadNice::Default, global = true)]
    pub priority: ThreadNice,

    /// Force CLI output, skip the TUI even in an interactive terminal.
    #[clap(long, default_value_t = false, global = true)]
    pub no_tui: bool,
}

/// Encoder thread priority. Values are `thread_priority` crossplatform
/// levels: 99 maps to nice -20, 0 to nice 19.
#[derive(Debug, Copy, Clone, ValueEnum, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum ThreadNice {
    /// Highest priority (nice -20). Needs CAP_SYS_NICE or root on Linux.
    Max = 99,
    /// Lowest priority (nice 19): encode in the background.
    Min = 0,
    /// Leave the priority inherited from the shell.
    Default = 55,
}

impl Args {
    pub fn init() -> Self {
        Self::parse()
    }

    /// Sets the calling thread's scheduler priority — called per worker thread.
    pub fn set_encoder_priority_internal(thread_level: ThreadNice) {
        if thread_level == ThreadNice::Default {
            return;
        }
        let thread_response = ThreadPriorityValue::try_from(thread_level as u8).unwrap();
        if set_current_thread_priority(ThreadPriority::Crossplatform(thread_response)).is_ok() {
            debug!("Thread priority set to {thread_response:?}");
        } else {
            error!("Failed to set thread priority {thread_level:?} (raising it needs privileges). Leaving as default")
        }
    }
}
