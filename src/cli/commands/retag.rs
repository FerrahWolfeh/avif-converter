use std::fs;
use std::path::{Path, PathBuf};

use avif_converter::comfy::{self, Timestamp};
use clap::Args;
use color_eyre::eyre::{bail, eyre, Result};
use exif::{Context, In, Tag, Value};
use walkdir::WalkDir;

use crate::isobmff::{self, rewrite};
use crate::utils::write_atomic;

/// What older versions and the ComfyUI node wrote. Anything else came from
/// some other program, and the file is left alone.
const OURS: [u16; 17] = [
    0x010e,
    0x010f,
    0x0110,
    0x0131,
    0x0132, // description, make, model, software, date
    0x9000,
    0x9003,
    0x9004,
    0x9010,
    0x9011,
    0x9012,
    0x9286,
    0x9290,
    0x9291,
    0x9292,
    comfy::PROMPT_TAG,
    comfy::WORKFLOW_TAG,
];

#[derive(Args, Debug, Clone)]
#[clap(about = "Fix the metadata of AVIFs made from ComfyUI images, without re-encoding")]
#[clap(
    long_about = "Fix the metadata of AVIFs made from ComfyUI images, without re-encoding.\n\n\
    Older files keep the prompt and workflow in the camera and description \
    fields. This moves them to where they don't show, and fills in the \
    description, camera, settings and tags. The image data is copied as is. \
    Files with other metadata, or none, are skipped.\n\n\
    Only reports what it would do, unless given --replace or --output-dir."
)]
pub struct Retag {
    /// AVIF files, or directories to search.
    #[clap(value_name = "PATH", required = true)]
    pub path: Vec<PathBuf>,

    /// Write over the files.
    #[clap(long, conflicts_with = "output_dir")]
    pub replace: bool,

    /// Write the new files here, under the same names.
    #[clap(short, long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
}

impl super::RunCmd for Retag {
    fn run(self) -> Result<()> {
        let files = find_avifs(&self.path)?;
        let (mut done, mut skipped, mut failed) = (0, 0, 0);
        for path in &files {
            match self.retag(path) {
                Ok(Outcome::Retagged(date)) => {
                    done += 1;
                    println!("  {}  {date}", path.display());
                }
                Ok(Outcome::Skipped(why)) => {
                    skipped += 1;
                    println!("  - {}  skipped: {why}", path.display());
                }
                Err(e) => {
                    failed += 1;
                    eprintln!("  x {}: {e}", path.display());
                }
            }
        }
        let dry_run = !self.replace && self.output_dir.is_none();
        println!(
            "{} {done}, skipped {skipped}, failed {failed}",
            if dry_run { "Would retag" } else { "Retagged" }
        );
        if dry_run && done > 0 {
            println!("Nothing was written. Use --replace or --output-dir DIR.");
        }
        if failed > 0 {
            bail!("{failed} of {} file(s) failed", files.len());
        }
        Ok(())
    }
}

enum Outcome {
    /// With where its date came from.
    Retagged(String),
    Skipped(&'static str),
}

impl Retag {
    fn retag(&self, path: &Path) -> Result<Outcome> {
        let data = fs::read(path)?;
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let (new, date) = match retagged(&data, &name)? {
            Ok(new) => new,
            Err(why) => return Ok(Outcome::Skipped(why)),
        };
        let target = match &self.output_dir {
            Some(dir) => {
                fs::create_dir_all(dir)?;
                let target = dir.join(path.file_name().unwrap_or_default());
                if target.exists() {
                    bail!("{} already exists", target.display());
                }
                target
            }
            None if self.replace => path.canonicalize()?,
            None => return Ok(Outcome::Retagged(date)),
        };
        let metadata = fs::metadata(path)?;
        write_atomic(&target, &new, |file| {
            // The file's date may be the only one there is.
            file.set_modified(metadata.modified()?)?;
            file.set_permissions(metadata.permissions())
        })?;
        Ok(Outcome::Retagged(date))
    }
}

/// The file with new metadata and where its date came from, or why it is
/// left alone.
fn retagged(data: &[u8], name: &str) -> Result<Result<(Vec<u8>, String), &'static str>> {
    let Some(tiff) = isobmff::exif_tiff(data).map_err(|e| eyre!(e))? else {
        return Ok(Err("no Exif"));
    };
    let exif = exif::Reader::new().read_raw(tiff.to_vec())?;

    let ascii = |tag: u16| {
        exif.fields().find_map(|f| match &f.value {
            Value::Ascii(v) if f.tag.number() == tag && f.ifd_num == In::PRIMARY => {
                v.first().map(|v| String::from_utf8_lossy(v).into_owned())
            }
            _ => None,
        })
    };
    // Like the ComfyUI frontend: any text tag that starts with the name.
    let json = |prefix: &str| {
        exif.fields()
            .filter(|f| f.ifd_num == In::PRIMARY)
            .find_map(|f| match &f.value {
                Value::Ascii(v) => {
                    let text = String::from_utf8_lossy(v.first()?);
                    let head = text.get(..prefix.len())?;
                    head.eq_ignore_ascii_case(prefix)
                        .then(|| text[prefix.len()..].trim().to_owned())
                }
                _ => None,
            })
    };
    let (prompt, workflow) = (json("prompt:"), json("workflow:"));
    if prompt.is_none() && workflow.is_none() {
        return Ok(Err("not from ComfyUI"));
    }
    let has = |tag: u16| exif.fields().any(|f| f.tag.number() == tag);
    if has(comfy::PROMPT_TAG) || has(comfy::WORKFLOW_TAG) {
        return Ok(Err("already done"));
    }
    if rewrite::has_mime_item(data) {
        return Ok(Err("has XMP from another program"));
    }
    let foreign = exif.fields().any(|f| {
        // The old converter put a PNG's other texts in a text UserComment.
        let text_comment =
            f.tag.number() == Tag::UserComment.number() && matches!(f.value, Value::Ascii(_));
        f.ifd_num != In::PRIMARY
            || !matches!(f.tag.context(), Context::Tiff | Context::Exif)
            || !OURS.contains(&f.tag.number())
            || text_comment
    });
    if foreign {
        return Ok(Err("has Exif from another program"));
    }
    if [&prompt, &workflow]
        .into_iter()
        .flatten()
        .any(|json| comfy::parse_json(json).is_none())
    {
        return Ok(Err("its prompt or workflow is damaged"));
    }

    let stamped = [(0x9003, 0x9011, 0x9291), (0x0132, 0x9010, 0x9290)]
        .into_iter()
        .find_map(|(date, offset, subsec)| {
            let mut t = Timestamp::parse(&ascii(date)?)?;
            t.offset = ascii(offset);
            t.subsec = ascii(subsec);
            Some((t, ""))
        });
    let created = stamped.or_else(|| Some((date_in_name(name)?, " (from its name)")));

    let m = comfy::metadata(
        prompt.as_deref(),
        workflow.as_deref(),
        None,
        created.as_ref().map(|(t, _)| t),
    );
    let new = rewrite::replace_metadata(data, &m.exif, &m.xmp).map_err(|e| eyre!(e))?;
    let date = match created {
        Some((t, source)) => format!("{}{source}", t.date_time),
        None => "no date".into(),
    };
    Ok(Ok((new, date)))
}

/// The date the ComfyUI node ends its names with: `_20261216_192327472418`.
fn date_in_name(name: &str) -> Option<Timestamp> {
    let mut parts = name.rsplit('_');
    let (time, date) = (parts.next()?, parts.next()?);
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if date.len() != 8 || time.len() != 12 || !digits(date) || !digits(time) {
        return None;
    }
    let in_range =
        |s: &str, min: u8, max: u8| s.parse::<u8>().is_ok_and(|n| (min..=max).contains(&n));
    if !(in_range(&date[4..6], 1, 12)
        && in_range(&date[6..], 1, 31)
        && in_range(&time[..2], 0, 23)
        && in_range(&time[2..4], 0, 59)
        && in_range(&time[4..6], 0, 59))
    {
        return None;
    }
    Timestamp::parse(&format!(
        "{}-{}-{}T{}:{}:{}.{}",
        &date[..4],
        &date[4..6],
        &date[6..],
        &time[..2],
        &time[2..4],
        &time[4..6],
        &time[6..]
    ))
}

fn find_avifs(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if !path.exists() {
            bail!("path not found: {}", path.display());
        }
        for entry in WalkDir::new(path) {
            let entry = entry?;
            let is_avif = entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("avif"));
            if is_avif && entry.path().is_file() {
                files.push(entry.into_path());
            }
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoders::avif::encode::{Encoder, GridMode};
    use imgref::Img;
    use rgb::RGBA;

    const PROMPT: &str = r#"Prompt: {"1": {"class_type": "KSampler", "inputs": {"seed": 1, "steps": 20, "model": ["2", 0], "positive": ["3", 0]}}, "2": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "foo.safetensors"}}, "3": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat"}}}"#;

    /// Big-endian TIFF with IFD0 text tags, behind the "Exif\0\0" that both
    /// old writers put before it.
    fn old_exif(tags: &[(u16, &str)]) -> Vec<u8> {
        let mut out = b"\0\0\0\x06Exif\0\0MM\0*\0\0\0\x08".to_vec();
        out.extend((tags.len() as u16).to_be_bytes());
        let mut offset = 8 + 2 + 12 * tags.len() + 4;
        for (tag, text) in tags {
            out.extend(tag.to_be_bytes());
            out.extend([0, 2]);
            out.extend((text.len() as u32 + 1).to_be_bytes());
            out.extend((offset as u32).to_be_bytes());
            offset += text.len() + 1;
        }
        out.extend([0; 4]);
        for (_, text) in tags {
            out.extend(text.as_bytes());
            out.push(0);
        }
        out
    }

    fn avif(tags: &[(u16, &str)], alpha: u8, grid: GridMode) -> Vec<u8> {
        let (w, h) = (600, 80);
        let pixels = vec![RGBA::new(200u8, 90, 10, alpha); w * h];
        Encoder::new()
            .with_speed(10)
            .with_grid(grid)
            .with_exif_data(old_exif(tags))
            .encode_rgba(Img::new(&pixels[..], w, h))
            .unwrap()
            .avif_file
    }

    #[test]
    fn moves_comfyui_json_out_of_the_way() {
        let tags = [
            (0x010e, r#"Workflow: {"nodes": []}"#),
            (0x010f, PROMPT),
            (0x0132, "2026:12:14 22:11:38"),
        ];
        for (alpha, grid) in [
            (255, GridMode::Off),
            (128, GridMode::Off),
            (128, GridMode::MaxTile(512)),
        ] {
            let old = avif(&tags, alpha, grid);
            // replace_metadata checks that the image data is the same.
            let (new, date) = retagged(&old, "x").unwrap().unwrap();
            assert_eq!(date, "2026:12:14 22:11:38");
            let parsed = isobmff::parse_bytes(&new).unwrap();
            let tag = |name: &str| {
                let found = parsed.exif_tags.iter().find(|(n, _)| n == name);
                found.map(|(_, v)| v.as_str()).unwrap_or_default()
            };
            assert_eq!(tag("ImageDescription"), "\"a cat\"");
            assert_eq!(tag("Make"), "\"ComfyUI\"");
            assert_eq!(tag("Model"), "\"foo\"");
            assert!(rewrite::has_mime_item(&new));
            assert_eq!(retagged(&new, "x").unwrap().unwrap_err(), "already done");
            crate::decoder::decode_avif(&new).unwrap();
        }
    }

    #[test]
    fn leaves_other_files_alone() {
        let why = |tags: &[(u16, &str)]| {
            retagged(&avif(tags, 255, GridMode::Off), "x")
                .unwrap()
                .unwrap_err()
        };
        assert_eq!(why(&[(0x010f, "samsung")]), "not from ComfyUI");
        assert_eq!(
            why(&[(0x010f, PROMPT), (0x013b, "An Artist")]),
            "has Exif from another program"
        );
        assert_eq!(
            why(&[(0x010f, "Prompt: {\"1\": ")]),
            "its prompt or workflow is damaged"
        );
    }

    #[test]
    fn reads_dates_from_names() {
        let t = date_in_name("image_20261216_192327472418").unwrap();
        assert_eq!(t.date_time, "2026:12:16 19:23:27");
        assert_eq!(t.subsec.as_deref(), Some("472418"));
        assert_eq!(date_in_name("image_20261316_192327472418"), None);
        assert_eq!(date_in_name("hrf_image-0001"), None);
    }
}
