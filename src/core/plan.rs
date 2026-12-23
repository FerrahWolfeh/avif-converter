//! Where each AVIF will be written, worked out before encoding.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::pipeline::EncodeOpts;
use crate::image_file::output_path;
use crate::name_fun::Name;

/// The output of each of `files`: `None` when nothing is saved, or when the
/// name comes from the encoded data. An error for a file whose AVIF would
/// land on that of an earlier one (`a.jpg` after `a.png`): writing both would
/// lose one, and `--replace` its original too.
pub fn outputs(files: &[PathBuf], opts: &EncodeOpts) -> Vec<Result<Option<PathBuf>, String>> {
    let mut taken: HashMap<PathBuf, &Path> = HashMap::new();
    files
        .iter()
        .map(|file| {
            // A single output file is only allowed for a single input.
            let one_file = opts.output_file.as_ref().is_some_and(|o| !o.is_dir());
            if opts.benchmark || !(one_file || matches!(opts.name_type, Name::Same)) {
                return Ok(None);
            }
            let stem = file.file_stem().unwrap_or_default().to_string_lossy();
            let target =
                output_path(file, opts.output_file.as_deref(), &stem).map_err(|e| e.to_string())?;
            if let Some(first) = taken.get(&target) {
                return Err(format!(
                    "{} is already the output of {}",
                    target.display(),
                    first.display()
                ));
            }
            taken.insert(target.clone(), file);
            Ok(Some(target))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Args;
    use clap::Parser;

    #[test]
    fn two_sources_never_share_an_output() {
        let dir = std::env::temp_dir().join(format!("avif-plan-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let files = [dir.join("a.jpg"), dir.join("a.png"), dir.join("b.png")];
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        let plan = |args: &[&str]| {
            let args = ["avif-converter", "x"].iter().chain(args);
            outputs(&files, &Args::parse_from(args).convert.encode_opts())
        };
        let dir = dir.canonicalize().unwrap();
        for (args, out) in [
            (vec![], dir.clone()),
            (
                vec!["-o", dir.join("out").to_str().unwrap()],
                dir.join("out"),
            ),
        ] {
            let got = plan(&args);
            assert_eq!(got[0], Ok(Some(out.join("a.avif"))));
            assert!(got[1].as_ref().unwrap_err().contains("a.jpg"));
            assert_eq!(got[2], Ok(Some(out.join("b.avif"))));
        }
        // Named after their content: not known yet, and they don't clash.
        assert!(plan(&["-n", "md5"]).iter().all(|o| *o == Ok(None)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
