use self::watch::Watch;
use clap::Subcommand;
use color_eyre::Result;

#[cfg(feature = "viewer")]
pub mod compare;
pub mod generate;
pub mod inspect;
pub mod retag;
pub mod watch;

#[derive(Debug, Subcommand, Clone)]
pub enum Commands {
    /// Watch a directory for new images and convert them automatically (daemon mode)
    Watch(Watch),
    /// Show how an AVIF is coded, its metadata and its ComfyUI generation
    Inspect(inspect::Inspect),
    /// Fix the metadata of AVIFs made from ComfyUI images, without re-encoding
    Retag(retag::Retag),
    /// Compare an image with its AVIF in a window
    #[cfg(feature = "viewer")]
    Compare(compare::Compare),
    /// Print a shell's completion script
    Completions(generate::Completions),
    /// Write the manual pages to a directory
    Manpages(generate::Manpages),
}

pub trait RunCmd {
    fn run(self) -> Result<()>;
}
