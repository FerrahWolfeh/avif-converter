//! What is inside an AVIF: how it's coded, its metadata and its boxes.

use std::fmt::Write as _;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use avif_converter::comfy::{self, Generation};
use bytesize::ByteSize;
use clap::{Args, ValueEnum};
use color_eyre::eyre::{bail, eyre, Result};
use serde_json::{json, Value};

use crate::encoders::avif::encode::GridMode;
use crate::exif::comfy_json;
use crate::isobmff::{self, BoxNode, Metadata, ParsedAvif, Transform};

#[derive(Args, Debug, Clone)]
pub struct Inspect {
    /// AVIF files.
    #[clap(value_name = "FILE", required = true)]
    pub files: Vec<PathBuf>,

    /// Show the file's boxes too.
    #[clap(long)]
    pub boxes: bool,

    /// Print one JSON object per line for each file.
    #[clap(long)]
    pub json: bool,

    /// Write only this part of the file to stdout, as it is stored. One file
    /// only.
    #[clap(long, value_name = "PART", conflicts_with_all = ["boxes", "json"])]
    pub extract: Option<Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Part {
    /// ComfyUI's workflow, which its editor opens.
    Workflow,
    /// The graph ComfyUI ran.
    Prompt,
    /// Exif, as TIFF data.
    Exif,
    Xmp,
    /// The ICC profile.
    Icc,
}

impl super::RunCmd for Inspect {
    fn run(self) -> Result<()> {
        if let Some(part) = self.extract {
            let [file] = &self.files[..] else {
                bail!("--extract takes one file, not {}", self.files.len());
            };
            let data = Report::read(file)
                .and_then(|r| r.part(part))
                .map_err(|e| eyre!("{}: {e}", file.display()))?;
            if matches!(part, Part::Exif | Part::Icc) && io::stdout().is_terminal() {
                bail!("not writing binary data to a terminal; redirect it to a file");
            }
            return print(&data);
        }

        let mut failed = 0;
        for (i, file) in self.files.iter().enumerate() {
            match Report::read(file) {
                Ok(report) if self.json => {
                    let mut line = report.json(self.boxes).to_string();
                    line.push('\n');
                    print(line.as_bytes())?;
                }
                Ok(report) => {
                    let gap = if i > 0 { "\n" } else { "" };
                    print(format!("{gap}{}", report.text(self.boxes)).as_bytes())?;
                }
                Err(e) => {
                    failed += 1;
                    eprintln!("  x {}: {e}", file.display());
                }
            }
        }
        if failed > 0 {
            bail!("{failed} of {} file(s) failed", self.files.len());
        }
        Ok(())
    }
}

/// To stdout. A reader that went away (`| head`) isn't an error.
fn print(data: &[u8]) -> Result<()> {
    let mut out = io::stdout().lock();
    match out.write_all(data).and_then(|()| out.flush()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

struct Report {
    path: PathBuf,
    size: usize,
    parsed: ParsedAvif,
    metadata: Metadata,
    /// Bytes of AV1 data.
    color_bytes: usize,
    alpha_bytes: usize,
    grid: (u32, u32),
    prompt: Option<String>,
    workflow: Option<String>,
    /// The JSON is where older versions put it.
    old_layout: bool,
    generation: Generation,
}

impl Report {
    fn read(path: &Path) -> Result<Self> {
        Self::new(path, &std::fs::read(path)?)
    }

    fn new(path: &Path, data: &[u8]) -> Result<Self> {
        let parsed = isobmff::parse_bytes(data).map_err(|e| eyre!(e))?;
        let coded = isobmff::coded_images(data).map_err(|e| eyre!(e))?;
        let bytes = |i: &isobmff::CodedImage| i.tiles.iter().map(|t| t.len()).sum();
        let metadata = isobmff::metadata(data);

        let exif = exif::Reader::new().read_raw(metadata.exif.clone()).ok();
        let find = |prefix| exif.as_ref().and_then(|e| comfy_json(e, prefix));
        let (prompt, workflow) = (find("prompt:"), find("workflow:"));
        let in_place = exif.as_ref().is_some_and(|e| {
            e.fields()
                .any(|f| [comfy::PROMPT_TAG, comfy::WORKFLOW_TAG].contains(&f.tag.number()))
        });
        let generation = prompt
            .as_deref()
            .and_then(comfy::parse_json)
            .map(|p| Generation::from_prompt(&p, None))
            .unwrap_or_default();
        Ok(Self {
            path: path.to_path_buf(),
            size: data.len(),
            color_bytes: bytes(&coded.color),
            alpha_bytes: coded.alpha.as_ref().map_or(0, bytes),
            grid: coded.color.grid,
            old_layout: (prompt.is_some() || workflow.is_some()) && !in_place,
            parsed,
            metadata,
            prompt,
            workflow,
            generation,
        })
    }

    fn part(self, part: Part) -> Result<Vec<u8>> {
        let (name, data) = match part {
            Part::Workflow => ("workflow", self.workflow.unwrap_or_default().into_bytes()),
            Part::Prompt => ("prompt", self.prompt.unwrap_or_default().into_bytes()),
            Part::Exif => ("Exif", self.metadata.exif),
            Part::Xmp => ("XMP", self.metadata.xmp),
            Part::Icc => ("ICC profile", self.metadata.icc),
        };
        if data.is_empty() {
            bail!("no {name} in this file");
        }
        Ok(data)
    }

    /// Bytes that aren't pictures: metadata and the container.
    fn other_bytes(&self) -> usize {
        self.size
            .saturating_sub(self.color_bytes + self.alpha_bytes)
    }

    fn bits_per_pixel(&self) -> f64 {
        let p = &self.parsed.props;
        let pixels = f64::from(p.width) * f64::from(p.height);
        self.color_bytes as f64 * 8. / pixels.max(1.)
    }

    /// One AV1 image of a size that phones may refuse.
    fn too_big_for_phones(&self) -> bool {
        let p = &self.parsed.props;
        self.grid == (1, 1) && GridMode::needs_grid(p.width as usize, p.height as usize)
    }

    /// Exif tags worth showing: without ComfyUI's JSON.
    fn exif_tags(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parsed
            .exif_tags
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .filter(|(_, v)| {
                let v = v.trim_start_matches('"').to_ascii_lowercase();
                !v.starts_with("prompt:") && !v.starts_with("workflow:")
            })
    }

    fn text(&self, boxes: bool) -> String {
        let mut out = String::new();
        let mut line = |name: &str, value: String| {
            let _ = writeln!(out, "  {name:<12} {}", one_line(&value));
        };
        let p = &self.parsed.props;

        let megapixels = f64::from(p.width) * f64::from(p.height) / 1e6;
        line(
            "Image",
            format!("{}×{} ({megapixels:.1} MP)", p.width, p.height),
        );
        for t in &self.metadata.transforms {
            line("", format!("shown {}", describe(*t)));
        }
        let mut coding = vec![];
        coding.extend(p.bit_depth.map(|d| format!("{d}-bit")));
        coding.push(p.subsampling().to_owned());
        if let (Some(profile), Some(level)) = (p.profile, p.level) {
            coding.push(format!(
                "AV1 profile {profile}, level {}",
                level_name(level)
            ));
        }
        line("Coding", coding.join(", "));
        if self.grid != (1, 1) {
            let (cols, rows) = self.grid;
            let tile = p
                .tile_size
                .map_or(String::new(), |(w, h)| format!(" of {w}×{h}"));
            line("Grid", format!("{cols}×{rows} tiles{tile}"));
        }
        let mut color = vec![];
        if !self.metadata.icc.is_empty() {
            let name = profile_name(&self.metadata.icc).unwrap_or_else(|| "unnamed".into());
            color.push(format!("ICC profile \"{name}\""));
        } else if p.primaries.is_some() {
            color.push(format!("{}, {}", p.primaries_name(), p.transfer_name()));
        }
        if p.matrix.is_some() {
            color.push(format!("matrix {}", p.matrix_name()));
        }
        match p.full_range {
            Some(true) => color.push("full range".into()),
            Some(false) => color.push("limited range".into()),
            None => {}
        }
        if color.is_empty() {
            color.push("not named".into());
        }
        line("Colour", color.join(", "));

        let size = |n: usize| ByteSize::b(n as u64).to_string();
        let mut sizes = vec![format!(
            "colour {} ({:.2} bits per pixel)",
            size(self.color_bytes),
            self.bits_per_pixel()
        )];
        if p.has_alpha {
            sizes.push(format!("alpha {}", size(self.alpha_bytes)));
        }
        sizes.push(format!("everything else {}", size(self.other_bytes())));
        line("Size", sizes.join(", "));
        if self.too_big_for_phones() {
            line(
                "Note",
                "one AV1 image this big may not open on phones; re-encoding with \
                 --grid auto splits it"
                    .into(),
            );
        }

        let g = &self.generation;
        let json: Vec<_> = [("prompt", &self.prompt), ("workflow", &self.workflow)]
            .iter()
            .filter_map(|(name, j)| Some(format!("{name} {}", size(j.as_ref()?.len()))))
            .collect();
        if !json.is_empty() {
            line("ComfyUI", json.join(", "));
            if self.old_layout {
                line("", "stored the old way; `retag` updates it".into());
            }
            for (name, value) in generation_fields(g) {
                line(&format!("  {name}"), value);
            }
        }

        let tags: Vec<_> = self.exif_tags().collect();
        if !tags.is_empty() {
            line("Exif", size(self.metadata.exif.len()));
            for (k, v) in tags {
                let _ = writeln!(out, "    {k}: {}", shorten(&one_line(v), 100));
            }
        }
        if !self.metadata.xmp.is_empty() {
            let _ = writeln!(out, "  {:<12} {}", "XMP", size(self.metadata.xmp.len()));
        }
        if boxes {
            let _ = writeln!(out, "  Boxes");
            write_boxes(&mut out, &self.parsed.root_boxes, 2);
        }
        let name = one_line(&self.path.display().to_string());
        format!("{name}  {}\n{out}", size(self.size))
    }

    fn json(&self, boxes: bool) -> Value {
        let p = &self.parsed.props;
        let g = &self.generation;
        let icc = (!self.metadata.icc.is_empty()).then(|| {
            json!({
                "name": profile_name(&self.metadata.icc),
                "size": self.metadata.icc.len(),
            })
        });
        let comfy = (self.prompt.is_some() || self.workflow.is_some()).then(|| {
            json!({
                "has_prompt": self.prompt.is_some(),
                "has_workflow": self.workflow.is_some(),
                "old_layout": self.old_layout,
                "positive": g.positive,
                "negative": g.negative,
                "checkpoint": g.checkpoint,
                "loras": g.loras.iter()
                    .map(|(name, strength)| json!({ "name": name, "strength": strength }))
                    .collect::<Vec<_>>(),
                "sampler": g.sampler,
                "scheduler": g.scheduler,
                "steps": g.steps,
                "cfg": g.cfg,
                "seed": g.seed,
                "denoise": g.denoise,
            })
        });
        let exif: serde_json::Map<_, _> = self
            .exif_tags()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        let mut out = json!({
            "file": self.path.to_string_lossy(),
            "size": self.size,
            "width": p.width,
            "height": p.height,
            "transforms": self.metadata.transforms.iter().map(|t| describe(*t)).collect::<Vec<_>>(),
            "bit_depth": p.bit_depth,
            "subsampling": p.subsampling(),
            "profile": p.profile,
            "level": p.level.map(level_name),
            "grid": (self.grid != (1, 1)).then(|| json!({
                "columns": self.grid.0,
                "rows": self.grid.1,
                "tile_width": p.tile_size.map(|t| t.0),
                "tile_height": p.tile_size.map(|t| t.1),
            })),
            "primaries": p.primaries,
            "transfer": p.transfer,
            "matrix": p.matrix,
            "full_range": p.full_range,
            "icc": icc,
            "alpha": p.has_alpha,
            "color_size": self.color_bytes,
            "alpha_size": self.alpha_bytes,
            "bits_per_pixel": self.bits_per_pixel(),
            "may_fail_on_phones": self.too_big_for_phones(),
            "exif": exif,
            "xmp_size": self.metadata.xmp.len(),
            "comfyui": comfy,
        });
        if boxes {
            out["boxes"] = boxes_json(&self.parsed.root_boxes);
        }
        out
    }
}

/// The settings the graph told, ready to show.
fn generation_fields(g: &Generation) -> Vec<(&'static str, String)> {
    let mut out = vec![];
    let mut add = |name, value: Option<String>| out.extend(value.map(|v| (name, v)));
    add("Checkpoint", g.checkpoint.clone());
    for (name, strength) in &g.loras {
        add("LoRA", Some(format!("{name} ({strength})")));
    }
    let sampler: Vec<_> = [
        g.sampler.clone(),
        g.scheduler.clone(),
        g.steps.map(|s| format!("{s} steps")),
        g.cfg.map(|c| format!("CFG {c}")),
        g.denoise
            .filter(|&d| d != 1.)
            .map(|d| format!("denoise {d}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    add("Sampler", (!sampler.is_empty()).then(|| sampler.join(", ")));
    add("Seed", g.seed.map(|s| s.to_string()));
    add("Positive", g.positive.clone());
    add("Negative", g.negative.clone().filter(|n| !n.is_empty()));
    out
}

fn describe(t: Transform) -> String {
    match t {
        Transform::Rotate(turns) => format!("turned {}° anticlockwise", u32::from(turns) * 90),
        Transform::FlipVertical => "flipped top to bottom".into(),
        Transform::FlipHorizontal => "flipped left to right".into(),
    }
}

/// `seq_level_idx` as the spec names levels.
fn level_name(index: u8) -> String {
    match index {
        31 => "unlimited".into(),
        i => format!("{}.{}", 2 + (i >> 2), i & 3),
    }
}

/// Metadata may hold anything: no line breaks or terminal escapes.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The profile's description: a `desc` tag, ASCII in version 2 profiles and
/// UTF-16 in version 4 ones.
fn profile_name(icc: &[u8]) -> Option<String> {
    let u32_at = |at: usize| {
        let bytes = icc.get(at..at.checked_add(4)?)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?) as usize)
    };
    let tag = (0..u32_at(128)?.min(100))
        .map(|i| 132 + i * 12)
        .find(|&at| icc.get(at..at + 4) == Some(b"desc"))?;
    let start = u32_at(tag + 4)?;
    let data = icc.get(start..start.checked_add(u32_at(tag + 8)?)?)?;
    let name = match data.get(..4)? {
        b"desc" => {
            let len = u32_at(start + 8)?;
            String::from_utf8_lossy(data.get(12..12usize.checked_add(len)?)?).into_owned()
        }
        b"mluc" => {
            // The first language there is.
            let (len, at) = (u32_at(start + 20)?, u32_at(start + 24)?);
            let text = data.get(at..at.checked_add(len)?)?;
            let units = text.as_chunks::<2>().0.iter();
            String::from_utf16_lossy(&units.map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>())
        }
        _ => return None,
    };
    let name = name.trim_end_matches('\0').trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn write_boxes(out: &mut String, boxes: &[BoxNode], depth: usize) {
    for b in boxes {
        let name = String::from_utf8_lossy(&b.fourcc);
        let line = format!(
            "{}{name}  {} at {}  {}",
            "  ".repeat(depth),
            ByteSize::b(b.size as u64),
            b.offset,
            b.detail.summary()
        );
        let indent = "  ".repeat(depth);
        let _ = writeln!(out, "{indent}{}", one_line(line.trim()));
        write_boxes(out, &b.children, depth + 1);
    }
}

fn boxes_json(boxes: &[BoxNode]) -> Value {
    boxes
        .iter()
        .map(|b| {
            json!({
                "type": String::from_utf8_lossy(&b.fourcc),
                "offset": b.offset,
                "size": b.size,
                "summary": b.detail.summary(),
                "children": boxes_json(&b.children),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoders::avif::encode::Encoder;

    fn encode(encoder: Encoder, w: usize, h: usize, alpha: u8) -> Report {
        let pixels = vec![rgb::RGBA::new(90u8, 20, 200, alpha); w * h];
        let file = encoder
            .with_speed(10)
            .encode_rgba(imgref::Img::new(&pixels[..], w, h))
            .unwrap()
            .avif_file;
        Report::new(Path::new("a.avif"), &file).unwrap()
    }

    #[test]
    fn reports_a_comfyui_image() {
        let prompt = r#"{"1":{"class_type":"KSampler","inputs":{"seed":42,"steps":30,"cfg":4.5,
            "sampler_name":"euler","scheduler":"simple","denoise":1.0,"positive":["2",0]}},
            "2":{"class_type":"CLIPTextEncode","inputs":{"text":"a stoat\u001b[31m,\nsnow"}},
            "3":{"class_type":"SaveImage","inputs":{"images":["1",0]}}}"#;
        let workflow = r#"{"nodes":[]}"#;
        let m = comfy::metadata(Some(prompt), Some(workflow), None, None);
        let encoder = Encoder::new()
            .with_exif_data(m.exif)
            .with_xmp_data(m.xmp)
            .with_grid(GridMode::MaxTile(512));
        let report = encode(encoder, 600, 80, 128);
        let text = report.text(true);
        for part in [
            "600×80",
            "10-bit",
            "2×1 tiles",
            "alpha",
            "42",
            "euler, simple, 30 steps",
            "ftyp",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // Neither the raw JSON nor escapes from the metadata.
        assert!(!text.contains("class_type") && !text.contains('\u{1b}'));
        assert!(!text.contains("retag"));

        let json = report.json(false);
        assert_eq!(json["comfyui"]["seed"], 42);
        assert_eq!(json["grid"]["columns"], 2);
        assert_eq!(json["alpha"], true);
        let comment = json["exif"]["UserComment"].as_str().unwrap();
        assert!(comment.contains("Seed: 42"), "{comment}");
        assert!(json.get("boxes").is_none());
        assert_eq!(report.part(Part::Workflow).unwrap(), workflow.as_bytes());
    }

    #[test]
    fn plain_images_have_little_to_say() {
        let report = encode(Encoder::new(), 64, 48, 255);
        assert!(!report.text(false).contains("ComfyUI"));
        assert_eq!(report.json(false)["comfyui"], Value::Null);
        assert!(report.part(Part::Icc).is_err());
    }

    #[test]
    fn reads_names_of_profiles_and_levels() {
        let avif = include_bytes!("../../testdata/turned.avif");
        let report = Report::new(Path::new("a.avif"), avif).unwrap();
        assert_eq!(profile_name(&report.metadata.icc).unwrap(), "sRGB built-in");
        assert!(report.text(false).contains("anticlockwise"));
        for len in 0..report.metadata.icc.len() {
            let _ = profile_name(&report.metadata.icc[..len]);
        }
        assert_eq!(
            (level_name(0), level_name(13)),
            ("2.0".into(), "5.1".into())
        );
    }
}
