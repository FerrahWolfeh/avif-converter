//! Files for packages and shells, made from the command line's definition.

use std::path::PathBuf;

use clap::{Args, CommandFactory};
use clap_complete::Shell;
use color_eyre::Result;

use super::RunCmd;

#[derive(Args, Debug, Clone)]
pub struct Completions {
    #[clap(value_enum)]
    pub shell: Shell,
}

impl RunCmd for Completions {
    fn run(self) -> Result<()> {
        let mut command = crate::cli::Args::command();
        let name = command.get_name().to_owned();
        clap_complete::generate(self.shell, &mut command, name, &mut std::io::stdout());
        Ok(())
    }
}

#[derive(Args, Debug, Clone)]
pub struct Manpages {
    /// Directory to write them to.
    #[clap(value_name = "DIR")]
    pub dir: PathBuf,
}

impl RunCmd for Manpages {
    fn run(self) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        clap_mangen::generate_to(crate::cli::Args::command(), &self.dir)?;
        Ok(())
    }
}
