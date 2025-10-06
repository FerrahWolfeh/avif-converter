use cli::{
    commands::{Commands, EncodeFuncs},
    Args,
};
use color_eyre::eyre::Result;

mod cli;
mod console;
mod decoders;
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
    let args: Args = Args::init();

    match args.command {
        Commands::Avif(ref dtd) => dtd.clone().run_conv(&args),
        Commands::Watch(ref dtd) => dtd.clone().watch_folder(&args),
    }
}
