//! Decodes AVIF files: the container with our own parser (`grid` images
//! included, which the `image` crate can't open) and the AV1 images with
//! dav1d. YUV→RGB is done here, from what the bitstream says, so a score
//! measures the encode and not some decoder's colour handling.

use color_eyre::eyre::{bail, eyre, Result};
use dav1d::pixel::{MatrixCoefficients, YUVRange};
use dav1d::{PixelLayout, PlanarImageComponent};
use image::{DynamicImage, ImageBuffer};

use crate::isobmff::{self, CodedImage, Transform};

/// Decodes an AVIF file to RGB(A): 8 bits per channel for 8-bit images,
/// 16 for 10 and 12-bit ones. Turned the way the container says to show it.
pub fn decode_avif(data: &[u8]) -> Result<DynamicImage> {
    let coded = isobmff::coded_images(data).map_err(|e| eyre!("AVIF: {e}"))?;
    let mut color = Planes::decode(&coded.color)?;
    if color.matrix == MatrixCoefficients::Unspecified {
        color.matrix = container_matrix(data);
    }
    let alpha = coded.alpha.as_ref().map(Planes::decode).transpose()?;
    if alpha
        .as_ref()
        .is_some_and(|a| (a.width, a.height) != (color.width, color.height))
    {
        bail!("AVIF: alpha and colour differ in size");
    }

    let rgb = color.to_rgb()?;
    let alpha = alpha.map(|a| a.normalised(0));
    let (w, h) = (color.width as u32, color.height as u32);
    let pixels = rgb.as_chunks::<3>().0.iter().enumerate();
    let mut image = match (color.depth > 8, alpha) {
        (false, None) => DynamicImage::ImageRgb8(ImageBuffer::from_vec(w, h, to_u8(&rgb)).unwrap()),
        (true, None) => {
            DynamicImage::ImageRgb16(ImageBuffer::from_vec(w, h, to_u16(&rgb)).unwrap())
        }
        (high, Some(alpha)) => {
            let rgba: Vec<f32> = pixels
                .flat_map(|(i, p)| [p[0], p[1], p[2], alpha[i]])
                .collect();
            if high {
                DynamicImage::ImageRgba16(ImageBuffer::from_vec(w, h, to_u16(&rgba)).unwrap())
            } else {
                DynamicImage::ImageRgba8(ImageBuffer::from_vec(w, h, to_u8(&rgba)).unwrap())
            }
        }
    };
    for transform in isobmff::metadata(data).transforms {
        image = match transform {
            Transform::Rotate(0) => image,
            Transform::Rotate(1) => image.rotate270(),
            Transform::Rotate(2) => image.rotate180(),
            Transform::Rotate(_) => image.rotate90(),
            Transform::FlipVertical => image.flipv(),
            Transform::FlipHorizontal => image.fliph(),
        };
    }
    Ok(image)
}

/// The matrix for a bitstream that names none (common outside our encoder):
/// the container's `nclx`, or BT.601 as libavif and browsers assume.
fn container_matrix(data: &[u8]) -> MatrixCoefficients {
    let matrix = isobmff::parse_bytes(data).ok().and_then(|f| f.props.matrix);
    match matrix {
        Some(0) => MatrixCoefficients::Identity,
        Some(1) => MatrixCoefficients::BT709,
        Some(9) => MatrixCoefficients::BT2020NonConstantLuminance,
        _ => MatrixCoefficients::ST170M,
    }
}

fn to_u8(v: &[f32]) -> Vec<u8> {
    v.iter()
        .map(|&x| (x.clamp(0., 1.) * 255.).round() as u8)
        .collect()
}

fn to_u16(v: &[f32]) -> Vec<u16> {
    v.iter()
        .map(|&x| (x.clamp(0., 1.) * 65535.).round() as u16)
        .collect()
}

/// A decoded image (all tiles put together), samples as coded.
struct Planes {
    width: usize,
    height: usize,
    depth: usize,
    /// Y, or Y, U, V at full resolution.
    planes: Vec<Vec<u16>>,
    matrix: MatrixCoefficients,
    full_range: bool,
}

impl Planes {
    fn decode(coded: &CodedImage) -> Result<Self> {
        let (cols, rows) = (coded.grid.0 as usize, coded.grid.1 as usize);
        let mut out: Option<Self> = None;

        for (i, tile) in coded.tiles.iter().enumerate() {
            let pic = decode_av1(tile)?;
            let (tw, th) = (pic.width() as usize, pic.height() as usize);
            let (channels, sub_x, sub_y) = match pic.pixel_layout() {
                PixelLayout::I400 => (1, 0, 0),
                PixelLayout::I420 => (3, 1, 1),
                PixelLayout::I422 => (3, 1, 0),
                PixelLayout::I444 => (3, 0, 0),
            };
            let out = out.get_or_insert_with(|| {
                // A plain item may lack `ispe`; then the picture says its size.
                let (width, height) = match (coded.width, coded.height) {
                    (0, _) | (_, 0) if cols * rows == 1 => (tw, th),
                    (w, h) => (w as usize, h as usize),
                };
                Self {
                    width,
                    height,
                    depth: pic.bit_depth(),
                    planes: vec![vec![0; width * height]; channels],
                    matrix: pic.matrix_coefficients(),
                    full_range: pic.color_range() == YUVRange::Full,
                }
            });
            if out.planes.len() != channels || out.depth != pic.bit_depth() {
                bail!("AVIF: grid tiles are coded differently");
            }
            if tw * cols < out.width || th * rows < out.height {
                bail!("AVIF: grid tiles don't cover the image");
            }

            // Copy the part of the tile that lies inside the image.
            let (x0, y0) = ((i % cols) * tw, (i / cols) * th);
            let w = tw.min(out.width.saturating_sub(x0));
            let h = th.min(out.height.saturating_sub(y0));
            let components = [
                PlanarImageComponent::Y,
                PlanarImageComponent::U,
                PlanarImageComponent::V,
            ];
            for (c, (plane, component)) in out.planes.iter_mut().zip(components).enumerate() {
                let data = pic.plane(component);
                let stride = pic.stride(component) as usize;
                let (sx, sy) = if c == 0 { (0, 0) } else { (sub_x, sub_y) };
                let cw = tw.div_ceil(1 << sx);
                let ch = th.div_ceil(1 << sy);
                for y in 0..h {
                    let cy = (y >> sy).min(ch.saturating_sub(1));
                    let src = &data[cy * stride..];
                    let dst = &mut plane[(y0 + y) * out.width + x0..][..w];
                    if sx == 0 {
                        if out.depth > 8 {
                            for (d, s) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                                *d = u16::from_ne_bytes(*s);
                            }
                        } else {
                            for (d, &s) in dst.iter_mut().zip(src) {
                                *d = s.into();
                            }
                        }
                    } else if out.depth > 8 {
                        let samples = src.as_chunks::<2>().0;
                        for (x, d) in dst.iter_mut().enumerate() {
                            let cx = (x >> sx).min(cw.saturating_sub(1));
                            *d = u16::from_ne_bytes(samples[cx]);
                        }
                    } else {
                        for (x, d) in dst.iter_mut().enumerate() {
                            let cx = (x >> sx).min(cw.saturating_sub(1));
                            *d = src[cx].into();
                        }
                    }
                }
            }
        }
        out.ok_or_else(|| eyre!("AVIF: image has no tiles"))
    }

    /// Plane `p` scaled to 0..=1 (luma/alpha) or -0.5..=0.5 (chroma).
    fn normalised(&self, p: usize) -> Vec<f32> {
        let scale = (1u32 << (self.depth - 8)) as f32;
        let max = ((1u32 << self.depth) - 1) as f32;
        let chroma = p > 0;
        let (offset, range) = match (self.full_range, chroma) {
            (true, false) => (0., max),
            (true, true) => ((1u32 << (self.depth - 1)) as f32, max),
            (false, false) => (16. * scale, 219. * scale),
            (false, true) => (128. * scale, 224. * scale),
        };
        self.planes[p]
            .iter()
            .map(|&v| (f32::from(v) - offset) / range)
            .collect()
    }

    /// Interleaved RGB, 0..=1.
    fn to_rgb(&self) -> Result<Vec<f32>> {
        if self.planes.len() == 1 {
            let y = self.normalised(0);
            return Ok(y.iter().flat_map(|&v| [v, v, v]).collect());
        }
        let (y, u, v) = (self.normalised(0), self.normalised(1), self.normalised(2));
        let (kr, kb) = match self.matrix {
            MatrixCoefficients::Identity => {
                // G, B, R in the Y, U, V planes, chroma offset already removed.
                let out = y.iter().zip(&u).zip(&v);
                return Ok(out
                    .flat_map(|((&g, &b), &r)| [r + 0.5, g, b + 0.5])
                    .collect());
            }
            MatrixCoefficients::BT709 => (0.2126, 0.0722),
            MatrixCoefficients::BT470BG | MatrixCoefficients::ST170M => (0.299, 0.114),
            MatrixCoefficients::BT2020NonConstantLuminance => (0.2627, 0.0593),
            m => return Err(eyre!("AVIF: matrix coefficients {m:?} not supported")),
        };
        let kg = 1. - kr - kb;
        Ok(y.iter()
            .zip(&u)
            .zip(&v)
            .flat_map(|((&y, &cb), &cr)| {
                let r = y + 2. * (1. - kr) * cr;
                let b = y + 2. * (1. - kb) * cb;
                let g = (y - kr * r - kb * b) / kg;
                [r, g, b]
            })
            .collect())
    }
}

/// Decodes one AV1 still image.
fn decode_av1(data: &[u8]) -> Result<dav1d::Picture> {
    let mut settings = dav1d::Settings::new();
    // Hand the picture out right away instead of queueing for frame threads.
    settings.set_max_frame_delay(1);
    let mut decoder = dav1d::Decoder::with_settings(&settings)?;
    match decoder.send_data(data.to_vec(), None, None, None) {
        Ok(()) | Err(dav1d::Error::Again) => {}
        Err(e) => return Err(e.into()),
    }
    loop {
        match decoder.get_picture() {
            Err(dav1d::Error::Again) => match decoder.send_pending_data() {
                Ok(()) | Err(dav1d::Error::Again) => {}
                Err(e) => return Err(e.into()),
            },
            r => return Ok(r?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoders::avif::encode::{Channel, Encoder, GridMode, Preview, PreviewPlane, Stage};
    use crate::image_file::ImageFile;
    use image::GenericImageView;

    /// Encodes a gradient with our encoder and decodes it back.
    fn round_trip(w: u32, h: u32, alpha: u8, depth: u8, grid: GridMode) -> (DynamicImage, Vec<u8>) {
        let source = image::RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([(x * 255 / w) as u8, (y * 255 / h) as u8, 90, alpha])
        });
        let dir = std::env::temp_dir().join(format!(
            "avif-decoder-test-{}-{w}x{h}-{alpha}-{depth}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("img.png");
        source.save(&png).unwrap();
        let mut file = ImageFile::new_from_path(&png).unwrap();
        let encoder = Encoder::new()
            .with_quality(95.)
            .with_speed(10)
            .with_num_threads(4)
            .with_bit_depth(depth)
            .with_grid(grid);
        file.convert_to_avif_stored(encoder, false).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let decoded = decode_avif(&file.encoded_data).unwrap();
        (decoded, file.encoded_data.clone())
    }

    fn assert_close(decoded: &DynamicImage, w: u32, h: u32, alpha: u8) {
        assert_eq!(decoded.dimensions(), (w, h));
        let decoded = decoded.to_rgba8();
        // Corners and the middle, including the cropped edge of a grid.
        for (x, y) in [
            (0, 0),
            (w - 1, 0),
            (0, h - 1),
            (w - 1, h - 1),
            (w / 2, h / 2),
        ] {
            let p = decoded.get_pixel(x, y).0;
            let want = [(x * 255 / w) as u8, (y * 255 / h) as u8, 90, alpha];
            for (got, want) in p.iter().zip(want) {
                assert!(got.abs_diff(want) <= 6, "({x}, {y}): {p:?} vs {want:?}");
            }
        }
    }

    /// Made by ffmpeg: 4:2:0, limited range, solid red, no matrix named.
    #[test]
    fn assumes_bt601_when_no_matrix_is_named() {
        let avif = include_bytes!("testdata/unspecified_matrix.avif");
        let p = decode_avif(avif).unwrap().to_rgb8().get_pixel(32, 32).0;
        for (got, want) in p.iter().zip([255u8, 0, 0]) {
            assert!(got.abs_diff(want) <= 4, "{p:?}");
        }
    }

    #[test]
    fn decodes_single_images() {
        for depth in [8, 10] {
            for alpha in [255, 128] {
                let (decoded, _) = round_trip(130, 70, alpha, depth, GridMode::Off);
                assert_close(&decoded, 130, 70, alpha);
            }
        }
    }

    #[test]
    fn decodes_grids() {
        for alpha in [255, 128] {
            // 1300×700 in tiles of at most 512: 3×2 tiles, the last ones cropped.
            let (decoded, avif) = round_trip(1300, 700, alpha, 10, GridMode::MaxTile(512));
            let coded = isobmff::coded_images(&avif).unwrap();
            assert_eq!(coded.color.grid, (3, 2));
            assert_eq!(
                coded.alpha.map(|a| a.grid),
                (alpha != 255).then_some((3, 2))
            );
            assert_close(&decoded, 1300, 700, alpha);

            let parsed = isobmff::parse_bytes(&avif).unwrap();
            assert_ipma_ordered(&parsed.root_boxes);
            let props = parsed.props;
            assert_eq!((props.width, props.height), (1300, 700));
            assert_eq!(props.bit_depth, Some(10));
            assert_eq!(props.has_alpha, alpha != 255);
        }
    }

    /// libavif refuses files whose ipma doesn't go by increasing item id.
    fn assert_ipma_ordered(boxes: &[isobmff::BoxNode]) {
        for b in boxes {
            if let isobmff::BoxDetail::Ipma { entries } = &b.detail {
                let ids: Vec<u32> = entries.iter().map(|e| e.item_id).collect();
                assert!(ids.windows(2).all(|w| w[0] < w[1]), "ipma order: {ids:?}");
            }
            assert_ipma_ordered(&b.children);
        }
    }

    /// Per channel: how often each pixel came in a superblock, and the
    /// samples left by the last pass of each region.
    type Seen = (Vec<u32>, Vec<Vec<u16>>);

    /// Records what the encoder's preview hook shows.
    #[derive(Debug, Default)]
    struct Recorder {
        state: std::sync::Mutex<std::collections::HashMap<u8, Seen>>,
        width: usize,
        height: usize,
    }

    impl Recorder {
        fn with<R>(&self, channel: Channel, planes: usize, f: impl FnOnce(&mut Seen) -> R) -> R {
            let mut state = self.state.lock().unwrap();
            let n = self.width * self.height;
            f(state
                .entry(channel as u8)
                .or_insert_with(|| (vec![0; n], vec![vec![0; n]; planes])))
        }
    }

    impl Preview for Recorder {
        fn superblock(&self, channel: Channel, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
            self.with(channel, planes.len(), |(seen, _)| {
                for row in 0..planes[0].height {
                    for col in 0..planes[0].width {
                        seen[(y + row) * self.width + x + col] += 1;
                    }
                }
            });
        }

        fn region(
            &self,
            channel: Channel,
            _stage: Stage,
            x: usize,
            y: usize,
            planes: &[PreviewPlane<'_>],
        ) {
            self.with(channel, planes.len(), |(_, last)| {
                for (plane, out) in planes.iter().zip(last.iter_mut()) {
                    for row in 0..plane.height {
                        for col in 0..plane.width {
                            out[(y + row) * self.width + x + col] = plane.get(col, row);
                        }
                    }
                }
            });
        }
    }

    /// The preview hook covers every pixel once with superblocks, and its
    /// last pass is exactly what a decoder gets from the file.
    #[test]
    fn preview_matches_the_decoded_image() {
        let (w, h) = (700, 400);
        let rgba: Vec<rgb::RGBA<u8>> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                rgb::RGBA::new(
                    (x * 255 / w) as u8,
                    (y * 255 / h) as u8,
                    (x ^ y) as u8,
                    (x + y) as u8,
                )
            })
            .collect();
        let recorder = std::sync::Arc::new(Recorder {
            width: w,
            height: h,
            ..Default::default()
        });
        // Speed 8 and quality 60: deblocking, CDEF and loop restoration all
        // run. Tiles of at most 512: a 2×1 grid, the right tile padded.
        let avif = Encoder::new()
            .with_quality(60.)
            .with_speed(8)
            .with_num_threads(4)
            .with_grid(GridMode::MaxTile(512))
            .with_preview(recorder.clone())
            .encode_rgba(imgref::Img::new(&rgba[..], w, h))
            .unwrap()
            .avif_file;

        let coded = isobmff::coded_images(&avif).unwrap();
        assert_eq!(coded.color.grid, (2, 1));
        let state = recorder.state.lock().unwrap();
        for (channel, image) in [
            (Channel::Color, &coded.color),
            (Channel::Alpha, coded.alpha.as_ref().unwrap()),
        ] {
            let (seen, last) = &state[&(channel as u8)];
            assert!(
                seen.iter().all(|&n| n == 1),
                "{channel:?}: superblocks don't tile the image"
            );
            let decoded = Planes::decode(image).unwrap();
            assert_eq!(last.len(), decoded.planes.len());
            for (p, (got, want)) in last.iter().zip(&decoded.planes).enumerate() {
                assert!(
                    got == want,
                    "{channel:?} plane {p} differs from the decoded image"
                );
            }
        }
    }
}
