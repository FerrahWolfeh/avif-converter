#[cfg(feature = "ssim")]
use std::fmt::Write;
use std::path::PathBuf;

#[cfg(feature = "ssim")]
use indicatif::{ProgressState, ProgressStyle};
use walkdir::WalkDir;

use crate::image_file::ImageFile;

/// Finds the supported images under `paths`, sorted by path.
pub fn parse_files(paths: &[PathBuf], depth: Option<usize>) -> Vec<ImageFile> {
    let mut files: Vec<ImageFile> = paths
        .iter()
        .flat_map(|item| {
            if item.is_dir() {
                let mut walkdir = WalkDir::new(item);
                if let Some(d) = depth {
                    walkdir = walkdir.max_depth(d);
                }

                walkdir
                    .into_iter()
                    .filter_map(|e| e.ok())
                    .filter(|e| e.path().is_file())
                    .filter_map(|entry| ImageFile::new_from_path(entry.path()).ok())
                    .collect::<Vec<ImageFile>>()
            } else if item.is_file() {
                ImageFile::new_from_path(item).ok().into_iter().collect()
            } else {
                Vec::new()
            }
        })
        .collect();
    files.sort_by(|a, b| a.metadata.path.cmp(&b.metadata.path));
    files
}

#[cfg(feature = "ssim")]
pub fn ssim_bar_style() -> ProgressStyle {
    ProgressStyle::default_bar()
    .template("{spinner:.red.bold} {elapsed_precise:.bold} [{wide_bar:.blue.bold}] {percent:.bold} {pos:.bold} | {win_sec:.bold} (eta. {eta}")
    .unwrap()
    .with_key("pos", |state: &ProgressState, w: &mut dyn Write| {
        write!(w, "{}/{}", state.pos(), state.len().unwrap()).unwrap();
    })
    .with_key("percent", |state: &ProgressState, w: &mut dyn Write| {
        write!(w, "{:>3.0}%", state.fraction() * 100_f32).unwrap();
    })
    .with_key(
        "win_sec",
        |state: &ProgressState, w: &mut dyn Write| match state.per_sec() {
            files_sec if files_sec.abs() < f64::EPSILON => write!(w, "0 windows/s").unwrap(),
              files_sec if files_sec < 1.0 => write!(w, "{:.2} s/window", 1.0 / files_sec).unwrap(),
              files_sec => write!(w, "{files_sec:.2} windows/s").unwrap(),
        },
    )
    .progress_chars("# ")
}

/// Thread count to use: `num` if non-zero, otherwise all available cores.
pub fn sys_threads(num: usize) -> usize {
    if num > 0 {
        num
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}
