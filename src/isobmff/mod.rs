pub mod exif_reader;
pub mod rewrite;

use std::borrow::Cow;
use std::path::Path;

// Reuse the already-defined color space enums from the write side.
use crate::encoders::avif::format::constants::{
    ColorPrimaries, MatrixCoefficients, TransferCharacteristics,
};

// ─── Public types ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct BoxNode {
    /// 4CC tag, e.g. *b"ftyp"
    pub fourcc: [u8; 4],
    /// Byte offset of this box in the file (start of size field).
    pub offset: usize,
    /// Total box size including header.
    pub size: usize,
    /// Recursively parsed children (empty for leaf boxes).
    pub children: Vec<BoxNode>,
    /// Parsed content for known leaf boxes.
    pub detail: BoxDetail,
}

#[derive(Debug, Clone)]
pub enum BoxDetail {
    Ftyp {
        major_brand: [u8; 4],
        compatible: Vec<[u8; 4]>,
    },
    Ispe {
        width: u32,
        height: u32,
    },
    Av1C {
        seq_profile: u8,
        seq_level: u8,
        high_bitdepth: bool,
        twelve_bit: bool,
        monochrome: bool,
        sub_x: bool,
        sub_y: bool,
    },
    Colr {
        primaries: u16,
        transfer: u16,
        matrix: u16,
        full_range: bool,
    },
    /// `colr` with an ICC profile.
    Icc {
        profile: Vec<u8>,
    },
    /// Rotation, in quarter turns anticlockwise.
    Irot {
        turns: u8,
    },
    /// Mirroring: 0 swaps top and bottom, 1 left and right.
    Imir {
        axis: u8,
    },
    Pixi {
        channels: u8,
        /// Bit depth of the first channel.
        depth: u8,
    },
    AuxC {
        urn: String,
    },
    Infe {
        id: u32,
        item_type: [u8; 4],
        /// A `mime` item holding a plain XMP packet.
        xmp: bool,
    },
    Pitm {
        primary_id: u32,
    },
    Iloc {
        items: Vec<IlocItem>,
    },
    Ipma {
        entries: Vec<IpmaEntry>,
    },
    Iref {
        refs: Vec<ItemRef>,
    },
    Unknown,
}

impl BoxDetail {
    /// The box's content in a few words; empty for boxes not parsed.
    pub fn summary(&self) -> String {
        match self {
            BoxDetail::Ftyp { major_brand, .. } => {
                format!(
                    "brand={}",
                    std::str::from_utf8(major_brand).unwrap_or("????")
                )
            }
            BoxDetail::Ispe { width, height } => format!("{width}×{height}"),
            BoxDetail::Av1C {
                seq_profile,
                high_bitdepth,
                twelve_bit,
                ..
            } => {
                let bits = if *twelve_bit {
                    12
                } else if *high_bitdepth {
                    10
                } else {
                    8
                };
                format!("profile={seq_profile} {bits}-bit")
            }
            BoxDetail::Colr {
                primaries,
                transfer,
                ..
            } => {
                format!("nclx p={primaries} t={transfer}")
            }
            BoxDetail::Pixi { depth, channels } => format!("{channels}ch {depth}bit"),
            BoxDetail::Icc { profile } => format!("ICC {} bytes", profile.len()),
            BoxDetail::Irot { turns } => format!("{}° anticlockwise", u32::from(*turns) * 90),
            BoxDetail::Imir { axis: 0 } => "top ↔ bottom".to_owned(),
            BoxDetail::Imir { .. } => "left ↔ right".to_owned(),
            BoxDetail::Infe { id, item_type, .. } => {
                let t = std::str::from_utf8(item_type).unwrap_or("????");
                format!("id={id} type={t}")
            }
            BoxDetail::Pitm { primary_id } => format!("item={primary_id}"),
            BoxDetail::Iloc { items } => format!("{} item(s)", items.len()),
            BoxDetail::Ipma { entries } => format!("{} item(s)", entries.len()),
            BoxDetail::Iref { refs } => refs
                .iter()
                .map(|r| format!("{} {}→{:?}", fourcc_str(&r.kind), r.from, r.to))
                .collect::<Vec<_>>()
                .join(" "),
            BoxDetail::AuxC { urn } => urn.rsplit(':').next().unwrap_or_default().to_owned(),
            BoxDetail::Unknown => String::new(),
        }
    }
}

pub fn fourcc_str(f: &[u8; 4]) -> &str {
    std::str::from_utf8(f).unwrap_or("????")
}

#[derive(Debug, Clone)]
pub struct IlocItem {
    pub item_id: u32,
    /// 0 = file offsets, 1 = offsets into `idat`, 2 = item offsets.
    pub construction_method: u8,
    /// `(offset, length)` with `base_offset` already added.
    pub extents: Vec<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct IpmaEntry {
    pub item_id: u32,
    /// `(1-based index into ipco, essential)`; index 0 means "no property".
    pub props: Vec<(u16, bool)>,
}

#[derive(Debug, Clone)]
pub struct ItemRef {
    /// Reference type, e.g. `auxl`, `thmb`, `cdsc`.
    pub kind: [u8; 4],
    pub from: u32,
    pub to: Vec<u32>,
}

/// Top-level result of parsing an AVIF file.
#[derive(Debug, Default)]
pub struct ParsedAvif {
    pub root_boxes: Vec<BoxNode>,
    /// Properties of the primary item (resolved through `pitm` → `ipma` → `ipco`).
    pub props: ImageProps,
    /// EXIF tag/value pairs, empty if no EXIF present.
    pub exif_tags: Vec<(String, String)>,
}

#[derive(Debug, Default, Clone)]
pub struct ImageProps {
    pub width: u32,
    pub height: u32,
    pub bit_depth: Option<u8>,
    /// AV1 profile and `seq_level_idx`.
    pub profile: Option<u8>,
    pub level: Option<u8>,
    /// Of a `grid`'s tiles.
    pub tile_size: Option<(u32, u32)>,
    pub monochrome: bool,
    /// Chroma subsampling from `av1C`; `None` if there was no `av1C`.
    pub subsampling_xy: Option<(bool, bool)>,
    pub primaries: Option<u16>,
    pub transfer: Option<u16>,
    pub matrix: Option<u16>,
    pub full_range: Option<bool>,
    pub has_alpha: bool,
}

/// The coded data of an image item: one AV1 payload, or a `grid` of them.
#[derive(Debug)]
pub struct CodedImage<'a> {
    /// Size of the whole image (the grid's output size).
    pub width: u32,
    pub height: u32,
    /// `(columns, rows)`; `(1, 1)` for a plain `av01` item.
    pub grid: (u32, u32),
    /// AV1 payloads in row-major order.
    pub tiles: Vec<Cow<'a, [u8]>>,
}

/// The primary image of an AVIF and its alpha, ready for an AV1 decoder.
#[derive(Debug)]
pub struct CodedAvif<'a> {
    pub color: CodedImage<'a>,
    pub alpha: Option<CodedImage<'a>>,
}

/// `auxC` types that mark an auxiliary image as alpha (AVIF and HEIF).
const ALPHA_URNS: [&str; 2] = [
    "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
    "urn:mpeg:hevc:2015:auxid:1",
];

impl ImageProps {
    pub fn subsampling(&self) -> &'static str {
        if self.monochrome {
            return "YUV 4:0:0 (mono)";
        }
        match self.subsampling_xy {
            Some((true, true)) => "YUV 4:2:0",
            Some((true, false)) => "YUV 4:2:2",
            Some((false, false)) => "YUV 4:4:4",
            Some((false, true)) => "invalid (y without x)",
            None => "unknown",
        }
    }

    pub fn primaries_name(&self) -> &'static str {
        match self
            .primaries
            .and_then(|v| ColorPrimaries::try_from(v).ok())
        {
            Some(ColorPrimaries::Bt709) => "BT.709 / sRGB",
            Some(ColorPrimaries::Bt601) => "BT.601",
            Some(ColorPrimaries::Bt2020) => "BT.2020",
            Some(ColorPrimaries::DciP3) => "DCI-P3",
            Some(ColorPrimaries::DisplayP3) => "Display P3",
            Some(ColorPrimaries::Unspecified) => "Unspecified",
            None if self.primaries.is_none() => "Unspecified",
            _ => "Other",
        }
    }

    pub fn transfer_name(&self) -> &'static str {
        match self
            .transfer
            .and_then(|v| TransferCharacteristics::try_from(v).ok())
        {
            Some(TransferCharacteristics::Bt709) => "BT.709",
            Some(TransferCharacteristics::Srgb) => "sRGB",
            Some(TransferCharacteristics::Linear) => "Linear",
            Some(TransferCharacteristics::Smpte2084) => "PQ (HDR)",
            Some(TransferCharacteristics::Hlg) => "HLG (HDR)",
            Some(TransferCharacteristics::Bt2020_10) => "BT.2020 10-bit",
            Some(TransferCharacteristics::Bt2020_12) => "BT.2020 12-bit",
            Some(TransferCharacteristics::Unspecified) => "Unspecified",
            None if self.transfer.is_none() => "Unspecified",
            _ => "Other",
        }
    }

    pub fn matrix_name(&self) -> &'static str {
        match self
            .matrix
            .and_then(|v| MatrixCoefficients::try_from(v).ok())
        {
            Some(MatrixCoefficients::Rgb) => "GBR / Identity",
            Some(MatrixCoefficients::Bt709) => "BT.709",
            Some(MatrixCoefficients::Bt601) => "BT.601",
            Some(MatrixCoefficients::Ycgco) => "YCgCo",
            Some(MatrixCoefficients::Bt2020Ncl) => "BT.2020 NCL",
            Some(MatrixCoefficients::Bt2020Cl) => "BT.2020 CL",
            Some(MatrixCoefficients::Unspecified) => "Unspecified",
            None if self.matrix.is_none() => "Unspecified",
            _ => "Other",
        }
    }
}

// ─── Parser entry points ─────────────────────────────────────────────────────

pub fn parse_file(path: &Path) -> Result<ParsedAvif, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    parse_bytes(&data)
}

pub fn parse_bytes(data: &[u8]) -> Result<ParsedAvif, String> {
    let root_boxes = walk_box_list(data, 0, data.len());
    if root_boxes.first().map(|b| &b.fourcc) != Some(b"ftyp") {
        return Err("not an ISO BMFF file (no ftyp box at the start)".into());
    }

    let mut props = ImageProps::default();
    let mut exif_tags = Vec::new();
    if let Some(meta) = root_boxes.iter().find(|n| &n.fourcc == b"meta") {
        let items = MetaItems::collect(meta);
        if let Some(primary) = items.primary() {
            props = items.props_of(primary);
            props.has_alpha = items.alpha_of(primary).is_some();
            // A grid has no av1C of its own; its tiles say how they're coded.
            if props.bit_depth.is_none() {
                if let Some(&tile) = items.tiles_of(primary).and_then(|t| t.first()) {
                    let tile = items.props_of(tile);
                    props.bit_depth = tile.bit_depth;
                    props.profile = tile.profile;
                    props.level = tile.level;
                    props.tile_size = Some((tile.width, tile.height));
                    props.monochrome = tile.monochrome;
                    props.subsampling_xy = tile.subsampling_xy;
                }
            }
        }
        if let Some(raw) = items.exif_payload(data) {
            exif_tags = exif_reader::decode_exif(&raw).unwrap_or_default();
        }
    }

    Ok(ParsedAvif {
        root_boxes,
        props,
        exif_tags,
    })
}

/// Finds the AV1 data of the primary image (and its alpha) in an AVIF file.
pub fn coded_images(data: &[u8]) -> Result<CodedAvif<'_>, String> {
    let root_boxes = walk_box_list(data, 0, data.len());
    let meta = root_boxes
        .iter()
        .find(|n| &n.fourcc == b"meta")
        .ok_or("no meta box")?;
    let items = MetaItems::collect(meta);
    let primary = items.primary().ok_or("no primary item")?;
    Ok(CodedAvif {
        color: items.coded(primary, data)?,
        alpha: items
            .alpha_of(primary)
            .map(|id| items.coded(id, data))
            .transpose()?,
    })
}

/// The TIFF data of the file's Exif item, if it has one.
pub fn exif_tiff(data: &[u8]) -> Result<Option<Cow<'_, [u8]>>, String> {
    let root_boxes = walk_box_list(data, 0, data.len());
    let meta = root_boxes
        .iter()
        .find(|n| &n.fourcc == b"meta")
        .ok_or("not an AVIF (no meta box)")?;
    Ok(MetaItems::collect(meta).exif_payload(data))
}

/// One step of turning the coded picture into the one to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    /// Quarter turns anticlockwise.
    Rotate(u8),
    FlipVertical,
    FlipHorizontal,
}

/// What the file says about its primary image besides the coded pixels.
/// Missing or broken parts are empty.
#[derive(Debug, Default)]
pub struct Metadata {
    /// TIFF data.
    pub exif: Vec<u8>,
    pub xmp: Vec<u8>,
    pub icc: Vec<u8>,
    /// In the order to apply them.
    pub transforms: Vec<Transform>,
    /// `nclx` codes.
    pub primaries: Option<u16>,
    pub transfer: Option<u16>,
}

pub fn metadata(data: &[u8]) -> Metadata {
    let mut out = Metadata::default();
    let root_boxes = walk_box_list(data, 0, data.len());
    let Some(meta) = root_boxes.iter().find(|n| &n.fourcc == b"meta") else {
        return out;
    };
    let items = MetaItems::collect(meta);
    out.exif = items
        .exif_payload(data)
        .map(Cow::into_owned)
        .unwrap_or_default();
    out.xmp = items
        .xmp
        .and_then(|id| items.item_data(id, data).ok())
        .map(Cow::into_owned)
        .unwrap_or_default();
    for detail in items.primary().iter().flat_map(|&p| items.properties_of(p)) {
        match detail {
            BoxDetail::Icc { profile } => out.icc.clone_from(profile),
            BoxDetail::Irot { turns } => out.transforms.push(Transform::Rotate(*turns)),
            BoxDetail::Imir { axis: 0 } => out.transforms.push(Transform::FlipVertical),
            BoxDetail::Imir { .. } => out.transforms.push(Transform::FlipHorizontal),
            BoxDetail::Colr {
                primaries,
                transfer,
                ..
            } => (out.primaries, out.transfer) = (Some(*primaries), Some(*transfer)),
            _ => {}
        }
    }
    out
}

// ─── Box walking ─────────────────────────────────────────────────────────────

/// Boxes that contain children (container boxes).
fn is_container(fourcc: &[u8; 4]) -> bool {
    matches!(
        fourcc,
        b"meta" | b"iprp" | b"ipco" | b"iinf" | b"dinf" | b"stbl" | b"moof"
    )
}

/// Boxes that have version+flags as the first 4 bytes of their payload.
fn is_full_box(fourcc: &[u8; 4]) -> bool {
    matches!(
        fourcc,
        b"meta"
            | b"hdlr"
            | b"pitm"
            | b"iinf"
            | b"infe"
            | b"iref"
            | b"iloc"
            | b"ipma"
            | b"ispe"
            | b"pixi"
            | b"auxC"
    )
}

fn walk_box_list(data: &[u8], start: usize, end: usize) -> Vec<BoxNode> {
    let mut boxes = Vec::new();
    let mut pos = start;

    while pos + 8 <= end {
        let size_field = read_u32(data, pos) as usize;
        let fourcc: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap_or([b'?'; 4]);

        let (total_size, payload_start) = match size_field {
            0 => (end - pos, pos + 8), // extends to EOF
            1 => {
                // Extended 64-bit size.
                if pos + 16 > end {
                    break;
                }
                let ext = usize::try_from(read_u64(data, pos + 8)).unwrap_or(usize::MAX);
                (ext, pos + 16)
            }
            n => (n, pos + 8),
        };

        let box_end = match pos.checked_add(total_size) {
            Some(e) if e <= end && total_size >= payload_start - pos => e,
            _ => break,
        };

        // Full boxes: version+flags (4 bytes) come before the content.
        let full = is_full_box(&fourcc);
        let content_start = payload_start + if full { 4 } else { 0 };
        if content_start > box_end {
            break; // too small to hold its own header
        }
        let version = if full { data[payload_start] } else { 0 };
        let flags = if full {
            read_u32(data, payload_start) & 0x00ff_ffff
        } else {
            0
        };

        let children = if is_container(&fourcc) {
            // iinf has an entry count (u16, or u32 from version 1) before its children.
            let children_start = match &fourcc {
                b"iinf" if version == 0 => content_start + 2,
                b"iinf" => content_start + 4,
                _ => content_start,
            };
            walk_box_list(data, children_start.min(box_end), box_end)
        } else {
            Vec::new()
        };

        let payload = &data[content_start..box_end];
        let detail = parse_detail(&fourcc, version, flags, payload);

        boxes.push(BoxNode {
            fourcc,
            offset: pos,
            size: total_size,
            children,
            detail,
        });
        pos = box_end;
    }

    boxes
}

// ─── Detail parsers ──────────────────────────────────────────────────────────

/// `payload` starts after the header (and after version+flags for full boxes).
fn parse_detail(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> BoxDetail {
    detail_of(fourcc, version, flags, payload).unwrap_or(BoxDetail::Unknown)
}

/// `None` for unknown boxes and for known ones too short to parse.
fn detail_of(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Option<BoxDetail> {
    let mut r = Reader::new(payload);
    match fourcc {
        b"ftyp" => parse_ftyp(&mut r),
        b"ispe" => Some(BoxDetail::Ispe {
            width: r.u32()?,
            height: r.u32()?,
        }),
        b"av1C" => parse_av1c(&mut r),
        b"colr" => parse_colr(&mut r),
        b"pixi" => Some(BoxDetail::Pixi {
            channels: r.u8()?,
            depth: r.u8().unwrap_or(0),
        }),
        b"auxC" => {
            let urn = payload.split(|&b| b == 0).next().unwrap_or_default();
            Some(BoxDetail::AuxC {
                urn: String::from_utf8_lossy(urn).into_owned(),
            })
        }
        // Versions 0 and 1 carry no item_type; AVIF requires version >= 2.
        b"infe" if version >= 2 => {
            let id = r.id(version >= 3)?;
            r.skip(2)?; // item_protection_index
            let item_type = r.fourcc()?;
            // Name, content type, and an encoding if the data is compressed.
            let mut strings = r.take(r.remaining())?.split(|&b| b == 0).skip(1);
            let xmp = &item_type == b"mime"
                && strings.next() == Some(b"application/rdf+xml")
                && strings.next().is_none_or(<[u8]>::is_empty);
            Some(BoxDetail::Infe { id, item_type, xmp })
        }
        b"irot" => Some(BoxDetail::Irot { turns: r.u8()? & 3 }),
        b"imir" => Some(BoxDetail::Imir { axis: r.u8()? & 1 }),
        b"pitm" => Some(BoxDetail::Pitm {
            primary_id: r.id(version >= 1)?,
        }),
        b"iloc" => parse_iloc(&mut r, version),
        b"ipma" => parse_ipma(&mut r, version, flags),
        b"iref" => parse_iref(&mut r, version),
        _ => None,
    }
}

fn parse_ftyp(r: &mut Reader) -> Option<BoxDetail> {
    let major_brand = r.fourcc()?;
    r.skip(4)?; // minor_version
    let mut compatible = Vec::new();
    while let Some(b) = r.fourcc() {
        compatible.push(b);
    }
    Some(BoxDetail::Ftyp {
        major_brand,
        compatible,
    })
}

fn parse_av1c(r: &mut Reader) -> Option<BoxDetail> {
    // byte 0: marker+version; byte 1: profile<<5 | level; byte 2: tier and flags
    r.skip(1)?;
    let b1 = r.u8()?;
    let b2 = r.u8()?;
    Some(BoxDetail::Av1C {
        seq_profile: b1 >> 5,
        seq_level: b1 & 0x1f,
        high_bitdepth: b2 & 0x40 != 0,
        twelve_bit: b2 & 0x20 != 0,
        monochrome: b2 & 0x10 != 0,
        sub_x: b2 & 0x08 != 0,
        sub_y: b2 & 0x04 != 0,
    })
}

fn parse_colr(r: &mut Reader) -> Option<BoxDetail> {
    // colr is not a full box: colour_type, then the payload.
    match &r.fourcc()? {
        b"nclx" => {}
        b"prof" | b"rICC" => {
            return Some(BoxDetail::Icc {
                profile: r.take(r.remaining())?.to_vec(),
            })
        }
        _ => return None,
    }
    Some(BoxDetail::Colr {
        primaries: r.u16()?,
        transfer: r.u16()?,
        matrix: r.u16()?,
        full_range: r.u8()? & 0x80 != 0,
    })
}

fn parse_iloc(r: &mut Reader, version: u8) -> Option<BoxDetail> {
    if version > 2 {
        return None;
    }
    let sizes = r.u16()?;
    let offset_size = (sizes >> 12) as usize;
    let length_size = ((sizes >> 8) & 0xf) as usize;
    let base_offset_size = ((sizes >> 4) & 0xf) as usize;
    let index_size = if version >= 1 {
        (sizes & 0xf) as usize
    } else {
        0
    };

    let item_count = if version < 2 {
        r.u16()? as u32
    } else {
        r.u32()?
    };
    let mut items = Vec::new();
    for _ in 0..item_count {
        let item_id = r.id(version >= 2)?;
        let construction_method = if version >= 1 {
            (r.u16()? & 0xf) as u8
        } else {
            0
        };
        r.skip(2)?; // data_reference_index
        let base_offset = r.uint(base_offset_size)?;
        let extent_count = r.u16()?;
        let mut extents = Vec::new();
        for _ in 0..extent_count {
            r.uint(index_size)?; // extent_index
            let offset = r.uint(offset_size)?;
            let length = r.uint(length_size)?;
            extents.push((base_offset.saturating_add(offset), length));
        }
        items.push(IlocItem {
            item_id,
            construction_method,
            extents,
        });
    }
    Some(BoxDetail::Iloc { items })
}

fn parse_ipma(r: &mut Reader, version: u8, flags: u32) -> Option<BoxDetail> {
    let wide_index = flags & 1 != 0;
    let entry_count = r.u32()?;
    let mut entries = Vec::new();
    for _ in 0..entry_count {
        let item_id = r.id(version >= 1)?;
        let count = r.u8()?;
        let mut props = Vec::new();
        for _ in 0..count {
            let (essential, index) = if wide_index {
                let v = r.u16()?;
                (v & 0x8000 != 0, v & 0x7fff)
            } else {
                let v = r.u8()?;
                (v & 0x80 != 0, (v & 0x7f) as u16)
            };
            props.push((index, essential));
        }
        entries.push(IpmaEntry { item_id, props });
    }
    Some(BoxDetail::Ipma { entries })
}

/// `iref` holds plain (non-full) boxes whose id width depends on iref's version.
fn parse_iref(r: &mut Reader, version: u8) -> Option<BoxDetail> {
    let mut refs = Vec::new();
    while r.remaining() >= 8 {
        let size = r.u32()? as usize;
        let kind = r.fourcc()?;
        let mut inner = Reader::new(r.take(size.checked_sub(8)?)?);
        let from = inner.id(version >= 1)?;
        let count = inner.u16()?;
        let to = (0..count)
            .map(|_| inner.id(version >= 1))
            .collect::<Option<_>>()?;
        refs.push(ItemRef { kind, from, to });
    }
    Some(BoxDetail::Iref { refs })
}

// ─── Property extraction ──────────────────────────────────────────────────────

/// The parts of `meta` needed to resolve item properties.
#[derive(Default)]
struct MetaItems<'a> {
    primary: Option<u32>,
    /// `(item_id, item_type)` from `iinf`.
    infos: Vec<(u32, [u8; 4])>,
    /// The first XMP item.
    xmp: Option<u32>,
    locations: Vec<&'a IlocItem>,
    /// `ipco` children, indexed by `ipma` (1-based).
    properties: Vec<&'a BoxDetail>,
    associations: Vec<&'a IpmaEntry>,
    refs: Vec<&'a ItemRef>,
    /// Payload range of `idat`, for items stored with construction method 1.
    idat: Option<(usize, usize)>,
}

impl<'a> MetaItems<'a> {
    fn collect(meta: &'a BoxNode) -> Self {
        let mut m = Self::default();
        for child in &meta.children {
            match &child.detail {
                BoxDetail::Pitm { primary_id } => m.primary = Some(*primary_id),
                BoxDetail::Iloc { items } => m.locations.extend(items),
                BoxDetail::Iref { refs } => m.refs.extend(refs),
                _ => {}
            }
            match &child.fourcc {
                b"idat" => m.idat = Some((child.offset + 8, child.offset + child.size)),
                b"iinf" => {
                    for infe in &child.children {
                        if let BoxDetail::Infe { id, item_type, xmp } = &infe.detail {
                            m.infos.push((*id, *item_type));
                            if *xmp {
                                m.xmp.get_or_insert(*id);
                            }
                        }
                    }
                }
                b"iprp" => {
                    for c in &child.children {
                        match (&c.fourcc, &c.detail) {
                            (b"ipco", _) => {
                                m.properties = c.children.iter().map(|p| &p.detail).collect()
                            }
                            (_, BoxDetail::Ipma { entries }) => m.associations.extend(entries),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        m
    }

    /// `pitm`, or the first `av01` item if there is none.
    fn primary(&self) -> Option<u32> {
        self.primary.or_else(|| {
            self.infos
                .iter()
                .find(|(_, t)| t == b"av01")
                .map(|(id, _)| *id)
        })
    }

    fn properties_of(&self, item: u32) -> impl Iterator<Item = &'a BoxDetail> + '_ {
        self.associations
            .iter()
            .filter(move |e| e.item_id == item)
            .flat_map(|e| &e.props)
            .filter_map(move |&(index, _)| {
                self.properties
                    .get((index as usize).checked_sub(1)?)
                    .copied()
            })
    }

    fn props_of(&self, item: u32) -> ImageProps {
        let mut props = ImageProps::default();
        for detail in self.properties_of(item) {
            match *detail {
                BoxDetail::Ispe { width, height } => {
                    props.width = width;
                    props.height = height;
                }
                BoxDetail::Av1C {
                    seq_profile,
                    seq_level,
                    high_bitdepth,
                    twelve_bit,
                    monochrome,
                    sub_x,
                    sub_y,
                } => {
                    props.bit_depth = Some(match (twelve_bit, high_bitdepth) {
                        (true, _) => 12,
                        (false, true) => 10,
                        _ => 8,
                    });
                    props.profile = Some(seq_profile);
                    props.level = Some(seq_level);
                    props.monochrome = monochrome;
                    props.subsampling_xy = Some((sub_x, sub_y));
                }
                BoxDetail::Colr {
                    primaries,
                    transfer,
                    matrix,
                    full_range,
                } => {
                    props.primaries = Some(primaries);
                    props.transfer = Some(transfer);
                    props.matrix = Some(matrix);
                    props.full_range = Some(full_range);
                }
                _ => {}
            }
        }
        props
    }

    /// An item that is an `auxl` of `primary` and whose `auxC` says alpha.
    fn alpha_of(&self, primary: u32) -> Option<u32> {
        self.refs
            .iter()
            .filter(|r| &r.kind == b"auxl" && r.to.contains(&primary))
            .find(|r| {
                self.properties_of(r.from).any(
                    |d| matches!(d, BoxDetail::AuxC { urn } if ALPHA_URNS.contains(&urn.as_str())),
                )
            })
            .map(|r| r.from)
    }

    fn item_type(&self, item: u32) -> Option<[u8; 4]> {
        self.infos
            .iter()
            .find(|(id, _)| *id == item)
            .map(|(_, t)| *t)
    }

    /// The tiles of a `grid` item, in order (its `dimg` references).
    fn tiles_of(&self, item: u32) -> Option<&'a [u32]> {
        self.refs
            .iter()
            .find(|r| &r.kind == b"dimg" && r.from == item)
            .map(|r| r.to.as_slice())
    }

    /// An item's bytes, from the file (construction method 0) or from `idat`
    /// (1). Several extents are joined.
    fn item_data<'d>(&self, item: u32, data: &'d [u8]) -> Result<Cow<'d, [u8]>, String> {
        let loc = self
            .locations
            .iter()
            .find(|l| l.item_id == item)
            .ok_or(format!("item {item} has no location"))?;
        let (base, end) = match loc.construction_method {
            0 => (0, data.len()),
            1 => self
                .idat
                .ok_or(format!("item {item} is in a missing idat"))?,
            m => {
                return Err(format!(
                    "item {item}: construction method {m} not supported"
                ))
            }
        };
        let extent = |&(offset, len): &(usize, usize)| {
            let start = base.checked_add(offset)?;
            data.get(start..start.checked_add(len)?.min(end).max(start))
                .filter(|e| e.len() == len)
        };
        let mut extents = loc.extents.iter().map(extent);
        let truncated = || format!("item {item} lies outside the file");
        match loc.extents.len() {
            1 => Ok(Cow::Borrowed(
                extents.next().flatten().ok_or_else(truncated)?,
            )),
            _ => Ok(Cow::Owned(
                extents
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(truncated)?
                    .concat(),
            )),
        }
    }

    /// The AV1 payloads of an `av01` or `grid` item.
    fn coded<'d>(&self, item: u32, data: &'d [u8]) -> Result<CodedImage<'d>, String> {
        match &self
            .item_type(item)
            .ok_or(format!("item {item} has no type"))?
        {
            b"av01" => {
                let props = self.props_of(item);
                Ok(CodedImage {
                    width: props.width,
                    height: props.height,
                    grid: (1, 1),
                    tiles: vec![self.item_data(item, data)?],
                })
            }
            b"grid" => {
                let descriptor = self.item_data(item, data)?;
                let (cols, rows, width, height) =
                    parse_grid(&descriptor).ok_or(format!("item {item}: bad grid descriptor"))?;
                let ids = self.tiles_of(item).unwrap_or_default();
                if ids.len() != (cols * rows) as usize {
                    return Err(format!(
                        "grid {item} is {cols}×{rows} but has {} tiles",
                        ids.len()
                    ));
                }
                let tiles = ids
                    .iter()
                    .map(|&id| match self.item_type(id) {
                        Some(t) if &t == b"av01" => self.item_data(id, data),
                        _ => Err(format!("grid tile {id} is not an av01 item")),
                    })
                    .collect::<Result<_, _>>()?;
                Ok(CodedImage {
                    width,
                    height,
                    grid: (cols, rows),
                    tiles,
                })
            }
            t => Err(format!(
                "item type {:?} not supported",
                String::from_utf8_lossy(t)
            )),
        }
    }

    /// The TIFF data of the first `Exif` item.
    fn exif_payload<'d>(&self, data: &'d [u8]) -> Option<Cow<'d, [u8]>> {
        let (id, _) = self.infos.iter().find(|(_, t)| t == b"Exif")?;
        let item = self.item_data(*id, data).ok()?;
        // AVIF Exif item: a u32 offset to the TIFF header, counted after itself.
        let tiff_off = 4 + read_u32(&item, 0) as usize;
        match item {
            Cow::Borrowed(item) => item.get(tiff_off..).map(Cow::Borrowed),
            Cow::Owned(item) => item.get(tiff_off..).map(|t| Cow::Owned(t.to_vec())),
        }
    }
}

/// `ImageGrid` payload: `(columns, rows, output width, output height)`.
fn parse_grid(payload: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let mut r = Reader::new(payload);
    if r.u8()? != 0 {
        return None; // version
    }
    let wide = r.u8()? & 1 == 1;
    let rows = u32::from(r.u8()?) + 1;
    let cols = u32::from(r.u8()?) + 1;
    let size = if wide { 4 } else { 2 };
    let width = r.uint(size)? as u32;
    let height = r.uint(size)? as u32;
    Some((cols, rows, width, height))
}

// ─── Little helpers ───────────────────────────────────────────────────────────

/// Bounds-checked big-endian cursor: every read returns `None` past the end.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let bytes = self.data.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(bytes)
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }

    /// Unsigned integer of 0, 1, 2, 4 or 8 bytes (0 reads nothing and yields 0).
    fn uint(&mut self, size: usize) -> Option<usize> {
        if !matches!(size, 0 | 1 | 2 | 4 | 8) {
            return None;
        }
        let bytes = self.take(size)?;
        let v = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | b as u64);
        usize::try_from(v).ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.uint(1).map(|v| v as u8)
    }

    fn u16(&mut self) -> Option<u16> {
        self.uint(2).map(|v| v as u16)
    }

    fn u32(&mut self) -> Option<u32> {
        self.uint(4).map(|v| v as u32)
    }

    /// Item id: u32 when `wide`, u16 otherwise.
    fn id(&mut self, wide: bool) -> Option<u32> {
        if wide {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    fn fourcc(&mut self) -> Option<[u8; 4]> {
        self.take(4)?.try_into().ok()
    }
}

fn read_u32(data: &[u8], off: usize) -> u32 {
    Reader::new(data.get(off..).unwrap_or_default())
        .u32()
        .unwrap_or(0)
}

fn read_u64(data: &[u8], off: usize) -> u64 {
    Reader::new(data.get(off..).unwrap_or_default())
        .uint(8)
        .unwrap_or(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_file::ImageFile;

    /// Encodes a small RGBA image with our own encoder.
    fn encode_rgba(alpha: u8) -> Vec<u8> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("avif-isobmff-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("img.png");
        image::RgbaImage::from_fn(64, 48, |x, y| {
            image::Rgba([x as u8 * 4, y as u8 * 5, 90, alpha])
        })
        .save(&png)
        .unwrap();
        let mut file = ImageFile::new_from_path(&png).unwrap();
        let encoder = crate::encoders::avif::encode::Encoder::new()
            .with_quality(60.)
            .with_speed(10)
            .with_num_threads(1);
        file.convert_to_avif_stored(encoder, false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        file.encoded_data.clone()
    }

    #[test]
    fn resolves_primary_item_properties() {
        for alpha in [255, 128] {
            let parsed = parse_bytes(&encode_rgba(alpha)).unwrap();
            let p = &parsed.props;
            assert_eq!((p.width, p.height), (64, 48));
            assert_eq!(p.bit_depth, Some(10));
            // The alpha plane is 4:0:0; it must not leak into the colour props.
            assert_eq!(p.subsampling(), "YUV 4:4:4");
            assert_eq!(p.matrix_name(), "BT.601");
            assert_eq!(p.full_range, Some(true));
            assert_eq!(p.has_alpha, alpha != 255, "alpha = {alpha}");
        }
    }

    #[test]
    fn truncated_or_garbage_input_never_panics() {
        let data = encode_rgba(128);
        for len in 0..data.len() {
            let _ = parse_bytes(&data[..len]);
        }
        let mut corrupt = data.clone();
        for i in 0..corrupt.len() {
            let saved = corrupt[i];
            for v in [0x00, 0x01, 0x7f, 0xff] {
                corrupt[i] = v;
                let _ = parse_bytes(&corrupt);
            }
            corrupt[i] = saved;
        }
    }

    #[test]
    fn rejects_non_isobmff() {
        assert!(parse_bytes(b"\x89PNG\r\n\x1a\n0000000000000000").is_err());
    }
}
