use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use walkdir::WalkDir;

use crate::image_file::ImageFile;

/// The images under `paths`, sorted by path. Directories are searched (down to `depth`)
/// without their `.avif` files, which are our own output; an `.avif` named
/// on its own is taken.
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
                    .filter(|e| e.path().is_file() && !is_avif(e.path()))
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
    files.dedup_by(|a, b| a.metadata.path == b.metadata.path);
    files
}

fn is_avif(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("avif"))
}

/// Writes a temporary file beside `target`, then renames it over: the target
/// is never half written, and the rename stays on one filesystem. `finish`
/// can set the file's times or permissions before the rename.
pub fn write_atomic(
    target: &Path,
    data: &[u8],
    finish: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = File::create(&temp)
        .and_then(|mut file| {
            file.write_all(data)?;
            finish(&file)
        })
        .and_then(|()| fs::rename(&temp, target));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Thread count to use: `num` if non-zero, otherwise all available cores.
pub fn sys_threads(num: usize) -> usize {
    if num > 0 {
        num
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_skip_avif_files() {
        let dir = std::env::temp_dir().join(format!("avif-parse-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for name in ["a.png", "b.AVIF", "sub/c.jpg", "sub/d.avif", "notes.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let names = |paths: &[PathBuf]| -> Vec<String> {
            parse_files(paths, None)
                .iter()
                .map(|f| {
                    f.metadata
                        .path
                        .strip_prefix(&dir)
                        .unwrap()
                        .display()
                        .to_string()
                })
                .collect()
        };
        assert_eq!(names(std::slice::from_ref(&dir)), ["a.png", "sub/c.jpg"]);
        // Named on its own, an AVIF is taken.
        assert_eq!(names(&[dir.join("sub/d.avif")]), ["sub/d.avif"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
