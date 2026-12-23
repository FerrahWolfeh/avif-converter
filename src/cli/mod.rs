use self::commands::Commands;
use self::convert::Convert;
use crate::encoders::avif::encode::GridMode;
use crate::name_fun::Name;
use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum};
use log::{debug, error};
use thread_priority::{set_current_thread_priority, ThreadPriority, ThreadPriorityValue};

pub mod commands;
pub mod convert;
mod presets;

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

/// Without a command, converts the images given; `watch` and `compare` do
/// the rest. A file named like a command needs a path: `./watch`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "avif-converter",
    about = "AVIF Toolkit — convert, inspect and watch images",
    version,
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Commands>,

    #[command(flatten)]
    pub convert: Convert,
}

impl Args {
    /// The command line, with any `--preset` filled in. Exits on errors.
    pub fn init() -> Self {
        let matches = Self::command().get_matches();
        let mut args = Self::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
        let result = match &mut args.command {
            None => presets::apply(&mut args.convert.encode, &matches),
            Some(Commands::Watch(watch)) => {
                let matches = matches.subcommand_matches("watch").unwrap_or(&matches);
                presets::apply(&mut watch.encode, matches)
            }
            Some(_) => Ok(()),
        };
        if let Err(e) = result {
            Self::command().error(ErrorKind::ValueValidation, e).exit();
        }
        args
    }
}

/// How each image is encoded and saved. Shared by converting and `watch`.
#[derive(Debug, Clone, clap::Args)]
#[command(next_help_heading = "Encoding")]
pub struct EncodeArgs {
    /// Take options from `[presets.NAME]` in ~/.config/avif-converter/config.toml.
    /// Options given here win over it.
    #[clap(long, value_name = "NAME")]
    pub preset: Option<String>,

    /// Image quality, 1–100. Higher is better and bigger.
    #[clap(
        short,
        long,
        default_value_t = 70,
        value_name = "1-100",
        value_parser = clap::value_parser!(u8).range(1..=100)
    )]
    pub quality: u8,

    /// Encoder speed, 1–10. Lower is slower and makes smaller files.
    #[clap(
        short,
        long,
        default_value_t = 4,
        value_name = "1-10",
        value_parser = clap::value_parser!(u8).range(1..=10)
    )]
    pub speed: u8,

    /// Encoded image bit depth (8, 10, or 12).
    #[clap(short = 'd', long, default_value_t = 10, value_parser(bit_values))]
    pub bit_depth: u8,

    /// Split big images into a grid of tiles, which decoders with a size
    /// limit (Android's, for one) can open: auto (only when needed), off, or
    /// the largest tile side in pixels (a multiple of 64, e.g. 2048).
    #[clap(long, default_value = "auto", value_name = "GRID")]
    pub grid: GridMode,

    /// How the output file is named.
    #[clap(short, long, value_enum, default_value_t = Name::Same)]
    pub name_type: Name,

    /// Delete each original once its AVIF is saved. Off by default: the
    /// originals stay.
    #[clap(long)]
    pub replace: bool,

    /// Write over an existing file with the output's name. Without it, the
    /// file is skipped with an error (unless it holds the same AVIF).
    #[clap(long)]
    pub overwrite: bool,

    /// Drop the alpha channel, making transparent images opaque.
    #[clap(long)]
    pub remove_alpha: bool,

    /// Number of threads. 0 = all CPU cores.
    #[clap(short, long, default_value_t = 0, value_name = "THREADS")]
    pub threads: usize,

    /// Encoder thread priority.
    #[clap(short, long, value_enum, default_value_t = ThreadNice::Default)]
    pub priority: ThreadNice,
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

impl ThreadNice {
    /// Sets the calling thread's scheduler priority — called per worker thread.
    pub fn apply_to_current_thread(self) {
        if self == ThreadNice::Default {
            return;
        }
        let value = ThreadPriorityValue::try_from(self as u8).unwrap();
        if set_current_thread_priority(ThreadPriority::Crossplatform(value)).is_ok() {
            debug!("Thread priority set to {value:?}");
        } else {
            error!("Failed to set thread priority {self:?} (raising it needs privileges). Leaving as default")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("avif-converter").chain(args.iter().copied()))
    }

    #[test]
    fn paths_without_a_command_convert() {
        let args = parse(&["-q", "80", "a.png", "dir"]).unwrap();
        assert!(args.command.is_none());
        assert_eq!(
            args.convert.path,
            [PathBuf::from("a.png"), PathBuf::from("dir")]
        );
        assert_eq!(args.convert.encode.quality, 80);
    }

    #[test]
    fn commands_take_their_own_options() {
        let args = parse(&["watch", "-q", "80", "dir"]).unwrap();
        match args.command {
            Some(Commands::Watch(w)) => assert_eq!(w.encode.quality, 80),
            other => panic!("expected watch, got {other:?}"),
        }
        // Options before the command make it a path to convert, which
        // check_paths refuses with a hint.
        let args = parse(&["-q", "80", "watch", "dir"]).unwrap();
        let err = args.convert.check_paths().unwrap_err().to_string();
        assert!(err.contains("avif-converter watch [OPTIONS]"), "{err}");
    }

    #[test]
    fn a_path_is_required_without_a_command() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["-q", "80"]).is_err());
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        for bad in [["-q", "0"], ["-q", "101"], ["-s", "0"], ["-s", "11"]] {
            assert!(parse(&[bad[0], bad[1], "a.png"]).is_err(), "{bad:?}");
        }
        assert!(parse(&["-q", "100", "-s", "10", "a.png"]).is_ok());
    }

    use std::path::PathBuf;
}
