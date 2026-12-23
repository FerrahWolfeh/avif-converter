//! Decode raw EXIF bytes (from an AVIF Exif item) into human-readable tag/value pairs.
//! Uses the already-present `exif` crate — no additional dependency.

use exif::{In, Reader, Tag, Value};

/// Attempt to read EXIF tags from raw bytes.
/// Returns an empty Vec on failure rather than an Err so callers can ignore missing EXIF.
pub fn decode_exif(raw: &[u8]) -> Result<Vec<(String, String)>, String> {
    // The exif crate can parse either JFIF-wrapped ("Exif\0\0" + TIFF) or raw TIFF.
    let reader = Reader::new();

    // Try unwrapped TIFF first (AVIF stores TIFF directly after the 4-byte header offset).
    let exif = reader.read_raw(raw.to_vec()).map_err(|e| e.to_string())?;

    let mut tags = Vec::new();
    for field in exif.fields() {
        if field.ifd_num == In::PRIMARY {
            let name = field.tag.to_string();
            let comment = match &field.value {
                Value::Undefined(v, _) if field.tag == Tag::UserComment => {
                    user_comment(v, exif.little_endian())
                }
                _ => None,
            };
            let value =
                comment.unwrap_or_else(|| field.display_value().with_unit(&exif).to_string());
            tags.push((name, value));
        }
    }

    // Sort by tag name for a stable, readable display.
    tags.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(tags)
}

/// The text of a UserComment, which starts with 8 bytes naming its encoding.
fn user_comment(raw: &[u8], little_endian: bool) -> Option<String> {
    let (encoding, text) = raw.split_at_checked(8)?;
    let text = match encoding {
        b"ASCII\0\0\0" => String::from_utf8_lossy(text).into_owned(),
        b"UNICODE\0" => {
            let unit = if little_endian {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            let units: Vec<u16> = text.as_chunks::<2>().0.iter().map(|c| unit(*c)).collect();
            String::from_utf16_lossy(&units)
        }
        _ => return None,
    };
    Some(text.trim_end_matches('\0').to_owned())
}
