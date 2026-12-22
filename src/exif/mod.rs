use avif_converter::comfy;
use color_eyre::eyre::Result;
use image::{metadata::Orientation, ImageDecoder, ImageFormat};
use png::text_metadata::TEXtChunk;
use std::io::Cursor;

const XMP_KEYWORD: &str = "XML:com.adobe.xmp";

/// What an AVIF takes from its source besides the pixels.
#[derive(Debug)]
pub struct SourceMetadata {
    /// AVIF Exif item: the offset of the TIFF header, then the TIFF data.
    pub exif: Vec<u8>,
    pub xmp: Vec<u8>,
    pub icc: Vec<u8>,
    /// To apply to the pixels; `exif` and `xmp` already say they are upright.
    pub orientation: Orientation,
}

impl SourceMetadata {
    /// Reads the metadata of `data`, an image file that `decoder` has open.
    /// Broken metadata is left out rather than failing the image.
    pub fn read(decoder: &mut impl ImageDecoder, data: &[u8], format: ImageFormat) -> Result<Self> {
        let mut tiff = decoder.exif_metadata().ok().flatten().unwrap_or_default();
        // Some WebP files keep the prefix JPEG has.
        if tiff.starts_with(b"Exif\0\0") {
            tiff.drain(..6);
        }
        let orientation =
            Orientation::remove_from_exif_chunk(&mut tiff).unwrap_or(Orientation::NoTransforms);
        let mut xmp = decoder.xmp_metadata().ok().flatten().unwrap_or_default();
        if orientation != Orientation::NoTransforms {
            xmp = upright_xmp(xmp);
        }
        let mut exif = if tiff.is_empty() {
            vec![]
        } else {
            [&[0; 4], tiff.as_slice()].concat()
        };

        if format == ImageFormat::Png {
            let png = png::Decoder::new(Cursor::new(data)).read_info()?;
            let texts = png_texts(png.info())?;
            if let Some(m) = comfy_metadata(&texts) {
                exif = m.exif;
                xmp = m.xmp;
            } else if exif.is_empty() {
                exif = create_exif_from_png_chunks(&texts)?.unwrap_or_default();
            }
        }

        // Bytes 16..20 name the profile's colour space. We always write RGB,
        // so a grey or CMYK profile no longer fits.
        let mut icc = decoder.icc_profile().ok().flatten().unwrap_or_default();
        if icc.get(16..20) != Some(b"RGB ") {
            icc.clear();
        }

        Ok(Self {
            exif,
            xmp,
            icc,
            orientation,
        })
    }
}

/// Sets any `tiff:Orientation` in the packet to 1, keeping its length.
fn upright_xmp(xmp: Vec<u8>) -> Vec<u8> {
    let Ok(mut text) = String::from_utf8(xmp.clone()) else {
        return xmp;
    };
    for n in 2..=8 {
        for (open, close) in [("=\"", "\""), ("='", "'"), (">", "<")] {
            text = text.replace(
                &format!("tiff:Orientation{open}{n}{close}"),
                &format!("tiff:Orientation{open}1{close}"),
            );
        }
    }
    text.into_bytes()
}

/// A PNG's text chunks, but for its XMP packet.
fn png_texts(info: &png::Info) -> Result<Vec<TEXtChunk>> {
    let mut texts = info.uncompressed_latin1_text.clone();
    for c in &info.compressed_latin1_text {
        texts.push(TEXtChunk::new(c.keyword.clone(), c.get_text()?));
    }
    for c in info.utf8_text.iter().filter(|c| c.keyword != XMP_KEYWORD) {
        texts.push(TEXtChunk::new(c.keyword.clone(), c.get_text()?));
    }
    Ok(texts)
}

/// ComfyUI's `prompt` and `workflow` (see [`comfy`]), if there are any.
fn comfy_metadata(texts: &[TEXtChunk]) -> Option<comfy::Metadata> {
    let find = |key: &str| {
        texts
            .iter()
            .find(|c| c.keyword == key)
            .map(|c| c.text.as_str())
    };
    let (prompt, workflow) = (find("prompt"), find("workflow"));
    // A PNG keeps no date of its own; the file's time stays the one used.
    (prompt.is_some() || workflow.is_some()).then(|| comfy::metadata(prompt, workflow, None, None))
}

/// Any other text goes in UserComment.
fn create_exif_from_png_chunks(text_chunks: &[TEXtChunk]) -> Result<Option<Vec<u8>>> {
    if text_chunks.is_empty() {
        return Ok(None);
    }

    let joined = text_chunks
        .iter()
        .map(|chunk| format!("{}: {}", chunk.keyword, chunk.text))
        .collect::<Vec<_>>()
        .join("\n");

    let mut comment = b"UNICODE\0".to_vec();
    comment.extend(joined.encode_utf16().flat_map(u16::to_be_bytes));

    // Big-endian TIFF: header (8) + IFD0 (1 entry: ExifIFDPointer -> offset 26)
    // + Exif IFD (2 entries: ExifVersion inline, UserComment out-of-line at offset 56).
    let exif_ifd_offset: u32 = 8 + 2 + 12 + 4; // 26
    let comment_offset: u32 = exif_ifd_offset + 2 + 12 * 2 + 4; // 56

    let mut out = Vec::with_capacity(4 + comment_offset as usize + comment.len());
    // AVIF Exif item starts with the offset from here to the TIFF header.
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"MM\0\x2a\0\0\0\x08");

    // IFD0: ExifIFDPointer (0x8769), LONG (4), count 1, inline offset.
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0x8769u16.to_be_bytes());
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&exif_ifd_offset.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // no next IFD

    // Exif IFD: sorted by tag (0x9000, 0x9286).
    out.extend_from_slice(&2u16.to_be_bytes());
    // ExifVersion (0x9000), UNDEFINED (7), count 4, inline "0232".
    out.extend_from_slice(&0x9000u16.to_be_bytes());
    out.extend_from_slice(&7u16.to_be_bytes());
    out.extend_from_slice(&4u32.to_be_bytes());
    out.extend_from_slice(b"0232");
    // UserComment (0x9286), UNDEFINED (7), count len, offset.
    out.extend_from_slice(&0x9286u16.to_be_bytes());
    out.extend_from_slice(&7u16.to_be_bytes());
    out.extend_from_slice(&(comment.len() as u32).to_be_bytes());
    out.extend_from_slice(&comment_offset.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // no next IFD

    out.extend_from_slice(&comment);
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoders::avif::encode::Encoder;
    use crate::image_file::ImageFile;
    use image::{codecs::jpeg::JpegEncoder, ImageEncoder, RgbImage};

    /// Little-endian TIFF: Make = "Cam", Orientation = `n`.
    fn tiff(n: u8) -> Vec<u8> {
        let mut t = b"II*\0\x08\0\0\0\x02\0".to_vec();
        t.extend(b"\x0f\x01\x02\0\x04\0\0\0Cam\0");
        t.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, n, 0, 0, 0]);
        t.extend([0; 4]);
        t
    }

    fn icc(space: &[u8; 4]) -> Vec<u8> {
        let mut icc = vec![7; 200];
        icc[16..20].copy_from_slice(space);
        icc
    }

    /// Loads a 64x40 JPEG, left half red, with this metadata.
    fn load(name: &str, exif: Vec<u8>, icc: Vec<u8>) -> ImageFile {
        let path =
            std::env::temp_dir().join(format!("avif-metadata-{}-{name}.jpg", std::process::id()));
        let image = RgbImage::from_fn(64, 40, |x, _| {
            image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })
        });
        let mut out = std::fs::File::create(&path).unwrap();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
        encoder.set_exif_metadata(exif).unwrap();
        encoder.set_icc_profile(icc).unwrap();
        encoder
            .write_image(&image, 64, 40, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut file = ImageFile::new_from_path(&path).unwrap();
        file.load_image_data(false).unwrap();
        std::fs::remove_file(&path).unwrap();
        file
    }

    #[test]
    fn jpeg_is_turned_upright_and_keeps_its_metadata() {
        let mut file = load("rotated", tiff(6), icc(b"RGB "));
        // 6 = turn 90 degrees clockwise: the left half ends on top.
        assert_eq!((file.width, file.height), (40, 64));
        let top = file.bitmap.to_rgb8().get_pixel(20, 8).0;
        assert!(top[0] > 200 && top[2] < 60, "{top:?}");

        file.convert_to_avif_stored(Encoder::new().with_speed(10), false)
            .unwrap();
        let avif = &file.encoded_data;
        let has = |needle: &[u8]| avif.windows(needle.len()).any(|w| w == needle);
        assert!(has(&[&[0; 4], tiff(1).as_slice()].concat()));
        assert!(has(&[b"colrprof", icc(b"RGB ").as_slice()].concat()));
        assert!(has(b"colrnclx\0\x02\0\x02\0\x06\x80"));
        assert_eq!(file.get_avif_bitmap().unwrap().height(), 64);
    }

    #[test]
    fn profiles_of_other_colour_spaces_are_dropped() {
        assert!(load("grey", tiff(1), icc(b"GRAY")).icc_profile.is_empty());
    }

    #[test]
    fn xmp_orientation_is_reset() {
        let turned = b"<a tiff:Orientation=\"6\"/><tiff:Orientation>8</tiff:Orientation>";
        let upright = b"<a tiff:Orientation=\"1\"/><tiff:Orientation>1</tiff:Orientation>";
        assert_eq!(upright_xmp(turned.to_vec()), upright);
    }
}
