//! Replaces the metadata of an AVIF without touching the coded image: `meta`
//! is rebuilt around the same boxes and the AV1 payloads are copied as is.

use std::collections::HashMap;

use super::{coded_images, walk_box_list, BoxDetail, CodedImage, ItemRef, MetaItems};

/// Whether the file has an XMP (or any other `mime`) item.
pub fn has_mime_item(data: &[u8]) -> bool {
    let boxes = walk_box_list(data, 0, data.len());
    boxes.iter().filter(|b| &b.fourcc == b"meta").any(|m| {
        MetaItems::collect(m)
            .infos
            .iter()
            .any(|(_, t)| t == b"mime")
    })
}

/// `data` with its Exif items replaced by `exif` (as the item stores it, TIFF
/// offset first) and an `xmp` item added. Everything else stays: properties,
/// alpha, grids, other items. Files laid out in ways only sequences or exotic
/// writers use are refused.
pub fn replace_metadata(data: &[u8], exif: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    let root = walk_box_list(data, 0, data.len());
    if root.last().map(|b| b.offset + b.size) != Some(data.len()) {
        return Err("broken or trailing data".into());
    }
    let one = |fourcc: &[u8; 4]| {
        let mut found = root.iter().filter(|b| &b.fourcc == fourcc);
        match (found.next(), found.next()) {
            (Some(b), None) => Ok(b),
            _ => Err(format!("no single {} box", String::from_utf8_lossy(fourcc))),
        }
    };
    let (ftyp, meta) = (one(b"ftyp")?, one(b"meta")?);
    if let Some(b) = root
        .iter()
        .find(|b| !matches!(&b.fourcc, b"ftyp" | b"meta" | b"mdat" | b"free"))
    {
        let name = String::from_utf8_lossy(&b.fourcc);
        return Err(format!("{name} box not supported"));
    }

    let items = MetaItems::collect(meta);
    let old: Vec<u32> = items
        .infos
        .iter()
        .filter(|(_, t)| t == b"Exif")
        .map(|(id, _)| *id)
        .collect();
    let primary = items.primary.ok_or("no primary item")?;
    let max_id = items.infos.iter().map(|(id, _)| *id).max().unwrap_or(0);
    if max_id > 0xfff0 {
        return Err("item ids too big".into());
    }
    if items.associations.iter().any(|a| old.contains(&a.item_id)) {
        return Err("the Exif item has properties".into());
    }
    let (exif_id, xmp_id) = (max_id + 1, max_id + 2);

    // The new mdat: metadata first, as our encoder does, then each item's
    // bytes in the order they had. Items sharing bytes go on sharing them.
    let mut payload = [exif, xmp].concat();
    let mut locations = vec![(exif_id, 0, exif.len()), (xmp_id, exif.len(), xmp.len())];
    let mut kept: Vec<_> = items
        .locations
        .iter()
        .filter(|l| !old.contains(&l.item_id))
        .collect();
    kept.sort_by_key(|l| l.extents.first().copied());
    let mut placed = HashMap::new();
    for l in kept {
        if l.construction_method != 0 {
            return Err(format!("item {} isn't in mdat", l.item_id));
        }
        let bytes = items.item_data(l.item_id, data)?;
        let start = *placed.entry(&l.extents).or_insert_with(|| {
            payload.extend_from_slice(&bytes);
            payload.len() - bytes.len()
        });
        locations.push((l.item_id, start, bytes.len()));
    }

    let mut refs: Vec<ItemRef> = items
        .refs
        .iter()
        .filter(|r| !old.contains(&r.from) && !r.to.iter().any(|id| old.contains(id)))
        .map(|r| (*r).clone())
        .collect();
    refs.extend([exif_id, xmp_id].map(|from| ItemRef {
        kind: *b"cdsc",
        from,
        to: vec![primary],
    }));

    let mut children: Vec<Vec<u8>> = Vec::new();
    let mut iloc_at = None;
    for b in &meta.children {
        let raw = &data[b.offset..b.offset + b.size];
        match &b.fourcc {
            b"iinf" => {
                let mut infes: Vec<Vec<u8>> = Vec::new();
                for infe in &b.children {
                    match infe.detail {
                        BoxDetail::Infe { id, .. } if old.contains(&id) => {}
                        BoxDetail::Infe { .. } => {
                            infes.push(data[infe.offset..infe.offset + infe.size].to_vec());
                        }
                        _ => return Err("infe box not supported".into()),
                    }
                }
                infes.push(new_infe(exif_id, b"Exif", b"\0"));
                infes.push(new_infe(xmp_id, b"mime", b"XMP\0application/rdf+xml\0"));
                let count = (infes.len() as u16).to_be_bytes();
                children.push(make_box(
                    b"iinf",
                    &[&[0; 4], &count[..], &infes.concat()].concat(),
                ));
            }
            // Written last, once the size of the rest is known.
            b"iloc" => {
                iloc_at = Some(children.len());
                children.push(new_iloc(&locations, 0)?);
            }
            b"iref" => {}
            _ => children.push(raw.to_vec()),
        }
    }
    let iloc_at = iloc_at.ok_or("no iloc box")?;
    children.push(new_iref(&refs));

    let header = &data[ftyp.offset..ftyp.offset + ftyp.size];
    let meta_len = 12 + children.iter().map(Vec::len).sum::<usize>();
    children[iloc_at] = new_iloc(&locations, header.len() + meta_len + 8)?;
    let meta = make_box(b"meta", &[&[0; 4], &children.concat()[..]].concat());
    debug_assert_eq!(meta.len(), meta_len);
    let out = [header, &meta, &make_box(b"mdat", &payload)].concat();

    same_image(data, &out)?;
    Ok(out)
}

/// Fails unless both files hold the same AV1 data for colour and alpha.
fn same_image(a: &[u8], b: &[u8]) -> Result<(), String> {
    let (a, b) = (coded_images(a)?, coded_images(b)?);
    let same = |x: &CodedImage, y: &CodedImage| {
        (x.width, x.height, x.grid) == (y.width, y.height, y.grid) && x.tiles == y.tiles
    };
    let same_alpha = match (&a.alpha, &b.alpha) {
        (Some(x), Some(y)) => same(x, y),
        (None, None) => true,
        _ => false,
    };
    if same(&a.color, &b.color) && same_alpha {
        Ok(())
    } else {
        Err("the rewritten file doesn't hold the same image".into())
    }
}

fn make_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (payload.len() + 8) as u32;
    [&size.to_be_bytes()[..], fourcc, payload].concat()
}

/// `strings`: the item's name and, for `mime`, its content type.
fn new_infe(id: u32, kind: &[u8; 4], strings: &[u8]) -> Vec<u8> {
    let id = (id as u16).to_be_bytes();
    make_box(
        b"infe",
        &[&[2, 0, 0, 0], &id[..], &[0, 0], kind, strings].concat(),
    )
}

/// Version 0 with 4-byte offsets and one extent per item, the only kind the
/// ComfyUI frontend reads. `locations`: `(item, offset into mdat, length)`.
fn new_iloc(locations: &[(u32, usize, usize)], mdat_start: usize) -> Result<Vec<u8>, String> {
    let mut b = vec![0, 0, 0, 0, 0x44, 0];
    b.extend((locations.len() as u16).to_be_bytes());
    for &(id, offset, len) in locations {
        b.extend((id as u16).to_be_bytes());
        b.extend([0, 0, 0, 1]); // data reference, extent count
        for v in [mdat_start + offset, len] {
            b.extend(u32::try_from(v).map_err(|_| "file too big")?.to_be_bytes());
        }
    }
    Ok(make_box(b"iloc", &b))
}

fn new_iref(refs: &[ItemRef]) -> Vec<u8> {
    let mut b = vec![0; 4];
    for r in refs {
        let ids: Vec<u8> =
            r.to.iter()
                .flat_map(|&id| (id as u16).to_be_bytes())
                .collect();
        let from = (r.from as u16).to_be_bytes();
        let count = (r.to.len() as u16).to_be_bytes();
        b.extend(make_box(&r.kind, &[&from[..], &count, &ids].concat()));
    }
    make_box(b"iref", &b)
}
