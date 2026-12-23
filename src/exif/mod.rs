use crate::encoders::avif::format::constants::{ColorPrimaries, TransferCharacteristics};
use crate::isobmff;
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
    /// The colours of the pixels, if named and not sRGB's by default.
    pub color: Option<(ColorPrimaries, TransferCharacteristics)>,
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

        Ok(Self {
            exif,
            xmp,
            icc: rgb_profile(decoder.icc_profile().ok().flatten().unwrap_or_default()),
            color: None,
            orientation,
        })
    }

    /// The metadata of an AVIF file. `decode_avif` already turns the pixels
    /// as `irot` and `imir` say; the Exif orientation doesn't count in AVIF.
    pub fn read_avif(data: &[u8]) -> Self {
        let mut m = isobmff::metadata(data);
        let exif = if m.exif.is_empty() {
            vec![]
        } else {
            let _ = Orientation::remove_from_exif_chunk(&mut m.exif);
            [&[0; 4], m.exif.as_slice()].concat()
        };
        let primaries = m.primaries.and_then(|v| ColorPrimaries::try_from(v).ok());
        let transfer = m
            .transfer
            .and_then(|v| TransferCharacteristics::try_from(v).ok());
        let color = primaries.zip(transfer).filter(|&(p, t)| {
            p != ColorPrimaries::Unspecified && t != TransferCharacteristics::Unspecified
        });
        Self {
            exif,
            xmp: upright_xmp(m.xmp),
            icc: rgb_profile(m.icc),
            color,
            orientation: Orientation::NoTransforms,
        }
    }
}

/// `icc`, or nothing if it isn't for RGB: bytes 16..20 name its colour space.
/// We always write RGB, so a grey or CMYK profile no longer fits.
fn rgb_profile(icc: Vec<u8>) -> Vec<u8> {
    if icc.get(16..20) == Some(b"RGB ") {
        icc
    } else {
        vec![]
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

/// ComfyUI's JSON in an Exif, by its prefix (`prompt:` or `workflow:`). Like
/// the ComfyUI frontend: any text tag of IFD0 that starts with it.
pub fn comfy_json(exif: &::exif::Exif, prefix: &str) -> Option<String> {
    exif.fields()
        .filter(|f| f.ifd_num == ::exif::In::PRIMARY)
        .find_map(|f| match &f.value {
            ::exif::Value::Ascii(v) => {
                let text = String::from_utf8_lossy(v.first()?);
                let head = text.get(..prefix.len())?;
                head.eq_ignore_ascii_case(prefix)
                    .then(|| text[prefix.len()..].trim().to_owned())
            }
            _ => None,
        })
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

    /// Made by libavif: 64x48, red top left, green top right and blue below,
    /// shown transposed (orientation 5: `irot` and `imir`), with Exif, XMP
    /// and an ICC profile.
    #[test]
    fn avif_is_turned_upright_and_keeps_its_metadata() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/turned.avif");
        let mut file = ImageFile::new_from_path(path.as_ref()).unwrap();
        file.load_image_data(false).unwrap();
        assert_eq!((file.width, file.height), (48, 64));
        let image = file.bitmap.to_rgb8();
        for (x, y, channel) in [(8, 8, 0), (8, 56, 1), (40, 32, 2)] {
            let p = image.get_pixel(x, y).0;
            assert!(p[channel] > 200, "({x}, {y}): {p:?}");
        }

        file.convert_to_avif_stored(Encoder::new().with_speed(10), false)
            .unwrap();
        let old = isobmff::metadata(&std::fs::read(path).unwrap());
        let new = isobmff::metadata(&file.encoded_data);
        assert_eq!(old.transforms.len(), 2);
        assert!(new.transforms.is_empty());
        assert!(!old.xmp.is_empty() && new.xmp == old.xmp);
        assert!(!old.icc.is_empty() && new.icc == old.icc);
        assert!(new.exif.windows(4).any(|w| w == b"Cam\0"));
    }

    #[test]
    fn avif_keeps_its_colour_space_and_deep_alpha() {
        let (w, h) = (64, 48);
        // Steps finer than 8 bits hold, in alpha and in colour.
        let level = |x: usize| 30000 + x as u16 * 64;
        let rgba: Vec<rgb::RGBA<u16>> = (0..w * h)
            .map(|i| rgb::RGBA::new(level(i % w), level(i % w), level(i % w), level(i % w)))
            .collect();
        let encoder = || Encoder::new().with_speed(6).with_bit_depth(12);
        let avif = encoder()
            .with_quality(100.)
            .with_alpha_quality(100.)
            // Without `irot` it doesn't count, so it must not turn the copy.
            .with_exif_data([&[0; 4], tiff(6).as_slice()].concat())
            .with_color(
                ColorPrimaries::DisplayP3,
                TransferCharacteristics::Smpte2084,
            )
            .encode_rgba16(imgref::Img::new(&rgba[..], w, h))
            .unwrap()
            .avif_file;
        let path = std::env::temp_dir().join(format!("avif-deep-{}.avif", std::process::id()));
        std::fs::write(&path, avif).unwrap();
        let mut file = ImageFile::new_from_path(&path).unwrap();
        file.load_image_data(false).unwrap();
        std::fs::remove_file(&path).unwrap();
        let encoder = encoder().with_quality(100.).with_alpha_quality(100.);
        file.convert_to_avif_stored(encoder, false).unwrap();

        let m = isobmff::metadata(&file.encoded_data);
        assert_eq!((m.primaries, m.transfer), (Some(12), Some(16)));
        assert_eq!(m.exif, tiff(1));
        let decoded = file.get_avif_bitmap().unwrap().to_rgba16();
        assert_eq!(decoded.dimensions(), (64, 48));
        let mut levels = std::collections::BTreeSet::new();
        for (x, _, p) in decoded.enumerate_pixels() {
            for c in p.0 {
                assert!(c.abs_diff(level(x as usize)) < 100, "{x}: {p:?}");
            }
            levels.insert(p.0[3]);
        }
        // 8 bits would leave 16 levels.
        assert!(levels.len() > 32, "{} levels", levels.len());
    }
}
