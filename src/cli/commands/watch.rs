use std::{path::PathBuf, time::Instant};

use bytesize::ByteSize;
use clap::Args;
use color_eyre::Result;
use log::{error, info};
use notify::{event::CreateKind, Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use threadpool::ThreadPool;

use crate::{
    cli::Args as Globals,
    image_file::ImageFile,
    utils::{sys_threads, truncate_str},
};

use super::RunCmd;

#[derive(Args, Debug, Clone)]
#[clap(about = "Watch a directory for new images and convert them automatically")]
pub struct Watch {
    /// Directory to watch recursively.
    #[clap(value_name = "PATH")]
    pub path: PathBuf,
}

impl RunCmd for Watch {
    fn run(self, globals: &Globals) -> Result<()> {
        info!("Watching {:?}", self.path);
        if let Err(e) = self.watch_loop(globals) {
            error!("Watcher error: {e:?}");
        }
        Ok(())
    }
}

impl Watch {
    fn watch_loop(&self, globals: &Globals) -> notify::Result<()> {
        let pool =
            ThreadPool::with_name("Encoder Thread".to_string(), sys_threads(globals.threads));

        let (tx, rx) = std::sync::mpsc::channel();
        let mut watcher = RecommendedWatcher::new(tx, Config::default())?;
        watcher.watch(&self.path, RecursiveMode::Recursive)?;

        for result in rx {
            match result {
                Ok(event) if event.kind == EventKind::Create(CreateKind::File) => {
                    for path in event.paths {
                        let globals = globals.clone();
                        pool.execute(move || {
                            if let Err(e) = conv_file(&path, &globals) {
                                error!("Failed to convert {:?}: {e}", path);
                            }
                        });
                    }
                }
                Err(e) => error!("{e:?}"),
                _ => {}
            }
        }

        Ok(())
    }
}

fn conv_file(path: &std::path::Path, globals: &Globals) -> Result<()> {
    let mut image = ImageFile::new_from_path(path)?;
    let orig_size = image.metadata.size;
    let start = Instant::now();

    let enc_size = image.convert_to_avif_stored(
        globals.quality,
        globals.speed,
        1,
        globals.bit_depth,
        globals.remove_alpha,
        None,
    )?;

    image.save_avif(None, globals.name_type, globals.keep)?;

    info!(
        "'{}' {} → {} ({:.2?})",
        truncate_str(&image.metadata.filename, 32),
        ByteSize::b(orig_size),
        ByteSize::b(enc_size),
        start.elapsed()
    );

    Ok(())
}
