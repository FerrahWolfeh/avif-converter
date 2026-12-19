use avif_converter::comfy;
use color_eyre::eyre::Result;
use png::text_metadata::TEXtChunk;

/// Exif item and XMP packet for an AVIF made from a PNG.
#[derive(Debug, Default)]
pub struct PngMetadata {
    pub exif: Vec<u8>,
    pub xmp: Vec<u8>,
}

/// The metadata to carry over from a PNG's text chunks: ComfyUI's `prompt`
/// and `workflow` (see [`comfy`]), or else the old mapping of every chunk.
pub fn metadata_from_png(info: &png::Info) -> Result<PngMetadata> {
    let mut texts: Vec<(String, String)> = info
        .uncompressed_latin1_text
        .iter()
        .map(|c| (c.keyword.clone(), c.text.clone()))
        .collect();
    for c in &info.compressed_latin1_text {
        texts.push((c.keyword.clone(), c.get_text()?));
    }
    for c in &info.utf8_text {
        texts.push((c.keyword.clone(), c.get_text()?));
    }

    let find = |key: &str| {
        texts
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, t)| t.as_str())
    };
    let (prompt, workflow) = (find("prompt"), find("workflow"));
    if prompt.is_some() || workflow.is_some() {
        // A PNG keeps no date of its own; the file's time stays the one used.
        let m = comfy::metadata(prompt, workflow, None, None);
        return Ok(PngMetadata {
            exif: m.exif,
            xmp: m.xmp,
        });
    }

    let chunks: Vec<TEXtChunk> = texts
        .into_iter()
        .map(|(k, t)| TEXtChunk::new(k, t))
        .collect();
    Ok(PngMetadata {
        exif: create_exif_from_png_chunks(&chunks)?.unwrap_or_default(),
        xmp: vec![],
    })
}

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
