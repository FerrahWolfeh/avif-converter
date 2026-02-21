pub mod exif_reader;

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

impl BoxNode {
    pub fn fourcc_str(&self) -> &str {
        std::str::from_utf8(&self.fourcc).unwrap_or("????")
    }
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
    Pixi {
        channels: u8,
        depth: u8,
    },
    Infe {
        id: u16,
        item_type: [u8; 4],
    },
    Pitm {
        primary_id: u16,
    },
    Iloc {
        items: Vec<IlocItem>,
    },
    Unknown,
}

#[derive(Debug, Clone)]
pub struct IlocItem {
    pub item_id: u16,
    pub offset: usize,
    pub length: usize,
}

/// Top-level result of parsing an AVIF file.
#[derive(Debug, Default)]
pub struct ParsedAvif {
    pub file_size: usize,
    pub root_boxes: Vec<BoxNode>,
    /// Decoded image properties (extracted from the box tree for convenience).
    pub props: ImageProps,
    /// EXIF tag/value pairs, empty if no EXIF present.
    pub exif_tags: Vec<(String, String)>,
}

#[derive(Debug, Default, Clone)]
pub struct ImageProps {
    pub width: u32,
    pub height: u32,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub primaries: Option<u16>,
    pub transfer: Option<u16>,
    pub matrix: Option<u16>,
    pub full_range: Option<bool>,
    pub has_alpha: bool,
}

impl ImageProps {
    pub fn subsampling(&self) -> &'static str {
        match self.channels {
            Some(1) => "YUV 4:0:0 (mono)",
            Some(3) => "YUV 4:4:4",
            _ => "unknown",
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
            Some(ColorPrimaries::Unspecified) | None => "Unspecified",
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
            Some(TransferCharacteristics::Unspecified) | None => "Unspecified",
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
            Some(MatrixCoefficients::Unspecified) | None => "Unspecified",
            _ => "Other",
        }
    }
}

// ─── TryFrom for reusing the constants enums ─────────────────────────────────

impl TryFrom<u16> for ColorPrimaries {
    type Error = ();
    fn try_from(v: u16) -> Result<Self, ()> {
        Ok(match v {
            1 => Self::Bt709,
            2 => Self::Unspecified,
            6 => Self::Bt601,
            9 => Self::Bt2020,
            11 => Self::DciP3,
            12 => Self::DisplayP3,
            _ => return Err(()),
        })
    }
}

impl TryFrom<u16> for TransferCharacteristics {
    type Error = ();
    fn try_from(v: u16) -> Result<Self, ()> {
        Ok(match v {
            1 => Self::Bt709,
            2 => Self::Unspecified,
            6 => Self::Bt601,
            8 => Self::Linear,
            13 => Self::Srgb,
            14 => Self::Bt2020_10,
            15 => Self::Bt2020_12,
            16 => Self::Smpte2084,
            18 => Self::Hlg,
            _ => return Err(()),
        })
    }
}

impl TryFrom<u16> for MatrixCoefficients {
    type Error = ();
    fn try_from(v: u16) -> Result<Self, ()> {
        Ok(match v {
            0 => Self::Rgb,
            1 => Self::Bt709,
            2 => Self::Unspecified,
            6 => Self::Bt601,
            8 => Self::Ycgco,
            9 => Self::Bt2020Ncl,
            10 => Self::Bt2020Cl,
            _ => return Err(()),
        })
    }
}

// ─── Parser entry points ─────────────────────────────────────────────────────

pub fn parse_file(path: &Path) -> Result<ParsedAvif, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    parse_bytes(&data)
}

pub fn parse_bytes(data: &[u8]) -> Result<ParsedAvif, String> {
    let root_boxes = walk_box_list(data, 0, data.len());

    let mut props = ImageProps::default();
    let mut exif_raw: Option<Vec<u8>> = None;
    let mut exif_item_id: Option<u16> = None;
    let mut iloc_items: Vec<IlocItem> = Vec::new();
    let mut has_alpha_ref = false;

    // Extract known properties from the tree.
    for node in &root_boxes {
        if &node.fourcc == b"meta" {
            collect_meta(
                node,
                &mut props,
                &mut exif_item_id,
                &mut iloc_items,
                &mut has_alpha_ref,
            );
        }
    }
    props.has_alpha = has_alpha_ref;

    // Resolve Exif bytes via iloc.
    if let Some(exif_id) = exif_item_id {
        if let Some(item) = iloc_items.iter().find(|i| i.item_id == exif_id) {
            let start = item.offset;
            let end = start + item.length;
            if end <= data.len() {
                // AVIF Exif item: first 4 bytes = offset to TIFF header within item.
                let tiff_off = if item.length >= 4 {
                    u32::from_be_bytes(data[start..start + 4].try_into().unwrap()) as usize + 4
                } else {
                    0
                };
                if start + tiff_off < end {
                    exif_raw = Some(data[start + tiff_off..end].to_vec());
                }
            }
        }
    }

    let exif_tags = exif_raw
        .as_deref()
        .and_then(|b| exif_reader::decode_exif(b).ok())
        .unwrap_or_default();

    Ok(ParsedAvif {
        file_size: data.len(),
        root_boxes,
        props,
        exif_tags,
    })
}

// ─── Box walking ─────────────────────────────────────────────────────────────

/// Boxes that contain children (container boxes).
fn is_container(fourcc: &[u8; 4]) -> bool {
    matches!(
        fourcc,
        b"meta" | b"iprp" | b"ipco" | b"iinf" | b"iref" | b"dinf" | b"stbl" | b"moof"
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
                let ext = read_u64(data, pos + 8) as usize;
                (ext, pos + 16)
            }
            n => (n, pos + 8),
        };

        if total_size < 8 || pos + total_size > end {
            break;
        }
        let box_end = pos + total_size;

        // Full boxes: skip version+flags (4 bytes) to find content start.
        let content_start = if is_full_box(&fourcc) {
            payload_start + 4
        } else {
            payload_start
        };

        let children = if is_container(&fourcc) {
            // iinf has a u16 entry count before its children.
            let children_start = if &fourcc == b"iinf" {
                content_start + 2
            } else {
                content_start
            };
            walk_box_list(data, children_start, box_end)
        } else {
            Vec::new()
        };

        let detail = parse_detail(data, &fourcc, payload_start, content_start, box_end);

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

fn parse_detail(
    data: &[u8],
    fourcc: &[u8; 4],
    _payload_start: usize,
    content: usize,
    end: usize,
) -> BoxDetail {
    let payload = &data[content..end.min(data.len())];

    match fourcc {
        b"ftyp" => {
            if payload.len() < 8 {
                return BoxDetail::Unknown;
            }
            let major: [u8; 4] = payload[0..4].try_into().unwrap();
            let compatible = payload[8..]
                .chunks_exact(4)
                .map(|c| c.try_into().unwrap())
                .collect();
            BoxDetail::Ftyp {
                major_brand: major,
                compatible,
            }
        }
        b"ispe" => {
            if payload.len() < 8 {
                return BoxDetail::Unknown;
            }
            BoxDetail::Ispe {
                width: read_u32(payload, 0),
                height: read_u32(payload, 4),
            }
        }
        b"av1C" => {
            if payload.len() < 4 {
                return BoxDetail::Unknown;
            }
            // byte 0: 0x81 marker; byte 1: profile<<5 | level; byte 2: flags
            let b1 = payload[1];
            let b2 = payload[2];
            BoxDetail::Av1C {
                seq_profile: b1 >> 5,
                seq_level: b1 & 0x1f,
                high_bitdepth: b2 & 0x40 != 0,
                twelve_bit: b2 & 0x20 != 0,
                monochrome: b2 & 0x10 != 0,
                sub_x: b2 & 0x08 != 0,
                sub_y: b2 & 0x04 != 0,
            }
        }
        b"colr" => {
            // Basic box, payload starts at content which is already payload_start here.
            // First 4 bytes: colour_type (always "nclx" for SDR/HDR AVIF).
            if payload.len() < 7 {
                return BoxDetail::Unknown;
            }
            // colour_type already consumed in content calc? No — colr is NOT a full box.
            // payload[0..4] = colour_type, then nclx payload.
            let colour_type = &payload[0..4];
            if colour_type != b"nclx" {
                return BoxDetail::Unknown;
            }
            BoxDetail::Colr {
                primaries: read_u16(payload, 4),
                transfer: read_u16(payload, 6),
                matrix: read_u16(payload, 8),
                full_range: payload.get(10).map_or(false, |&b| b & 0x80 != 0),
            }
        }
        b"pixi" => {
            if payload.is_empty() {
                return BoxDetail::Unknown;
            }
            let channels = payload[0];
            let depth = payload.get(1).copied().unwrap_or(0);
            BoxDetail::Pixi { channels, depth }
        }
        b"infe" => {
            // version 2: item_id (2) + protection_index (2) + item_type (4) + name...
            if payload.len() < 8 {
                return BoxDetail::Unknown;
            }
            let id = read_u16(payload, 0);
            // protection_index at [2..4]
            let item_type: [u8; 4] = payload[4..8].try_into().unwrap_or([0; 4]);
            BoxDetail::Infe { id, item_type }
        }
        b"pitm" => {
            if payload.len() < 2 {
                return BoxDetail::Unknown;
            }
            BoxDetail::Pitm {
                primary_id: read_u16(payload, 0),
            }
        }
        b"iloc" => {
            // offset_size and length_size are packed in first byte.
            if payload.is_empty() {
                return BoxDetail::Unknown;
            }
            let sizes = payload[0];
            let offset_size = (sizes >> 4) as usize;
            let length_size = (sizes & 0x0f) as usize;
            // base_offset_size in next half-byte (ignored for simplicity).
            if payload.len() < 4 {
                return BoxDetail::Unknown;
            }
            let item_count = read_u16(payload, 2) as usize;
            let mut items = Vec::with_capacity(item_count);
            let mut p = 4usize;
            for _ in 0..item_count {
                if p + 2 > payload.len() {
                    break;
                }
                let item_id = read_u16(payload, p);
                p += 2;
                p += 2; // base_offset (assume base_offset_size == 0)
                if p + 2 > payload.len() {
                    break;
                }
                let extent_count = read_u16(payload, p) as usize;
                p += 2;
                let mut off = 0usize;
                let mut len = 0usize;
                for _ in 0..extent_count {
                    if offset_size > 0 {
                        off = read_uint(payload, p, offset_size);
                        p += offset_size;
                    }
                    if length_size > 0 {
                        len = read_uint(payload, p, length_size);
                        p += length_size;
                    }
                }
                items.push(IlocItem {
                    item_id,
                    offset: off,
                    length: len,
                });
            }
            BoxDetail::Iloc { items }
        }
        _ => BoxDetail::Unknown,
    }
}

// ─── Property extraction ──────────────────────────────────────────────────────

fn collect_meta(
    meta: &BoxNode,
    props: &mut ImageProps,
    exif_item_id: &mut Option<u16>,
    iloc_items: &mut Vec<IlocItem>,
    has_alpha: &mut bool,
) {
    for child in &meta.children {
        match &child.fourcc {
            b"iinf" => {
                for infe in &child.children {
                    if let BoxDetail::Infe { id, item_type } = &infe.detail {
                        if item_type == b"Exif" {
                            *exif_item_id = Some(*id);
                        }
                        if item_type == b"av01" && *id != 1 {
                            *has_alpha = true; // second av01 item is alpha
                        }
                    }
                }
            }
            b"iloc" => {
                if let BoxDetail::Iloc { items } = &child.detail {
                    iloc_items.extend_from_slice(items);
                }
            }
            b"iprp" => collect_iprp(child, props),
            _ => {}
        }
    }
}

fn collect_iprp(iprp: &BoxNode, props: &mut ImageProps) {
    for child in &iprp.children {
        if &child.fourcc == b"ipco" {
            for prop in &child.children {
                match &prop.detail {
                    BoxDetail::Ispe { width, height } => {
                        props.width = *width;
                        props.height = *height;
                    }
                    BoxDetail::Av1C {
                        high_bitdepth,
                        twelve_bit,
                        monochrome,
                        ..
                    } => {
                        props.bit_depth = Some(if *twelve_bit {
                            12
                        } else if *high_bitdepth {
                            10
                        } else {
                            8
                        });
                        props.channels = Some(if *monochrome { 1 } else { 3 });
                    }
                    BoxDetail::Colr {
                        primaries,
                        transfer,
                        matrix,
                        full_range,
                    } => {
                        props.primaries = Some(*primaries);
                        props.transfer = Some(*transfer);
                        props.matrix = Some(*matrix);
                        props.full_range = Some(*full_range);
                    }
                    _ => {}
                }
            }
        }
    }
}

// ─── Little helpers ───────────────────────────────────────────────────────────

fn read_u32(data: &[u8], off: usize) -> u32 {
    if off + 4 > data.len() {
        return 0;
    }
    u32::from_be_bytes(data[off..off + 4].try_into().unwrap())
}

fn read_u64(data: &[u8], off: usize) -> u64 {
    if off + 8 > data.len() {
        return 0;
    }
    u64::from_be_bytes(data[off..off + 8].try_into().unwrap())
}

fn read_u16(data: &[u8], off: usize) -> u16 {
    if off + 2 > data.len() {
        return 0;
    }
    u16::from_be_bytes(data[off..off + 2].try_into().unwrap())
}

fn read_uint(data: &[u8], off: usize, size: usize) -> usize {
    match size {
        2 => read_u16(data, off) as usize,
        4 => read_u32(data, off) as usize,
        8 => read_u64(data, off) as usize,
        _ => 0,
    }
}
