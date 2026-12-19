//! A small big-endian TIFF/Exif writer: an IFD0 and, when needed, an Exif IFD.

/// A tag's value.
pub(super) enum Value {
    /// TIFF ASCII; the bytes may be UTF-8, as ExifTool and the ComfyUI
    /// frontend read them. The NUL is added when writing.
    Ascii(Vec<u8>),
    /// UNDEFINED bytes, such as ExifVersion or UserComment.
    Undefined(Vec<u8>),
}

impl Value {
    fn kind(&self) -> u16 {
        match self {
            Self::Ascii(_) => 2,
            Self::Undefined(_) => 7,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Ascii(b) => [b.as_slice(), &[0]].concat(),
            Self::Undefined(b) => b.clone(),
        }
    }
}

pub(super) type Entries = Vec<(u16, Value)>;

const EXIF_IFD_POINTER: u16 = 0x8769;

/// TIFF data (header first) with `ifd0` and, if not empty, `exif` as the
/// Exif IFD. Tags may come in any order.
pub(super) fn tiff(mut ifd0: Entries, mut exif: Entries) -> Vec<u8> {
    ifd0.sort_by_key(|(tag, _)| *tag);
    exif.sort_by_key(|(tag, _)| *tag);

    let mut out = b"MM\0\x2a\0\0\0\x08".to_vec();
    // The pointer to the Exif IFD is a LONG inline, so it doesn't change
    // IFD0's size; the Exif IFD goes right after IFD0 and its data.
    let pointer_entries = usize::from(!exif.is_empty());
    let exif_offset = 8 + ifd_len(&ifd0, pointer_entries);
    let pointer = (!exif.is_empty()).then_some((EXIF_IFD_POINTER, exif_offset as u32));
    write_ifd(&mut out, &ifd0, pointer);
    if !exif.is_empty() {
        debug_assert_eq!(out.len(), exif_offset);
        write_ifd(&mut out, &exif, None);
    }
    out
}

/// Size of an IFD with its out-of-line data (each item kept at an even offset).
fn ifd_len(entries: &Entries, extra_inline: usize) -> usize {
    let data: usize = entries
        .iter()
        .map(|(_, v)| v.bytes().len())
        .filter(|&len| len > 4)
        .map(|len| len + len % 2)
        .sum();
    2 + 12 * (entries.len() + extra_inline) + 4 + data
}

fn write_ifd(out: &mut Vec<u8>, entries: &Entries, pointer: Option<(u16, u32)>) {
    let start = out.len();
    let count = entries.len() + usize::from(pointer.is_some());
    let mut data_offset = start + 2 + 12 * count + 4;
    let mut data = Vec::new();

    out.extend_from_slice(&(count as u16).to_be_bytes());
    let mut write_entry = |out: &mut Vec<u8>, tag: u16, value: &Value| {
        let bytes = value.bytes();
        out.extend_from_slice(&tag.to_be_bytes());
        out.extend_from_slice(&value.kind().to_be_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        if bytes.len() <= 4 {
            let mut inline = [0; 4];
            inline[..bytes.len()].copy_from_slice(&bytes);
            out.extend_from_slice(&inline);
        } else {
            out.extend_from_slice(&(data_offset as u32).to_be_bytes());
            data.extend_from_slice(&bytes);
            if bytes.len() % 2 == 1 {
                data.push(0);
            }
            data_offset = start + 2 + 12 * count + 4 + data.len();
        }
    };
    // Entries go by increasing tag; the pointer's tag sits among them.
    let mut pointer = pointer;
    for (tag, value) in entries {
        if let Some((p, offset)) = pointer.filter(|(p, _)| p < tag) {
            write_long(out, p, offset);
            pointer = None;
        }
        write_entry(out, *tag, value);
    }
    if let Some((p, offset)) = pointer {
        write_long(out, p, offset);
    }
    out.extend_from_slice(&[0; 4]); // no next IFD
    out.extend_from_slice(&data);
}

fn write_long(out: &mut Vec<u8>, tag: u16, value: u32) {
    out.extend_from_slice(&tag.to_be_bytes());
    out.extend_from_slice(&4u16.to_be_bytes()); // LONG
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&value.to_be_bytes());
}

/// An Exif UserComment in UTF-16 (big-endian, like the rest of the file).
pub(super) fn user_comment(text: &str) -> Value {
    let mut bytes = b"UNICODE\0".to_vec();
    bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
    Value::Undefined(bytes)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Reads back (tag, type, count, value bytes) of the IFD at `offset`.
    pub(crate) fn read_ifd(tiff: &[u8], offset: usize) -> Vec<(u16, u16, u32, Vec<u8>)> {
        let u16_at = |o: usize| u16::from_be_bytes([tiff[o], tiff[o + 1]]);
        let u32_at = |o: usize| u32::from_be_bytes(tiff[o..o + 4].try_into().unwrap());
        (0..u16_at(offset) as usize)
            .map(|i| {
                let e = offset + 2 + 12 * i;
                let (tag, kind, count) = (u16_at(e), u16_at(e + 2), u32_at(e + 4));
                let len = if kind == 4 { 4 } else { count as usize };
                let at = if len <= 4 {
                    e + 8
                } else {
                    u32_at(e + 8) as usize
                };
                (tag, kind, count, tiff[at..at + len].to_vec())
            })
            .collect()
    }

    #[test]
    fn writes_sorted_ifds_with_the_exif_pointer() {
        let tiff = tiff(
            vec![
                (0x0110, Value::Ascii(b"Model".to_vec())),
                (0x010f, Value::Ascii(b"Mk".to_vec())),
                (0x9000, Value::Ascii(b"after the pointer".to_vec())),
            ],
            vec![(0x9003, Value::Ascii(b"2026:12:18 21:21:23".to_vec()))],
        );
        let ifd0 = read_ifd(&tiff, 8);
        let tags: Vec<u16> = ifd0.iter().map(|e| e.0).collect();
        assert_eq!(tags, [0x010f, 0x0110, 0x8769, 0x9000]);
        assert_eq!(ifd0[0].3, b"Mk\0");
        assert_eq!(ifd0[1].3, b"Model\0");
        assert_eq!(ifd0[3].3, b"after the pointer\0");
        let exif_at = u32::from_be_bytes(ifd0[2].3.clone().try_into().unwrap()) as usize;
        assert_eq!(read_ifd(&tiff, exif_at)[0].3, b"2026:12:18 21:21:23\0");
    }
}
