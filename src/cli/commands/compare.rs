use std::path::PathBuf;

use clap::Args;
use color_eyre::Result;

use crate::viewer::{self, Request};

#[derive(Args, Debug, Clone)]
#[clap(about = "Compare an image with its AVIF in a window")]
pub struct Compare {
    /// The source image.
    #[clap(value_name = "ORIGINAL")]
    pub original: PathBuf,

    /// The AVIF made from it.
    #[clap(value_name = "AVIF")]
    pub encoded: PathBuf,
}

impl super::RunCmd for Compare {
    fn run(self) -> Result<()> {
        viewer::compare(Request::Files {
            original: self.original,
            encoded: self.encoded,
        })
    }
}
