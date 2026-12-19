use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use bytesize::ByteSize;
use clap::Args;
use color_eyre::Result;
use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::cli::EncodeArgs;
use crate::core::pipeline::{run_pipeline, ConvEvent, EncodeOpts};
use crate::image_file::ImageFile;

use super::RunCmd;

/// How long to wait for more events before converting a batch.
const SETTLE: Duration = Duration::from_secs(1);

#[derive(Args, Debug, Clone)]
#[clap(about = "Watch a directory for new images and convert them automatically")]
pub struct Watch {
    /// Directory to watch recursively.
    #[clap(value_name = "PATH")]
    pub path: PathBuf,

    #[command(flatten)]
    pub encode: EncodeArgs,
}

impl RunCmd for Watch {
    fn run(self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        let mut watcher = RecommendedWatcher::new(tx, Config::default())?;
        watcher.watch(&self.path, RecursiveMode::Recursive)?;
        println!(
            "Watching {} for new images (Ctrl+C to stop)",
            self.path.display()
        );

        // Block for the first event, then gather the rest of the burst.
        while let Ok(first) = rx.recv() {
            let mut batch = BTreeSet::new();
            collect(first, &mut batch);
            while let Ok(ev) = rx.recv_timeout(SETTLE) {
                collect(ev, &mut batch);
            }
            convert(batch.into_iter().collect(), &self.encode);
        }
        Ok(())
    }
}

/// Keeps paths of files that were finished being written or moved in.
/// `.avif` files are skipped: they are our own output.
fn collect(event: notify::Result<Event>, batch: &mut BTreeSet<PathBuf>) {
    let event = match event {
        Ok(e) => e,
        Err(e) => return eprintln!("watch: {e}"),
    };
    let path = match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => event.paths.first(),
        EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Both)) => {
            event.paths.last()
        }
        _ => None,
    };
    if let Some(p) = path {
        let is_avif = p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("avif"));
        if !is_avif && p.is_file() && ImageFile::new_from_path(p).is_ok() {
            batch.insert(p.clone());
        }
    }
}

fn convert(files: Vec<PathBuf>, encode: &EncodeArgs) {
    if files.is_empty() {
        return;
    }
    let opts = EncodeOpts::from_args(encode);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || run_pipeline(files, opts, tx));
    for event in rx {
        match event {
            ConvEvent::Done {
                path,
                orig_size,
                enc_size,
                elapsed,
                ..
            } => println!(
                "  {}  {} -> {}  {elapsed:.2?}",
                path.display(),
                ByteSize::b(orig_size),
                ByteSize::b(enc_size),
            ),
            ConvEvent::Error { path, error } => {
                eprintln!("  x {}: {error}", path.display())
            }
            ConvEvent::Begin { .. } | ConvEvent::Cancelled { .. } | ConvEvent::Finished { .. } => {}
        }
    }
}
