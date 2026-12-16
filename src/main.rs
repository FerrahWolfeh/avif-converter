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

    let use_tui = std::io::stdout().is_terminal() && !args.no_tui;

    match args.command.clone() {
        Commands::Avif(avif) if use_tui => {
            app::run(avif, &args)?;
        }
        Commands::Avif(avif) => avif.run(&args)?,
        Commands::Watch(watch) => watch.run(&args)?,
        #[cfg(feature = "viewer")]
        Commands::Compare(compare) => compare.run(&args)?,
    }

    Ok(())
}
