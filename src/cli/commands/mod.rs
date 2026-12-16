use self::watch::Watch;
use clap::Subcommand;
use color_eyre::Result;

#[cfg(feature = "viewer")]
pub mod compare;
pub mod watch;

#[derive(Debug, Subcommand, Clone)]
pub enum Commands {
    /// Watch a directory for new images and convert them automatically (daemon mode)
    Watch(Watch),
    /// Compare an image with its AVIF in a window
    #[cfg(feature = "viewer")]
    Compare(compare::Compare),
}

pub trait RunCmd {
    fn run(self) -> Result<()>;
}
