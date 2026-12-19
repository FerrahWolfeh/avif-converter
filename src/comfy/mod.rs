//! Metadata for images generated in ComfyUI.
//!
//! ComfyUI keeps a generation's `prompt` (the graph it ran) and `workflow`
//! (the editor's graph) as JSON. In an AVIF they go in the Exif, in IFD0
//! ASCII tags whose values start with `prompt:` and `workflow:`, which is
//! what the ComfyUI frontend looks for (any IFD0 tag will do). We use two
//! private tags for them, so photo managers don't show them as the camera
//! or the description, and fill the usual fields from the generation:
//!
//! - ImageDescription: the positive prompt.
//! - Make/Model: `ComfyUI` and the checkpoint.
//! - UserComment: the settings in the A1111 `parameters` layout, which
//!   other tools read.
//! - Dates, when given.
//!
//! An XMP packet adds the description and hierarchical tags
//! (`ComfyUI/Checkpoint/…`, `ComfyUI/LoRA/…`, …), which Immich and
//! digiKam show as tags.

mod exif;
mod graph;
mod xmp;

pub use graph::Generation;

use std::collections::HashSet;

use exif::{Entries, Value};

/// IFD0 tag holding `prompt:{…}`. Not used by any tag ExifTool knows.
pub const PROMPT_TAG: u16 = 0x8f01;
/// IFD0 tag holding `workflow:{…}`.
pub const WORKFLOW_TAG: u16 = 0x8f02;

/// The Exif item (offset to the TIFF header, then TIFF data) and the XMP
/// packet for a generation.
#[derive(Debug, Clone)]
pub struct Metadata {
    pub exif: Vec<u8>,
    pub xmp: Vec<u8>,
    pub generation: Generation,
}

/// When an image was made, as Exif writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Timestamp {
    /// `YYYY:MM:DD HH:MM:SS`
    pub date_time: String,
    /// Fraction of a second, as its digits.
    pub subsec: Option<String>,
    /// `+HH:MM` or `-HH:MM`.
    pub offset: Option<String>,
}

impl Timestamp {
    /// Parses ISO 8601 (`2026-12-18T21:21:23.104081-03:00`, as Python's
    /// `datetime.isoformat()` gives it) or Exif's `2026:12:18 21:21:23`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (date, rest) = (s.get(..10)?, s.get(11..)?);
        if !matches!(s.as_bytes()[10], b'T' | b' ') {
            return None;
        }
        let date: Vec<&str> = date.split(['-', ':']).collect();
        let time = rest.get(..8)?;
        let rest = &rest[8..];
        let digits = |p: &str, n: usize| p.len() == n && p.bytes().all(|b| b.is_ascii_digit());
        let clock: Vec<&str> = time.split(':').collect();
        if !(date.len() == 3 && digits(date[0], 4) && digits(date[1], 2) && digits(date[2], 2))
            || !(clock.len() == 3 && clock.iter().all(|p| digits(p, 2)))
        {
            return None;
        }
        let (subsec, zone) = match rest.strip_prefix('.') {
            Some(r) => {
                let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
                (
                    Some(r[..end].to_owned()).filter(|d| !d.is_empty()),
                    &r[end..],
                )
            }
            None => (None, rest),
        };
        let offset = match zone {
            "" => None,
            "Z" | "z" => Some("+00:00".to_owned()),
            z if z.len() == 6
                && matches!(z.as_bytes()[0], b'+' | b'-')
                && z.as_bytes()[3] == b':'
                && digits(&z[1..3], 2)
                && digits(&z[4..], 2) =>
            {
                Some(z.to_owned())
            }
            _ => return None,
        };
        Some(Self {
            date_time: format!("{}:{}:{} {time}", date[0], date[1], date[2]),
            subsec,
            offset,
        })
    }
}

/// Parses ComfyUI's JSON, which Python writes with bare `NaN` and
/// `Infinity` where a float isn't finite; those become `null`.
#[must_use]
pub fn parse_json(json: &str) -> Option<serde_json::Value> {
    serde_json::from_str(json)
        .ok()
        .or_else(|| serde_json::from_str(&non_finite_to_null(json)).ok())
}

fn non_finite_to_null(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let (mut in_string, mut escaped) = (false, false);
    let mut rest = json;
    while let Some(c) = rest.chars().next() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
        } else if let Some(token) = ["-Infinity", "Infinity", "NaN"]
            .into_iter()
            .find(|t| rest.starts_with(t))
        {
            out.push_str("null");
            rest = &rest[token.len()..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Builds the metadata of an image from ComfyUI's `prompt` and `workflow`
/// JSON (either may be missing), the saving node's id, and when it was made.
#[must_use]
pub fn metadata(
    prompt: Option<&str>,
    workflow: Option<&str>,
    output_node: Option<&str>,
    created: Option<&Timestamp>,
) -> Metadata {
    let generation = prompt
        .and_then(parse_json)
        .map(|p| Generation::from_prompt(&p, output_node))
        .unwrap_or_default();

    let ascii = |s: &str| Value::Ascii(s.as_bytes().to_vec());
    let mut ifd0: Entries = Vec::new();
    let mut exif_ifd: Entries = Vec::new();
    if let Some(p) = prompt {
        ifd0.push((PROMPT_TAG, ascii(&format!("prompt:{p}"))));
    }
    if let Some(w) = workflow {
        ifd0.push((WORKFLOW_TAG, ascii(&format!("workflow:{w}"))));
    }
    if let Some(text) = &generation.positive {
        ifd0.push((0x010e, ascii(text))); // ImageDescription
    }
    ifd0.push((0x010f, ascii("ComfyUI"))); // Make
    if let Some(name) = &generation.checkpoint {
        ifd0.push((0x0110, ascii(&file_stem(name)))); // Model
    }
    ifd0.push((0x0131, ascii("ComfyUI"))); // Software
    if let Some(t) = created {
        ifd0.push((0x0132, ascii(&t.date_time))); // DateTime
        exif_ifd.push((0x9003, ascii(&t.date_time))); // DateTimeOriginal
        exif_ifd.push((0x9004, ascii(&t.date_time))); // CreateDate
        if let Some(offset) = &t.offset {
            for tag in [0x9010, 0x9011, 0x9012] {
                exif_ifd.push((tag, ascii(offset))); // OffsetTime*
            }
        }
        if let Some(subsec) = &t.subsec {
            for tag in [0x9290, 0x9291, 0x9292] {
                exif_ifd.push((tag, ascii(subsec))); // SubSecTime*
            }
        }
    }
    if let Some(parameters) = parameters(&generation) {
        exif_ifd.push((0x9286, exif::user_comment(&parameters))); // UserComment
    }
    if !exif_ifd.is_empty() {
        exif_ifd.push((0x9000, Value::Undefined(b"0232".to_vec()))); // ExifVersion
    }

    // The AVIF Exif item starts with the offset to the TIFF header.
    let exif = [&0u32.to_be_bytes()[..], &exif::tiff(ifd0, exif_ifd)].concat();
    let xmp = xmp::packet(&generation, &tags(&generation)).into_bytes();
    Metadata {
        exif,
        xmp,
        generation,
    }
}

/// The generation as A1111 writes it in `parameters`: the prompt, the
/// negative prompt, then the settings.
fn parameters(g: &Generation) -> Option<String> {
    let mut settings = Vec::new();
    let mut add = |name: &str, value: Option<String>| {
        if let Some(v) = value {
            settings.push(format!("{name}: {v}"));
        }
    };
    add("Steps", g.steps.map(|v| v.to_string()));
    add("Sampler", g.sampler.clone());
    add("Schedule type", g.scheduler.clone());
    add("CFG scale", g.cfg.map(|v| v.to_string()));
    add("Seed", g.seed.map(|v| v.to_string()));
    add("Model", g.checkpoint.as_deref().map(file_stem));
    add(
        "Denoising strength",
        g.denoise.filter(|&d| d != 1.0).map(|v| v.to_string()),
    );
    if !g.loras.is_empty() {
        let loras: Vec<String> = g
            .loras
            .iter()
            .map(|(name, strength)| format!("{}: {strength}", file_stem(name)))
            .collect();
        add("Lora weights", Some(format!("\"{}\"", loras.join(", "))));
    }
    if settings.is_empty() && g.positive.is_none() {
        return None;
    }
    let mut text = g.positive.clone().unwrap_or_default();
    if let Some(negative) = &g.negative {
        text.push_str("\nNegative prompt: ");
        text.push_str(negative);
    }
    if !settings.is_empty() {
        text.push('\n');
        text.push_str(&settings.join(", "));
    }
    Some(text)
}

/// Hierarchical tags for photo managers, as levels: `["ComfyUI", "LoRA", name]`.
#[must_use]
pub fn tags(g: &Generation) -> Vec<[String; 3]> {
    let tag = |kind: &str, name: &str| ["ComfyUI".to_owned(), kind.to_owned(), tag_level(name)];
    let mut tags = Vec::new();
    if let Some(name) = &g.checkpoint {
        tags.push(tag("Checkpoint", &file_stem(name)));
    }
    for (name, _) in &g.loras {
        tags.push(tag("LoRA", &file_stem(name)));
    }
    if let Some(name) = &g.sampler {
        tags.push(tag("Sampler", name));
    }
    if let Some(name) = &g.scheduler {
        tags.push(tag("Scheduler", name));
    }
    for name in g.artists() {
        tags.push(tag("Artist", &name));
    }
    let mut seen = HashSet::new();
    tags.retain(|t| seen.insert(t.clone()));
    tags
}

/// A model's name without its folder and extension.
fn file_stem(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let known = [
        ".safetensors",
        ".sft",
        ".ckpt",
        ".pt",
        ".pth",
        ".bin",
        ".gguf",
    ];
    known
        .iter()
        .find_map(|ext| base.strip_suffix(ext))
        .unwrap_or(base)
        .to_owned()
}

/// A tag level can't hold the separators of either tag format.
fn tag_level(name: &str) -> String {
    name.replace(['/', '|'], "-").trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamps() {
        let t = Timestamp::parse("2026-12-18T21:21:23.104081-03:00").unwrap();
        assert_eq!(t.date_time, "2026:12:18 21:21:23");
        assert_eq!(t.subsec.as_deref(), Some("104081"));
        assert_eq!(t.offset.as_deref(), Some("-03:00"));
        let t = Timestamp::parse("2026:12:18 21:21:23").unwrap();
        assert_eq!((t.subsec, t.offset), (None, None));
        assert_eq!(
            Timestamp::parse("2026-12-18T21:21:23Z")
                .unwrap()
                .offset
                .as_deref(),
            Some("+00:00")
        );
        assert_eq!(Timestamp::parse("2026-12-18"), None);
        assert_eq!(Timestamp::parse("2026-12-18T21:21:23+3"), None);
    }

    #[test]
    fn reads_python_non_finite_floats() {
        let v = parse_json(r#"{"a": NaN, "b": [-Infinity, Infinity], "c": "NaN \" Infinity"}"#)
            .unwrap();
        assert!(v["a"].is_null() && v["b"][0].is_null() && v["b"][1].is_null());
        assert_eq!(v["c"], "NaN \" Infinity");
    }

    #[test]
    fn names_and_tags() {
        assert_eq!(
            file_stem("Anima/anima-base-1-masterpiece-v51.safetensors"),
            "anima-base-1-masterpiece-v51"
        );
        assert_eq!(file_stem("sub\\model.gguf"), "model");
        let g = Generation {
            checkpoint: Some("SDXL/foo.safetensors".into()),
            loras: vec![("a/b.safetensors".into(), 1.0)],
            sampler: Some("euler".into()),
            positive: Some("x, @art/ist, y".into()),
            ..Generation::default()
        };
        let tags: Vec<String> = tags(&g).iter().map(|t| t.join("/")).collect();
        assert_eq!(
            tags,
            [
                "ComfyUI/Checkpoint/foo",
                "ComfyUI/LoRA/b",
                "ComfyUI/Sampler/euler",
                "ComfyUI/Artist/art-ist"
            ]
        );
    }

    #[test]
    fn deduplicates_non_adjacent_tags_and_subjects() {
        let g = Generation {
            checkpoint: Some("models/same.safetensors".into()),
            loras: vec![
                ("dir1/dup.safetensors".into(), 0.5),
                ("dir2/other.safetensors".into(), 0.8),
                ("dir3/dup.safetensors".into(), 1.0),
            ],
            positive: Some("@same, @other".into()),
            ..Generation::default()
        };
        let tag_list = tags(&g);
        let joined: Vec<String> = tag_list.iter().map(|t| t.join("/")).collect();
        assert_eq!(
            joined,
            [
                "ComfyUI/Checkpoint/same",
                "ComfyUI/LoRA/dup",
                "ComfyUI/LoRA/other",
                "ComfyUI/Artist/same",
                "ComfyUI/Artist/other",
            ]
        );
        let xmp = xmp::packet(&g, &tag_list);
        let subjects = xmp
            .split("<dc:subject>")
            .nth(1)
            .unwrap()
            .split("</dc:subject>")
            .next()
            .unwrap();
        assert_eq!(subjects.matches("<rdf:li>same</rdf:li>").count(), 1);
        assert_eq!(subjects.matches("<rdf:li>dup</rdf:li>").count(), 1);
        assert_eq!(subjects.matches("<rdf:li>other</rdf:li>").count(), 1);
    }

    #[test]
    fn keeps_the_json_where_the_frontend_finds_it() {
        let prompt = r#"{"1": {"class_type": "KSampler", "inputs": {"seed": 1, "model": ["2", 0], "positive": ["3", 0]}},
            "2": {"class_type": "CheckpointLoaderSimple", "inputs": {"ckpt_name": "m.safetensors"}},
            "3": {"class_type": "CLIPTextEncode", "inputs": {"text": "a cat, café"}}}"#;
        let created = Timestamp::parse("2026-12-18T21:21:23-03:00");
        let m = metadata(Some(prompt), Some("{}"), None, created.as_ref());
        assert_eq!(&m.exif[..4], &[0; 4]);
        let tiff = &m.exif[4..];
        let ifd0 = exif::tests::read_ifd(tiff, 8);
        let ascii = |tag: u16| {
            let e = ifd0.iter().find(|e| e.0 == tag).unwrap();
            assert_eq!(e.1, 2);
            String::from_utf8(e.3[..e.3.len() - 1].to_vec()).unwrap()
        };
        assert_eq!(ascii(PROMPT_TAG), format!("prompt:{prompt}"));
        assert_eq!(ascii(WORKFLOW_TAG), "workflow:{}");
        assert_eq!(ascii(0x010e), "a cat, café");
        assert_eq!(ascii(0x010f), "ComfyUI");
        assert_eq!(ascii(0x0110), "m");
        let xmp = String::from_utf8(m.xmp).unwrap();
        assert!(xmp.contains("<rdf:li>ComfyUI/Checkpoint/m</rdf:li>"));
        assert!(xmp.contains("<rdf:li>ComfyUI|Checkpoint|m</rdf:li>"));
    }
}
