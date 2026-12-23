use cli::commands::{Commands, RunCmd};
use cli::Args;
use color_eyre::eyre::Result;
use owo_colors::{OwoColorize, Stream};
use std::io::IsTerminal;
use std::process::ExitCode;

// The encoder lives in the library; `crate::encoders` still names it here.
use avif_converter::encoders;

mod app;
mod cli;
mod console;
mod core;
mod decoder;
mod exif;
mod image_file;
mod isobmff;
mod metric;
mod name_fun;
mod utils;
#[cfg(feature = "viewer")]
mod viewer;

fn main() -> ExitCode {
    // Pretty panics; errors are printed below.
    let _ = color_eyre::install();
    env_logger::builder().format_timestamp(None).init();

    match run(Args::init()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // The full report (with any backtrace) only when asked for.
            if std::env::var_os("RUST_BACKTRACE").is_some_and(|v| v != "0") {
                eprintln!("Error: {e:?}");
            } else {
                let label = "error:".if_supports_color(Stream::Stderr, |t| {
                    t.style(owo_colors::Style::new().red().bold())
                });
                eprintln!("{label} {e:#}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<()> {
    match args.command {
        Some(Commands::Watch(watch)) => watch.run()?,
        Some(Commands::Inspect(inspect)) => inspect.run()?,
        Some(Commands::Retag(retag)) => retag.run()?,
        Some(Commands::Completions(completions)) => completions.run()?,
        Some(Commands::Manpages(manpages)) => manpages.run()?,
        #[cfg(feature = "viewer")]
        Some(Commands::Compare(compare)) => compare.run()?,
        None => {
            let convert = args.convert;
            convert.check_paths()?;
            let use_tui = std::io::stdout().is_terminal() && !convert.prints();
            if use_tui && !convert.wants_window() {
                app::run(convert)?;
            } else {
                convert.run()?;
            }
        }
    }

    Ok(())
}
