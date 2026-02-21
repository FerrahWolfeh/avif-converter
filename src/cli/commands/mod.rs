use self::{avif::Avif, watch::Watch};
use clap::Subcommand;
use color_eyre::Result;

pub mod avif;
pub mod watch;

#[derive(Debug, Subcommand, Clone)]
pub enum Commands {
    /// Convert images to AVIF format
    Avif(Avif),
    /// Watch a directory for new images and convert them automatically (daemon mode)
    Watch(Watch),
}

pub trait RunCmd {
    fn run(self, globals: &super::Args) -> Result<()>;
}
