use cli::commands::{Commands, RunCmd};
use cli::Args;
use color_eyre::eyre::Result;
use std::io::IsTerminal;

mod app;
mod cli;
mod console;
mod core;
mod encoders;
mod exif;
mod image_file;
mod name_fun;
mod utils;

#[cfg(feature = "ssim")]
mod ssim;

fn main() -> Result<()> {
    color_eyre::install()?;
    env_logger::builder().format_timestamp(None).init();

    let args = Args::init();

    // Use TUI when running interactively unless --no-tui is set.
    let use_tui = std::io::stdout().is_terminal() && !args.no_tui;

    match args.command.clone() {
        Commands::Avif(avif) if use_tui => {
            app::run(avif, &args)?;
        }
        Commands::Avif(avif) => avif.run(&args)?,
        Commands::Watch(watch) => watch.run(&args)?,
    }

    Ok(())
}
