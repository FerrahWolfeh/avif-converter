//! # AVIF image serializer (muxer)
//!
//! ## Usage
//!
//! 1. Compress pixels using an AV1 encoder, such as [rav1e](https://lib.rs/rav1e). [libaom](https://lib.rs/libaom-sys) works too.
//!
//! 2. Call `avif_serialize::serialize_to_vec(av1_data, None, width, height, 8)`
//!
//! See [cavif](https://github.com/kornelski/cavif-rs) for a complete implementation.
#![allow(dead_code)]

mod boxes;
pub mod constants;
mod writer;

use arrayvec::ArrayVec;
use std::io;

use crate::encoders::avif::format::boxes::*;

/// Config for the serialization (allows setting advanced image properties).
///
/// See [`Aviffy::new`].
pub struct Aviffy {
    premultiplied_alpha: bool,
    colr: ColrBox,
    min_seq_profile: u8,
    chroma_subsampling: (bool, bool),
    monochrome: bool,
    width: u32,
    height: u32,
    bit_depth: u8,
    /// AV1 `seq_level_idx` written in `av1C`; must match the bitstream.
    level_idx: u8,
    exif: Option<Vec<u8>>,
    xmp: Option<Vec<u8>>,
    icc: Option<Vec<u8>>,
}

/// How an image is split into equally sized, separately coded tiles (an
/// `ImageGrid` derived item). Tiles go in row-major order; the right and
/// bottom ones are cropped to the image size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridLayout {
    pub cols: u32,
    pub rows: u32,
    pub tile_width: u32,
    pub tile_height: u32,
}

impl GridLayout {
    pub fn tiles(&self) -> usize {
        (self.cols * self.rows) as usize
    }

    /// The tiles reach past the image, but no tile lies wholly outside it
    /// (MIAF requires that) and there are at most 256 per side.
    fn covers(&self, width: u32, height: u32) -> bool {
        let fits = |n: u32, tile: u32, len: u32| {
            (1..=256).contains(&n) && tile > 0 && n * tile >= len && (n - 1) * tile < len
        };
        fits(self.cols, self.tile_width, width) && fits(self.rows, self.tile_height, height)
    }

    /// The `grid` item's payload (ISO/IEC 23008-12, ImageGrid).
    fn descriptor(&self, width: u32, height: u32) -> Vec<u8> {
        let large = width > u32::from(u16::MAX) || height > u32::from(u16::MAX);
        let mut d = vec![
            0,
            u8::from(large),
            (self.rows - 1) as u8,
            (self.cols - 1) as u8,
        ];
        for v in [width, height] {
            if large {
                d.extend_from_slice(&v.to_be_bytes());
            } else {
                d.extend_from_slice(&(v as u16).to_be_bytes());
            }
        }
        d
    }
}

/// Makes an AVIF file given encoded AV1 data (create the data with [`rav1e`](https://lib.rs/rav1e))
///
/// `color_av1_data` is already-encoded AV1 image data for the color channels (YUV, RGB, etc.).
/// [You can parse this information out of AV1 payload with `avif-parse`](https://docs.rs/avif-parse/latest/avif_parse/struct.AV1Metadata.html).
///
/// The color image should have been encoded without chroma subsampling AKA YUV444 (`Cs444` in `rav1e`)
/// AV1 handles full-res color so effortlessly, you should never need chroma subsampling ever again.
///
/// Optional `alpha_av1_data` is a monochrome image (`rav1e` calls it "YUV400"/`Cs400`) representing transparency.
/// Alpha adds a lot of header bloat, so don't specify it unless it's necessary.
///
/// `width`/`height` is image size in pixels. It must of course match the size of encoded image data.
/// `depth_bits` should be 8, 10 or 12, depending on how the image was encoded.
///
/// Color and alpha must have the same dimensions and depth.
///
/// Data is written (streamed) to `into_output`.
pub fn serialize<W: io::Write>(
    into_output: W,
    color_av1_data: &[u8],
    alpha_av1_data: Option<&[u8]>,
    width: u32,
    height: u32,
    depth_bits: u8,
) -> io::Result<()> {
    Aviffy::new()
        .set_width(width)
        .set_height(height)
        .set_bit_depth(depth_bits)
        .write_slice(into_output, color_av1_data, alpha_av1_data)
}

impl Default for Aviffy {
    fn default() -> Self {
        Self::new()
    }
}

impl Aviffy {
    /// You will have to set image properties to match the AV1 bitstream.
    ///
    /// [You can get this information out of the AV1 payload with `avif-parse`](https://docs.rs/avif-parse/latest/avif_parse/struct.AV1Metadata.html).
    #[inline]
    #[must_use]
    pub fn new() -> Self {
        Self {
            premultiplied_alpha: false,
            min_seq_profile: 1,
            chroma_subsampling: (false, false),
            monochrome: false,
            width: 0,
            height: 0,
            bit_depth: 0,
            level_idx: 31,
            colr: Default::default(),
            exif: None,
            xmp: None,
            icc: None,
        }
    }

    /// If set, must match the AV1 color payload, and will result in `colr` box added to AVIF.
    /// Defaults to BT.601, because that's what Safari assumes when `colr` is missing.
    /// Other browsers are smart enough to read this from the AV1 payload instead.
    #[inline]
    pub fn set_matrix_coefficients(
        &mut self,
        matrix_coefficients: constants::MatrixCoefficients,
    ) -> &mut Self {
        self.colr.matrix_coefficients = matrix_coefficients;
        self
    }

    #[doc(hidden)]
    pub fn matrix_coefficients(
        &mut self,
        matrix_coefficients: constants::MatrixCoefficients,
    ) -> &mut Self {
        self.set_matrix_coefficients(matrix_coefficients)
    }

    /// If set, must match the AV1 color payload, and will result in `colr` box added to AVIF.
    /// Defaults to sRGB.
    #[inline]
    pub fn set_transfer_characteristics(
        &mut self,
        transfer_characteristics: constants::TransferCharacteristics,
    ) -> &mut Self {
        self.colr.transfer_characteristics = transfer_characteristics;
        self
    }

    #[doc(hidden)]
    pub fn transfer_characteristics(
        &mut self,
        transfer_characteristics: constants::TransferCharacteristics,
    ) -> &mut Self {
        self.set_transfer_characteristics(transfer_characteristics)
    }

    /// If set, must match the AV1 color payload, and will result in `colr` box added to AVIF.
    /// Defaults to sRGB/Rec.709.
    #[inline]
    pub fn set_color_primaries(&mut self, color_primaries: constants::ColorPrimaries) -> &mut Self {
        self.colr.color_primaries = color_primaries;
        self
    }

    #[doc(hidden)]
    pub fn color_primaries(&mut self, color_primaries: constants::ColorPrimaries) -> &mut Self {
        self.set_color_primaries(color_primaries)
    }

    /// If set, must match the AV1 color payload, and will result in `colr` box added to AVIF.
    /// Defaults to full.
    #[inline]
    pub fn set_full_color_range(&mut self, full_range: bool) -> &mut Self {
        self.colr.full_range_flag = full_range;
        self
    }

    #[doc(hidden)]
    pub fn full_color_range(&mut self, full_range: bool) -> &mut Self {
        self.set_full_color_range(full_range)
    }

    /// Makes an AVIF file given encoded AV1 data (create the data with [`rav1e`](https://lib.rs/rav1e))
    ///
    /// `color_av1_data` is already-encoded AV1 image data for the color channels (YUV, RGB, etc.).
    /// The color image should have been encoded without chroma subsampling AKA YUV444 (`Cs444` in `rav1e`)
    /// AV1 handles full-res color so effortlessly, you should never need chroma subsampling ever again.
    ///
    /// Optional `alpha_av1_data` is a monochrome image (`rav1e` calls it "YUV400"/`Cs400`) representing transparency.
    /// Alpha adds a lot of header bloat, so don't specify it unless it's necessary.
    ///
    /// `width`/`height` is image size in pixels. It must of course match the size of encoded image data.
    /// `depth_bits` should be 8, 10 or 12, depending on how the image has been encoded in AV1.
    ///
    /// Color and alpha must have the same dimensions and depth.
    ///
    /// Data is written (streamed) to `into_output`.
    #[inline]
    pub fn write<W: io::Write>(
        &self,
        into_output: W,
        color_av1_data: &[u8],
        alpha_av1_data: Option<&[u8]>,
        width: u32,
        height: u32,
        depth_bits: u8,
    ) -> io::Result<()> {
        let alpha = alpha_av1_data.as_ref().map(std::slice::from_ref);
        self.make_boxes(
            std::slice::from_ref(&color_av1_data),
            alpha,
            None,
            width,
            height,
            depth_bits,
        )?
        .write(into_output)
    }

    /// See [`Self::write`]
    #[inline]
    pub fn write_slice<W: io::Write>(
        &self,
        into_output: W,
        color_av1_data: &[u8],
        alpha_av1_data: Option<&[u8]>,
    ) -> io::Result<()> {
        let alpha = alpha_av1_data.as_ref().map(std::slice::from_ref);
        self.make_boxes(
            std::slice::from_ref(&color_av1_data),
            alpha,
            None,
            self.width,
            self.height,
            self.bit_depth,
        )?
        .write(into_output)
    }

    /// Image data for [`AvifFile`]: one AV1 item, or a `grid` of them.
    fn make_boxes<'data>(
        &'data self,
        color: &'data [&'data [u8]],
        alpha: Option<&'data [&'data [u8]]>,
        grid: Option<(GridLayout, &'data [u8])>,
        width: u32,
        height: u32,
        depth_bits: u8,
    ) -> io::Result<AvifFile<'data>> {
        let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidInput, msg);
        if ![8, 10, 12].contains(&depth_bits) {
            return Err(invalid("depth must be 8/10/12"));
        }
        let tiles = grid.map_or(1, |(g, _)| g.tiles());
        if color.len() != tiles || alpha.is_some_and(|a| a.len() != tiles) {
            return Err(invalid("number of AV1 payloads doesn't match the grid"));
        }

        let mut image_items = Vec::new();
        let mut iloc_items = Vec::new();
        let mut ipma_entries = Vec::new();
        let mut irefs = Vec::new();
        let mut ipco = IpcoBox::new();
        let color_image_id = 1;
        let alpha_image_id = 2;
        let exif_id = 3;
        // Grid tiles: colour ones, then alpha ones.
        let tile_ids = |first: u16| first..first + tiles as u16;
        let color_tile_ids = tile_ids(4);
        let alpha_tile_ids = tile_ids(4 + tiles as u16);
        // After every tile id, so the ids above stay as they were.
        let xmp_id = alpha_tile_ids.end;
        const ESSENTIAL_BIT: u8 = 0x80;
        let color_depth_bits = depth_bits;
        let alpha_depth_bits = depth_bits; // Sadly, the spec requires these to match.
        let mut push = |prop| ipco.push(prop).ok_or(io::ErrorKind::InvalidInput);

        let ispe_prop = push(IpcoProp::Ispe(IspeBox { width, height }))?;
        // Each tile is a whole AV1 image of the tile's size.
        let tile_ispe_prop = match grid {
            Some((g, _)) => push(IpcoProp::Ispe(IspeBox {
                width: g.tile_width,
                height: g.tile_height,
            }))?,
            None => ispe_prop,
        };

        // This is redundant, but Chrome wants it, and checks that it matches :(
        let av1c_color_prop = push(IpcoProp::Av1C(Av1CBox {
            seq_profile: self
                .min_seq_profile
                .max(if color_depth_bits >= 12 { 2 } else { 0 }),
            seq_level_idx_0: self.level_idx,
            seq_tier_0: false,
            high_bitdepth: color_depth_bits >= 10,
            twelve_bit: color_depth_bits >= 12,
            monochrome: self.monochrome,
            chroma_subsampling_x: self.chroma_subsampling.0,
            chroma_subsampling_y: self.chroma_subsampling.1,
            chroma_sample_position: 0,
        }))?;

        // Useless bloat
        let pixi_3 = push(IpcoProp::Pixi(PixiBox {
            channels: 3,
            depth: color_depth_bits,
        }))?;

        // Redundant info, already in AV1
        let colr_color_prop = push(IpcoProp::Colr(self.colr))?;
        // An item may have both: ICC for the colours, nclx for the matrix.
        let icc_prop = match &self.icc {
            Some(icc) => Some(push(IpcoProp::Icc(IccBox { icc: icc.clone() }))?),
            None => None,
        };
        let color_props = |props: &[u8]| props.iter().copied().chain(icc_prop).collect();

        let av1_item = |id, hidden| InfeBox {
            id,
            typ: FourCC(*b"av01"),
            name: "",
            hidden,
            content_type: "",
        };

        match grid {
            None => {
                image_items.push(av1_item(color_image_id, false));
                ipma_entries.push(IpmaEntry {
                    item_id: color_image_id,
                    prop_ids: color_props(&[
                        ispe_prop,
                        av1c_color_prop | ESSENTIAL_BIT,
                        pixi_3,
                        colr_color_prop,
                    ]),
                });
            }
            Some((_, descriptor)) => {
                image_items.push(InfeBox {
                    id: color_image_id,
                    typ: FourCC(*b"grid"),
                    name: "",
                    hidden: false,
                    content_type: "",
                });
                ipma_entries.push(IpmaEntry {
                    item_id: color_image_id,
                    prop_ids: color_props(&[ispe_prop, pixi_3, colr_color_prop]),
                });
                iloc_items.push(IlocItem {
                    id: color_image_id,
                    extents: [IlocExtent { data: descriptor }],
                });
                for id in color_tile_ids.clone() {
                    image_items.push(av1_item(id, true));
                    ipma_entries.push(IpmaEntry {
                        item_id: id,
                        prop_ids: color_props(&[
                            tile_ispe_prop,
                            av1c_color_prop | ESSENTIAL_BIT,
                            pixi_3,
                            colr_color_prop,
                        ]),
                    });
                }
                irefs.push(IrefEntryBox {
                    from_id: color_image_id,
                    to_ids: color_tile_ids.clone().collect(),
                    typ: FourCC(*b"dimg"),
                });
            }
        }

        if let Some(exif_data) = self.exif.as_deref() {
            image_items.push(InfeBox {
                id: exif_id,
                typ: FourCC(*b"Exif"),
                name: "",
                hidden: false,
                content_type: "",
            });

            iloc_items.push(IlocItem {
                id: exif_id,
                extents: [IlocExtent { data: exif_data }],
            });

            irefs.push(IrefEntryBox {
                from_id: exif_id,
                to_ids: vec![color_image_id],
                typ: FourCC(*b"cdsc"),
            });
        }

        if let Some(xmp_data) = self.xmp.as_deref() {
            image_items.push(InfeBox {
                id: xmp_id,
                typ: FourCC(*b"mime"),
                name: "XMP",
                hidden: false,
                content_type: "application/rdf+xml",
            });
            iloc_items.push(IlocItem {
                id: xmp_id,
                extents: [IlocExtent { data: xmp_data }],
            });
            irefs.push(IrefEntryBox {
                from_id: xmp_id,
                to_ids: vec![color_image_id],
                typ: FourCC(*b"cdsc"),
            });
        }

        if let Some(alpha) = alpha {
            irefs.push(IrefEntryBox {
                from_id: alpha_image_id,
                to_ids: vec![color_image_id],
                typ: FourCC(*b"auxl"),
            });

            if self.premultiplied_alpha {
                irefs.push(IrefEntryBox {
                    from_id: color_image_id,
                    to_ids: vec![alpha_image_id],
                    typ: FourCC(*b"prem"),
                });
            }

            let av1c_alpha_prop = push(IpcoProp::Av1C(Av1CBox {
                seq_profile: if alpha_depth_bits >= 12 { 2 } else { 0 },
                seq_level_idx_0: self.level_idx,
                seq_tier_0: false,
                high_bitdepth: alpha_depth_bits >= 10,
                twelve_bit: alpha_depth_bits >= 12,
                monochrome: true,
                chroma_subsampling_x: true,
                chroma_subsampling_y: true,
                chroma_sample_position: 0,
            }))?;

            // So pointless
            let pixi_1 = push(IpcoProp::Pixi(PixiBox {
                channels: 1,
                depth: alpha_depth_bits,
            }))?;

            // that's a silly way to add 1 bit of information, isn't it?
            let auxc_prop = push(IpcoProp::AuxC(AuxCBox {
                urn: "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha",
            }))?;

            match grid {
                None => {
                    image_items.push(av1_item(alpha_image_id, false));
                    ipma_entries.push(IpmaEntry {
                        item_id: alpha_image_id,
                        prop_ids: from_array([
                            ispe_prop,
                            av1c_alpha_prop | ESSENTIAL_BIT,
                            auxc_prop,
                            pixi_1,
                        ]),
                    });
                }
                Some((_, descriptor)) => {
                    image_items.push(InfeBox {
                        id: alpha_image_id,
                        typ: FourCC(*b"grid"),
                        name: "",
                        hidden: false,
                        content_type: "",
                    });
                    ipma_entries.push(IpmaEntry {
                        item_id: alpha_image_id,
                        prop_ids: from_array([ispe_prop, auxc_prop, pixi_1]),
                    });
                    iloc_items.push(IlocItem {
                        id: alpha_image_id,
                        extents: [IlocExtent { data: descriptor }],
                    });
                    for id in alpha_tile_ids.clone() {
                        image_items.push(av1_item(id, true));
                        ipma_entries.push(IpmaEntry {
                            item_id: id,
                            prop_ids: from_array([
                                tile_ispe_prop,
                                av1c_alpha_prop | ESSENTIAL_BIT,
                                pixi_1,
                            ]),
                        });
                    }
                    irefs.push(IrefEntryBox {
                        from_id: alpha_image_id,
                        to_ids: alpha_tile_ids.clone().collect(),
                        typ: FourCC(*b"dimg"),
                    });
                }
            }

            // Use interleaved color and alpha, with alpha first.
            // Makes it possible to display partial image.
            let ids = if grid.is_some() {
                alpha_tile_ids
            } else {
                alpha_image_id..alpha_image_id + 1
            };
            for (id, data) in ids.zip(alpha) {
                iloc_items.push(IlocItem {
                    id,
                    extents: [IlocExtent { data }],
                });
            }
        }

        let ids = if grid.is_some() {
            color_tile_ids
        } else {
            color_image_id..color_image_id + 1
        };
        for (id, data) in ids.zip(color) {
            iloc_items.push(IlocItem {
                id,
                extents: [IlocExtent { data }],
            });
        }

        // ipma must list items by increasing id; libavif (and so Android)
        // rejects the file otherwise. Alpha grids interleave the ids above.
        ipma_entries.sort_by_key(|e| e.item_id);

        Ok(AvifFile {
            ftyp: FtypBox {
                major_brand: FourCC(*b"avif"),
                minor_version: 0,
                // No profile brand (MA1B/MA1A): the default 4:4:4 output is
                // High profile, and the level isn't always one they allow.
                compatible_brands: [FourCC(*b"avif"), FourCC(*b"mif1"), FourCC(*b"miaf")]
                    .into_iter()
                    .collect(),
            },
            meta: MetaBox {
                hdlr: HdlrBox {},
                iinf: IinfBox { items: image_items },
                pitm: PitmBox(color_image_id),
                iloc: IlocBox {
                    absolute_offset_start: None,
                    items: iloc_items,
                },
                iprp: IprpBox {
                    ipco,
                    // It's not enough to define these properties,
                    // they must be assigned to the image
                    ipma: IpmaBox {
                        entries: ipma_entries,
                    },
                },
                iref: IrefBox { entries: irefs },
            },
            // Here's the actual data. If HEIF wasn't such a kitchen sink, this
            // would have been the only data this file needs.
            mdat: MdatBox,
        })
    }

    /// Panics if the input arguments were invalid. Use [`Self::write`] to handle the errors.
    #[must_use]
    #[track_caller]
    pub fn to_vec(
        &self,
        color_av1_data: &[u8],
        alpha_av1_data: Option<&[u8]>,
        width: u32,
        height: u32,
        depth_bits: u8,
    ) -> Vec<u8> {
        let alpha = alpha_av1_data.as_ref().map(std::slice::from_ref);
        let mut file = self
            .make_boxes(
                std::slice::from_ref(&color_av1_data),
                alpha,
                None,
                width,
                height,
                depth_bits,
            )
            .unwrap();
        let mut out = Vec::new();
        file.write_to_vec(&mut out).unwrap();
        out
    }

    /// Like [`Self::to_vec`], for an image coded as a grid of tiles.
    ///
    /// `color_tiles` (and `alpha_tiles`) are the AV1 payloads of each tile in
    /// row-major order, all of `layout`'s tile size. `width`/`height` is the
    /// size of the whole image, which crops the right and bottom tiles.
    pub fn to_vec_grid(
        &self,
        layout: GridLayout,
        color_tiles: &[&[u8]],
        alpha_tiles: Option<&[&[u8]]>,
        width: u32,
        height: u32,
        depth_bits: u8,
    ) -> io::Result<Vec<u8>> {
        if !layout.covers(width, height) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "grid tiles don't cover the image exactly",
            ));
        }
        let descriptor = layout.descriptor(width, height);
        let mut file = self.make_boxes(
            color_tiles,
            alpha_tiles,
            Some((layout, &descriptor)),
            width,
            height,
            depth_bits,
        )?;
        let mut out = Vec::new();
        file.write_to_vec(&mut out)?;
        Ok(out)
    }

    /// `(false, false)` is 4:4:4
    /// `(true, true)` is 4:2:0
    ///
    /// `chroma_sample_position` is always 0. Don't use chroma subsampling with AVIF.
    #[inline]
    pub fn set_chroma_subsampling(&mut self, subsampled_xy: (bool, bool)) -> &mut Self {
        self.chroma_subsampling = subsampled_xy;
        self
    }

    /// Set whether the image is monochrome (grayscale).
    /// This is used to set the `monochrome` flag in the AV1 sequence header.
    #[inline]
    pub fn set_monochrome(&mut self, monochrome: bool) -> &mut Self {
        self.monochrome = monochrome;
        self
    }

    /// Set exif metadata to be included in the AVIF file as a separate item.
    /// Empty data means no Exif item.
    #[inline]
    pub fn set_exif(&mut self, exif: Vec<u8>) -> &mut Self {
        self.exif = (!exif.is_empty()).then_some(exif);
        self
    }

    /// Set XMP metadata (an RDF/XML packet) to be included as a `mime` item.
    /// Empty data means no XMP item.
    #[inline]
    pub fn set_xmp(&mut self, xmp: Vec<u8>) -> &mut Self {
        self.xmp = (!xmp.is_empty()).then_some(xmp);
        self
    }

    /// Set the ICC profile of the colour image. Empty data means none.
    #[inline]
    pub fn set_icc(&mut self, icc: Vec<u8>) -> &mut Self {
        self.icc = (!icc.is_empty()).then_some(icc);
        self
    }

    /// AV1 level (`seq_level_idx`, 31 = no level) of the coded images; must
    /// match their sequence headers. Defaults to 31.
    #[inline]
    pub fn set_level(&mut self, level_idx: u8) -> &mut Self {
        self.level_idx = level_idx;
        self
    }

    /// Sets minimum required
    ///
    /// Higher bit depth may increase this
    #[inline]
    pub fn set_seq_profile(&mut self, seq_profile: u8) -> &mut Self {
        self.min_seq_profile = seq_profile;
        self
    }

    #[inline]
    pub fn set_width(&mut self, width: u32) -> &mut Self {
        self.width = width;
        self
    }

    #[inline]
    pub fn set_height(&mut self, height: u32) -> &mut Self {
        self.height = height;
        self
    }

    /// 8, 10 or 12.
    #[inline]
    pub fn set_bit_depth(&mut self, bit_depth: u8) -> &mut Self {
        self.bit_depth = bit_depth;
        self
    }

    /// Set whether image's colorspace uses premultiplied alpha, i.e. RGB channels were multiplied by their alpha value,
    /// so that transparent areas are all black. Image decoders will be instructed to undo the premultiplication.
    ///
    /// Premultiplied alpha images usually compress better and tolerate heavier compression, but
    /// may not be supported correctly by less capable AVIF decoders.
    ///
    /// This just sets the configuration property. The pixel data must have already been processed before compression.
    /// If a decoder displays semitransparent colors too dark, it doesn't support premultiplied alpha.
    /// If a decoder displays semitransparent colors too bright, you didn't premultiply the colors before encoding.
    ///
    /// If you're not using premultiplied alpha, consider bleeding RGB colors into transparent areas,
    /// otherwise there may be unwanted outlines around edges of transparency.
    #[inline]
    pub fn set_premultiplied_alpha(&mut self, is_premultiplied: bool) -> &mut Self {
        self.premultiplied_alpha = is_premultiplied;
        self
    }

    #[doc(hidden)]
    pub fn premultiplied_alpha(&mut self, is_premultiplied: bool) -> &mut Self {
        self.set_premultiplied_alpha(is_premultiplied)
    }
}

#[inline(always)]
fn from_array<const L1: usize, const L2: usize, T: Copy>(array: [T; L1]) -> ArrayVec<T, L2> {
    assert!(L1 <= L2);
    let mut tmp = ArrayVec::new_const();
    let _ = tmp.try_extend_from_slice(&array);
    tmp
}

/// See [`serialize`] for description. This one makes a `Vec` instead of using `io::Write`.
#[must_use]
#[track_caller]
pub fn serialize_to_vec(
    color_av1_data: &[u8],
    alpha_av1_data: Option<&[u8]>,
    width: u32,
    height: u32,
    depth_bits: u8,
) -> Vec<u8> {
    Aviffy::new().to_vec(color_av1_data, alpha_av1_data, width, height, depth_bits)
}
