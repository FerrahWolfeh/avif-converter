use std::path::PathBuf;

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

/// Thread count to use: `num` if non-zero, otherwise all available cores.
pub fn sys_threads(num: usize) -> usize {
    if num > 0 {
        num
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}
