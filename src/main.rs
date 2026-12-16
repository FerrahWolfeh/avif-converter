use cli::commands::{Commands, RunCmd};
use cli::Args;
use color_eyre::eyre::Result;
use std::io::IsTerminal;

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

fn main() -> Result<()> {
    color_eyre::install()?;
    env_logger::builder().format_timestamp(None).init();

    let args = Args::init();

    match args.command {
        Some(Commands::Watch(watch)) => watch.run()?,
        #[cfg(feature = "viewer")]
        Some(Commands::Compare(compare)) => compare.run()?,
        None => {
            let convert = args.convert;
            convert.check_paths()?;
            let use_tui = std::io::stdout().is_terminal() && !convert.no_tui;
            if use_tui && !convert.wants_window() {
                app::run(convert)?;
            } else {
                convert.run()?;
            }
        }
    }

    Ok(())
}
