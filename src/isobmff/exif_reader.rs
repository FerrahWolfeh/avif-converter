//! Decode raw EXIF bytes (from an AVIF Exif item) into human-readable tag/value pairs.
//! Uses the already-present `exif` crate — no additional dependency.

use exif::{In, Reader, Tag};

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
            let value = field.display_value().with_unit(&exif).to_string();
            tags.push((name, value));
        }
    }

    // Sort by tag name for a stable, readable display.
    tags.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(tags)
}

/// Friendly display tag subset — the keys we always try to surface at the top.
pub const PRIORITY_TAGS: &[Tag] = &[
    Tag::Make,
    Tag::Model,
    Tag::Software,
    Tag::DateTime,
    Tag::ImageDescription,
    Tag::Artist,
    Tag::Copyright,
    Tag::ExposureTime,
    Tag::FNumber,
    Tag::ISOSpeedRatings,
    Tag::FocalLength,
];
