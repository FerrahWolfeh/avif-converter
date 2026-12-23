use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use color_eyre::eyre::Result;
use imgref::Img;
use log::trace;
use rav1e::prelude::*;
use rgb::{RGB, RGBA};

use crate::encoders::avif::format::{constants, Aviffy, GridLayout};

use super::alpha::{blurred_dirty_alpha, Component};

/// The newly-created image file + extra info FYI
#[non_exhaustive]
#[derive(Clone)]
pub struct EncodedImage {
    /// AVIF (HEIF+AV1) encoded image data
    pub avif_file: Vec<u8>,
    /// FYI: number of bytes of AV1 payload used for the color
    pub _color_byte_size: usize,
    /// FYI: number of bytes of AV1 payload used for the alpha channel
    pub _alpha_byte_size: usize,
}

/// rav1e's superblock size for our configuration (no 128×128 superblocks).
const SUPERBLOCK: usize = 64;

/// Whether to split the image into a `grid` of separately coded tiles.
///
/// Many decoders, Android's among them, refuse a single AV1 image bigger than
/// what their hardware handles (often AV1 level 5.1: 4096×2304-ish). Cameras
/// and libavif store big images as a grid of smaller ones instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridMode {
    /// Always one AV1 image.
    Off,
    /// A grid only for images too big to be safe as one AV1 image.
    #[default]
    Auto,
    /// A grid whenever the image is bigger than this many pixels on a side
    /// (a multiple of 64); tiles are at most this big.
    MaxTile(u32),
}

impl GridMode {
    /// Longest side and area that still go out as one AV1 image in `Auto`.
    /// The area is level 5.1's; the side keeps clear of decoders that only
    /// take 4096 pixels in either direction.
    const SAFE_SIDE: usize = 4096;
    const SAFE_AREA: usize = 8_912_896;
    /// Tile size `Auto` aims for.
    const AUTO_TILE: u32 = 2048;

    /// Whether an image this big should be a grid, for phones to open it.
    #[must_use]
    pub fn needs_grid(width: usize, height: usize) -> bool {
        Self::Auto.layout(width, height).is_some()
    }

    /// The tile layout for an image, or `None` for a single AV1 image.
    fn layout(self, width: usize, height: usize) -> Option<GridLayout> {
        let max_tile = match self {
            Self::Off => return None,
            Self::Auto => {
                let fits =
                    width.max(height) <= Self::SAFE_SIDE && width * height <= Self::SAFE_AREA;
                if fits {
                    return None;
                }
                Self::AUTO_TILE
            }
            Self::MaxTile(side) => side,
        } as usize;
        if width <= max_tile && height <= max_tile {
            return None;
        }
        // As few tiles as the limit allows, then the smallest whole number of
        // superblocks that still covers the side with that many: less padding.
        let split = |len: usize| {
            let tile = len
                .div_ceil(len.div_ceil(max_tile))
                .next_multiple_of(SUPERBLOCK);
            (len.div_ceil(tile) as u32, tile as u32)
        };
        let (cols, tile_width) = split(width);
        let (rows, tile_height) = split(height);
        Some(GridLayout {
            cols,
            rows,
            tile_width,
            tile_height,
        })
    }
}

impl std::str::FromStr for GridMode {
    type Err = String;

    /// `off`, `auto` or a maximum tile side, e.g. `2048`.
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "auto" => Ok(Self::Auto),
            n => match n.parse::<u32>() {
                Ok(side) if side >= 512 && side % SUPERBLOCK as u32 == 0 => Ok(Self::MaxTile(side)),
                _ => Err(format!(
                    "expected off, auto or a tile size (a multiple of 64, at least 512), got {s:?}"
                )),
            },
        }
    }
}

/// AV1 levels we pick from: `(seq_level_idx, max pixels, max width, max
/// height, max tiles, max tile columns)`, from the AV1 spec's annex A.
/// A still image has no rate limits that matter.
const LEVELS: [(u8, usize, usize, usize, usize, usize); 7] = [
    (0, 147_456, 2048, 1152, 8, 4),         // 2.0
    (1, 278_784, 2816, 1584, 8, 4),         // 2.1
    (4, 665_856, 4352, 2448, 16, 6),        // 3.0
    (5, 1_065_024, 5504, 3096, 16, 6),      // 3.1
    (8, 2_359_296, 6144, 3456, 32, 8),      // 4.0
    (12, 8_912_896, 8192, 4352, 64, 8),     // 5.0
    (16, 35_651_584, 16384, 8704, 128, 16), // 6.0
];

/// The lowest level for a `width`×`height` image, with its tile limits.
/// `(31, ..)` (no level) when even 6.0 is too small.
fn av1_level(width: usize, height: usize) -> (u8, usize, usize) {
    LEVELS
        .iter()
        .find(|l| width * height <= l.1 && width <= l.2 && height <= l.3)
        .map_or((31, 1024, 64), |l| (l.0, l.4, l.5))
}

/// Where one image is in its conversion. Shared with the UI: our own steps
/// are set here and in the pipeline, rav1e's from inside the encoder.
#[derive(Debug, Default)]
pub struct EncodeProgress {
    /// Superblock counter and frame pass, updated by rav1e.
    frame: Arc<FrameProgress>,
    /// Superblocks for the whole image (colour plus alpha); 0 until loaded.
    total: AtomicUsize,
    step: AtomicU8,
}

/// What [`EncodeProgress::stage`] reports, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Loading,
    /// rav1e is setting up a frame (colour or alpha).
    Preparing,
    Superblocks {
        done: usize,
        total: usize,
    },
    Deblocking,
    Cdef,
    Restoration,
    /// rav1e writes the frame; we wrap it in the AVIF container.
    Packaging,
    Scoring,
    Saving,
}

/// Our own steps; while `ENCODING`, rav1e's frame stage applies.
impl EncodeProgress {
    const LOADING: u8 = 0;
    const ENCODING: u8 = 1;
    const PACKAGING: u8 = 2;
    const SCORING: u8 = 3;
    const SAVING: u8 = 4;

    pub fn stage(&self) -> Stage {
        let load = |a: &AtomicU8| a.load(Ordering::Relaxed);
        match load(&self.step) {
            Self::LOADING => Stage::Loading,
            Self::ENCODING => match load(&self.frame.stage) {
                FrameProgress::SUPERBLOCKS => Stage::Superblocks {
                    done: self.frame.superblocks.load(Ordering::Relaxed),
                    total: self.total.load(Ordering::Relaxed),
                },
                FrameProgress::DEBLOCK => Stage::Deblocking,
                FrameProgress::CDEF => Stage::Cdef,
                FrameProgress::RESTORATION => Stage::Restoration,
                FrameProgress::WRITING => Stage::Packaging,
                _ => Stage::Preparing,
            },
            Self::PACKAGING => Stage::Packaging,
            Self::SCORING => Stage::Scoring,
            _ => Stage::Saving,
        }
    }

    /// Roughly how much is done, 0..=1: superblocks take most of the time.
    pub fn fraction(&self) -> f32 {
        match self.stage() {
            Stage::Loading => 0.,
            Stage::Scoring | Stage::Saving => 1.,
            // Keeps still while alpha or the next tile is being set up.
            _ => {
                let done = self.frame.superblocks.load(Ordering::Relaxed);
                let total = self.total.load(Ordering::Relaxed);
                (done as f32 / total.max(1) as f32).min(1.)
            }
        }
    }

    pub fn set_scoring(&self) {
        self.step.store(Self::SCORING, Ordering::Relaxed);
    }

    pub fn set_saving(&self) {
        self.step.store(Self::SAVING, Ordering::Relaxed);
    }

    /// Asks the encoder to stop early at the next superblock or filter pass.
    pub fn cancel(&self) {
        self.frame.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.frame.cancelled.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn superblocks(&self) -> (usize, usize) {
        let get = |a: &AtomicUsize| a.load(Ordering::Relaxed);
        (get(&self.frame.superblocks), get(&self.total))
    }
}

/// Watches an image being encoded: rav1e's reconstruction, which is what a
/// decoder will show, in image coordinates. With a grid, every tile is a
/// separate AV1 image, so a pass covers one tile; tiles go in row-major
/// order, colour first, then alpha.
///
/// Called from the encoding threads, several at once: copy what you need
/// and return; drop updates rather than wait, or the encoder waits too.
pub trait Preview: Send + Sync + std::fmt::Debug {
    /// Called once before any update: the image's size and the encoder's
    /// bit depth (8, 10 or 12), which the samples are in.
    fn start(&self, _width: usize, _height: usize, _bit_depth: u8) {}

    /// A superblock right after it was coded, before the loop filters, at
    /// (`x`, `y`) in the image. Y, Cb, Cr planes for colour; one for alpha.
    fn superblock(&self, channel: Channel, x: usize, y: usize, planes: &[PreviewPlane<'_>]);

    /// A region (the image, or a grid tile) at (`x`, `y`) after a
    /// frame-wide pass: `stage` is `Deblocking`, `Cdef` or `Restoration`.
    fn region(
        &self,
        channel: Channel,
        stage: Stage,
        x: usize,
        y: usize,
        planes: &[PreviewPlane<'_>],
    );
}

pub use rav1e::prelude::{PreviewPlane, PreviewSamples};

/// Which AV1 image a [`Preview`] update belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// YCbCr, BT.601 full range, at the encoder's bit depth.
    Color,
    /// One plane of alpha, full range.
    Alpha,
}

/// rav1e's preview hook for one AV1 image (a grid tile, or the image):
/// moves updates to image coordinates and crops away the tile's padding.
#[derive(Debug)]
struct TilePreview {
    inner: Arc<dyn Preview>,
    channel: Channel,
    /// Tile origin in the image, and the image size.
    origin: (usize, usize),
    image: (usize, usize),
}

impl TilePreview {
    /// `planes` cropped to the image, for a block at (`x`, `y`) in the tile;
    /// `None` when it lies wholly in the padding.
    fn crop<'a>(
        &self,
        x: usize,
        y: usize,
        planes: &[PreviewPlane<'a>],
    ) -> Option<(usize, usize, Vec<PreviewPlane<'a>>)> {
        let (ix, iy) = (self.origin.0 + x, self.origin.1 + y);
        let (w, h) = (self.image.0.checked_sub(ix)?, self.image.1.checked_sub(iy)?);
        if w == 0 || h == 0 {
            return None;
        }
        let planes = planes
            .iter()
            .map(|p| PreviewPlane {
                width: p.width.min((w + p.xdec) >> p.xdec),
                height: p.height.min((h + p.ydec) >> p.ydec),
                ..*p
            })
            .collect();
        Some((ix, iy, planes))
    }
}

impl EncodePreview for TilePreview {
    fn superblock(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        if let Some((x, y, planes)) = self.crop(x, y, planes) {
            self.inner.superblock(self.channel, x, y, &planes);
        }
    }

    fn frame(&self, stage: u8, planes: &[PreviewPlane<'_>]) {
        let stage = match stage {
            FrameProgress::DEBLOCK => Stage::Deblocking,
            FrameProgress::CDEF => Stage::Cdef,
            _ => Stage::Restoration,
        };
        if let Some((x, y, planes)) = self.crop(0, 0, planes) {
            self.inner.region(self.channel, stage, x, y, &planes);
        }
    }
}

/// Encoder config builder
#[derive(Debug, Clone)]
pub struct Encoder {
    /// 0-255 scale
    quantizer: u8,
    /// 0-255 scale
    alpha_quantizer: u8,
    /// rav1e preset 1 (slow) 10 (fast but crappy)
    speed: u8,
    /// How many threads should be used (0 = match core count).
    threads: usize,
    /// Bit-depth of image pixels
    bit_depth: u8,
    /// Exif data
    exif: Vec<u8>,
    /// XMP packet
    xmp: Vec<u8>,
    /// ICC profile
    icc: Vec<u8>,
    /// What the pixels are in when there's no ICC profile.
    color: (
        constants::ColorPrimaries,
        constants::TransferCharacteristics,
    ),
    grid: GridMode,
    progress: Option<Arc<EncodeProgress>>,
    preview: Option<Arc<dyn Preview>>,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

/// Builder methods
impl Encoder {
    /// Start here
    #[must_use]
    pub fn new() -> Self {
        Self {
            quantizer: quality_to_quantizer(80.),
            alpha_quantizer: quality_to_quantizer(80.),
            speed: 5,
            threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
            bit_depth: 10,
            exif: vec![],
            xmp: vec![],
            icc: vec![],
            color: (
                constants::ColorPrimaries::Bt709,
                constants::TransferCharacteristics::Srgb,
            ),
            grid: GridMode::default(),
            progress: None,
            preview: None,
        }
    }

    /// Quality `1..=100`. Panics if out of range.
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_quality(mut self, quality: f32) -> Self {
        assert!((1. ..=100.).contains(&quality));
        self.quantizer = quality_to_quantizer(quality);
        self
    }

    /// Quality for the alpha channel only. `1..=100`. Panics if out of range.
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_alpha_quality(mut self, quality: f32) -> Self {
        assert!((1. ..=100.).contains(&quality));
        self.alpha_quantizer = quality_to_quantizer(quality);
        self
    }

    /// `1..=10`. 1 = very very slow, but max compression.
    /// 10 = quick, but larger file sizes and lower quality.
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_speed(mut self, speed: u8) -> Self {
        assert!((1..=10).contains(&speed));
        self.speed = speed;
        self
    }

    /// Configures the number of encoder threads (0 = match core count).
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_num_threads(mut self, num_threads: usize) -> Self {
        self.threads = num_threads;
        self
    }

    /// Pixel bit depth. Panics if using an invalid number
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_bit_depth(mut self, depth: u8) -> Self {
        assert!([8, 10, 12].contains(&depth));
        self.bit_depth = depth;
        self
    }

    /// Reports encoding progress into `progress`.
    #[inline(always)]
    #[track_caller]
    #[must_use]
    pub fn with_progress(mut self, progress: Arc<EncodeProgress>) -> Self {
        self.progress = Some(progress);
        self
    }

    /// Shows the reconstruction while encoding; see [`Preview`].
    #[must_use]
    pub fn with_preview(mut self, preview: Arc<dyn Preview>) -> Self {
        self.preview = Some(preview);
        self
    }

    #[must_use]
    pub fn with_grid(mut self, grid: GridMode) -> Self {
        self.grid = grid;
        self
    }

    #[must_use]
    pub fn with_exif_data(mut self, exif: Vec<u8>) -> Self {
        self.exif = exif;
        self
    }

    /// Adds an XMP packet (RDF/XML) as the image's XMP item.
    #[must_use]
    pub fn with_xmp_data(mut self, xmp: Vec<u8>) -> Self {
        self.xmp = xmp;
        self
    }

    /// Embeds the ICC profile the pixels are in. Without one they are sRGB.
    #[must_use]
    pub fn with_icc_profile(mut self, icc: Vec<u8>) -> Self {
        self.icc = icc;
        self
    }

    /// Names the colours the pixels are in, sRGB by default. An ICC profile
    /// goes over this.
    #[must_use]
    pub fn with_color(
        mut self,
        primaries: constants::ColorPrimaries,
        transfer: constants::TransferCharacteristics,
    ) -> Self {
        self.color = (primaries, transfer);
        self
    }
}

/// Once done with config, call one of the `encode_*` functions
impl Encoder {
    /// Make a new AVIF image from RGBA pixels (non-premultiplied, alpha last)
    ///
    /// Make the `Img` for the `buffer` like this:
    ///
    /// ```rust,ignore
    /// Img::new(&pixels_rgba[..], width, height)
    /// ```
    ///
    /// If you have pixels as `u8` slice, then first do:
    ///
    /// ```rust,ignore
    /// use rgb::ComponentSlice;
    /// let pixels_rgba = pixels_u8.as_rgba();
    /// ```
    ///
    /// If all pixels are opaque, the alpha channel will be left out automatically.
    ///
    /// This function takes 8-bit inputs, but will generate an AVIF file using 10-bit depth.
    ///
    /// returns AVIF file with info about sizes about AV1 payload.
    pub fn encode_rgba(&self, buffer: Img<&[RGBA<u8>]>) -> Result<EncodedImage> {
        self.encode_translucent(buffer, 255., |a| a, |a| bitshift_16_bit(a, self.bit_depth))
    }

    /// Like [`Self::encode_rgba`], from 16-bit pixels (`0..=65535`).
    pub fn encode_rgba16(&self, buffer: Img<&[RGBA<u16>]>) -> Result<EncodedImage> {
        let scale = |a: u16, depth: u8| {
            let max = (1u32 << depth) - 1;
            ((u32::from(a) * max + 32767) / 65535) as u16
        };
        self.encode_translucent(
            buffer,
            65535.,
            |a| scale(a, 8) as u8,
            |a| scale(a, self.bit_depth),
        )
    }

    /// RGBA pixels whose components go up to `in_max`. `alpha8` and `alpha16`
    /// bring alpha to the encoder's bit depth.
    fn encode_translucent<T: Component + Into<f32>>(
        &self,
        in_buffer: Img<&[RGBA<T>]>,
        in_max: f32,
        alpha8: impl Fn(T) -> u8 + Sync,
        alpha16: impl Fn(T) -> u16 + Sync,
    ) -> Result<EncodedImage> {
        let new_alpha = blurred_dirty_alpha(in_buffer);
        let buffer = new_alpha.as_ref().map(|b| b.as_ref()).unwrap_or(in_buffer);

        let (width, height) = (buffer.width(), buffer.height());
        let px = |x: usize, y: usize| buffer[(x, y)];

        match self.bit_depth {
            8 => self.encode_raw_planes(
                width,
                height,
                |x, y| rgb_to_8_bit_ycbcr(px(x, y).rgb(), in_max),
                Some(|x, y| alpha8(px(x, y).a)),
            ),
            10 | 12 => self.encode_raw_planes(
                width,
                height,
                |x, y| rgb_to_16_bit_ycbcr(px(x, y).rgb(), in_max, self.bit_depth),
                Some(|x, y| alpha16(px(x, y).a)),
            ),
            _ => unimplemented!(),
        }
    }

    /// Make a new AVIF image from 8-bit RGB pixels.
    pub fn encode_rgb(&self, buffer: Img<&[RGB<u8>]>) -> Result<EncodedImage> {
        self.encode_opaque(buffer, 255.)
    }

    /// Make a new AVIF image from 16-bit RGB pixels (`0..=65535`), e.g. from
    /// float sources, so 10 and 12-bit output keeps their precision.
    pub fn encode_rgb16(&self, buffer: Img<&[RGB<u16>]>) -> Result<EncodedImage> {
        self.encode_opaque(buffer, 65535.)
    }

    /// RGB pixels whose components go up to `in_max`.
    fn encode_opaque<T: Copy + Into<f32> + Sync>(
        &self,
        buffer: Img<&[RGB<T>]>,
        in_max: f32,
    ) -> Result<EncodedImage> {
        let (width, height) = (buffer.width(), buffer.height());
        let px = |x: usize, y: usize| buffer[(x, y)];

        match self.bit_depth {
            8 => self.encode_raw_planes(
                width,
                height,
                |x, y| rgb_to_8_bit_ycbcr(px(x, y), in_max),
                None::<fn(usize, usize) -> u8>,
            ),
            10 | 12 => self.encode_raw_planes(
                width,
                height,
                |x, y| rgb_to_16_bit_ycbcr(px(x, y), in_max, self.bit_depth),
                None::<fn(usize, usize) -> u16>,
            ),
            _ => unimplemented!(),
        }
    }

    /// Encodes the image, as one AV1 image or a grid of them. `color` and
    /// `alpha` give the pixel at `(x, y)`, inside `width`×`height`.
    #[inline(never)]
    fn encode_raw_planes<P: Pixel + Default>(
        &self,
        width: usize,
        height: usize,
        color: impl Fn(usize, usize) -> [P; 3] + Sync,
        alpha: Option<impl Fn(usize, usize) -> P + Sync>,
    ) -> Result<EncodedImage> {
        // With an ICC profile, that says the colours; only the matrix counts.
        let (primaries, transfer) = if self.icc.is_empty() {
            self.color
        } else {
            (
                constants::ColorPrimaries::Unspecified,
                constants::TransferCharacteristics::Unspecified,
            )
        };
        let color_description = Some(ColorDescription {
            transfer_characteristics: av1_transfer(transfer),
            color_primaries: av1_primaries(primaries),
            matrix_coefficients: MatrixCoefficients::BT601,
        });

        let grid = self.grid.layout(width, height);
        let (tile_width, tile_height, cols, rows) = match grid {
            Some(g) => (
                g.tile_width as usize,
                g.tile_height as usize,
                g.cols as usize,
                g.rows as usize,
            ),
            None => (width, height, 1, 1),
        };
        let level = av1_level(tile_width, tile_height);

        let threads = self.threads;
        trace!("Initializing encoder with {threads} threads, {cols}×{rows} tiles.");

        // Set the total up front so the bar doesn't fall back when alpha starts.
        let progress = self.progress.as_ref().map(|p| {
            let superblocks =
                tile_width.div_ceil(SUPERBLOCK) * tile_height.div_ceil(SUPERBLOCK) * cols * rows;
            let encodes = if alpha.is_some() { 2 } else { 1 };
            p.total.store(superblocks * encodes, Ordering::Relaxed);
            p.step.store(EncodeProgress::ENCODING, Ordering::Relaxed);
            Arc::clone(&p.frame)
        });

        if let Some(preview) = &self.preview {
            preview.start(width, height, self.bit_depth);
        }

        let config = |quantizer: u8, chroma_sampling, color_description| Av1EncodeConfig {
            width: tile_width,
            height: tile_height,
            bit_depth: self.bit_depth.into(),
            quantizer: quantizer.into(),
            speed: SpeedTweaks::from_my_preset(self.speed),
            threads,
            level,
            chroma_sampling,
            color_description,
            progress: progress.clone(),
            preview: None,
        };
        // A config for the tile at `origin`, with its own preview hook.
        let for_tile = |config: &Av1EncodeConfig, channel, origin| Av1EncodeConfig {
            preview: self.preview.as_ref().map(|inner| {
                Arc::new(TilePreview {
                    inner: Arc::clone(inner),
                    channel,
                    origin,
                    image: (width, height),
                }) as Arc<dyn EncodePreview>
            }),
            ..config.clone()
        };
        // Tile origins in row-major order. Tiles past the right or bottom edge
        // repeat the edge pixels; the grid crops them away.
        let origins = || {
            (0..rows).flat_map(move |r| (0..cols).map(move |c| (c * tile_width, r * tile_height)))
        };
        let clamp = |(x0, y0): (usize, usize), x: usize, y: usize| {
            ((x0 + x).min(width - 1), (y0 + y).min(height - 1))
        };

        trace!("Encoding color channel");
        let color_config = config(self.quantizer, ChromaSampling::Cs444, color_description);
        let color_tiles = origins()
            .map(|origin| {
                encode_to_av1::<P>(&for_tile(&color_config, Channel::Color, origin), |frame| {
                    init_frame_color(tile_width, tile_height, threads, frame, |x, y| {
                        let (x, y) = clamp(origin, x, y);
                        color(x, y)
                    })
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let alpha_tiles = match &alpha {
            Some(alpha) => {
                trace!("Encoding alpha channel");
                let alpha_config = config(self.alpha_quantizer, ChromaSampling::Cs400, None);
                let tiles = origins()
                    .map(|origin| {
                        encode_to_av1::<P>(
                            &for_tile(&alpha_config, Channel::Alpha, origin),
                            |frame| {
                                init_frame_alpha_pix(
                                    tile_width,
                                    tile_height,
                                    threads,
                                    frame,
                                    |x, y| {
                                        let (x, y) = clamp(origin, x, y);
                                        alpha(x, y)
                                    },
                                )
                            },
                        )
                    })
                    .collect::<Result<Vec<_>>>()?;
                Some(tiles)
            }
            None => None,
        };

        if let Some(p) = &self.progress {
            p.step.store(EncodeProgress::PACKAGING, Ordering::Relaxed);
        }

        let mut aviffy = Aviffy::new();
        aviffy
            .set_matrix_coefficients(constants::MatrixCoefficients::Bt601)
            .set_premultiplied_alpha(false)
            .set_color_primaries(primaries)
            .set_transfer_characteristics(transfer)
            .set_icc(self.icc.clone())
            .set_level(level.0)
            .set_exif(self.exif.clone())
            .set_xmp(self.xmp.clone());

        fn slices(tiles: &[Vec<u8>]) -> Vec<&[u8]> {
            tiles.iter().map(Vec::as_slice).collect()
        }
        let color_slices = slices(&color_tiles);
        let alpha_slices = alpha_tiles.as_deref().map(slices);
        let avif_file = match grid {
            Some(layout) => aviffy.to_vec_grid(
                layout,
                &color_slices,
                alpha_slices.as_deref(),
                width as u32,
                height as u32,
                self.bit_depth,
            )?,
            None => aviffy.to_vec(
                color_slices[0],
                alpha_slices.as_ref().map(|a| a[0]),
                width as u32,
                height as u32,
                self.bit_depth,
            ),
        };
        let byte_size = |tiles: &[Vec<u8>]| tiles.iter().map(Vec::len).sum();

        Ok(EncodedImage {
            avif_file,
            _color_byte_size: byte_size(&color_tiles),
            _alpha_byte_size: alpha_tiles.as_deref().map_or(0, byte_size),
        })
    }
}

/// The container's colour codes as rav1e names them.
fn av1_primaries(p: constants::ColorPrimaries) -> ColorPrimaries {
    use constants::ColorPrimaries as P;
    match p {
        P::Bt709 => ColorPrimaries::BT709,
        P::Unspecified => ColorPrimaries::Unspecified,
        P::Bt601 => ColorPrimaries::BT601,
        P::Bt2020 => ColorPrimaries::BT2020,
        P::DciP3 => ColorPrimaries::SMPTE431,
        P::DisplayP3 => ColorPrimaries::SMPTE432,
    }
}

#[allow(deprecated)]
fn av1_transfer(t: constants::TransferCharacteristics) -> TransferCharacteristics {
    use constants::TransferCharacteristics as T;
    match t {
        T::Bt709 => TransferCharacteristics::BT709,
        T::Unspecified => TransferCharacteristics::Unspecified,
        T::Bt470M => TransferCharacteristics::BT470M,
        T::Bt470BG => TransferCharacteristics::BT470BG,
        T::Bt601 => TransferCharacteristics::BT601,
        T::Smpte240 => TransferCharacteristics::SMPTE240,
        T::Linear => TransferCharacteristics::Linear,
        T::Log => TransferCharacteristics::Log100,
        T::LogSqrt => TransferCharacteristics::Log100Sqrt10,
        T::Iec61966 => TransferCharacteristics::IEC61966,
        T::Bt1361 => TransferCharacteristics::BT1361,
        T::Srgb => TransferCharacteristics::SRGB,
        T::Bt2020_10 => TransferCharacteristics::BT2020_10Bit,
        T::Bt2020_12 => TransferCharacteristics::BT2020_12Bit,
        T::Smpte2084 => TransferCharacteristics::SMPTE2084,
        T::Smpte428 => TransferCharacteristics::SMPTE428,
        T::Hlg => TransferCharacteristics::HLG,
    }
}

/// `px` components go up to `in_max`.
#[inline(always)]
fn rgb_to_ycbcr<T: Into<f32>>(px: RGB<T>, in_max: f32, depth: u8) -> (u16, u16, u16) {
    let matrix = [0.2990, 0.5870, 0.1140]; // BT601
    let px = RGB::new(px.r.into(), px.g.into(), px.b.into());

    let max_value = ((1 << depth) - 1) as f32;
    let scale = max_value / in_max;
    let shift = (max_value * 0.5).round();
    let y = scale * matrix[0] * px.r + scale * matrix[1] * px.g + scale * matrix[2] * px.b;
    let cb = (px.b * scale - y).mul_add(0.5 / (1. - matrix[2]), shift);
    let cr = (px.r * scale - y).mul_add(0.5 / (1. - matrix[0]), shift);
    (y.round() as u16, cb.round() as u16, cr.round() as u16)
}

#[inline(always)]
fn rgb_to_16_bit_ycbcr<T: Into<f32>>(px: RGB<T>, in_max: f32, depth: u8) -> [u16; 3] {
    let (y, u, v) = rgb_to_ycbcr(px, in_max, depth);
    [y, u, v]
}

#[inline(always)]
fn rgb_to_8_bit_ycbcr<T: Into<f32>>(px: RGB<T>, in_max: f32) -> [u8; 3] {
    let (y, u, v) = rgb_to_ycbcr(px, in_max, 8);
    [y as u8, u as u8, v as u8]
}

fn quality_to_quantizer(quality: f32) -> u8 {
    let q = quality / 100.;
    let x = if q >= 0.85 {
        (1. - q) * 3.
    } else if q > 0.25 {
        1. - 0.125 - q * 0.5
    } else {
        1. - q
    };
    (x * 255.).round() as u8
}

fn bitshift_16_bit(x: u8, mag: u8) -> u16 {
    let lhs = if mag == 10 { 2 } else { 4 };
    let rhs = if mag == 10 { 6 } else { 4 };

    ((x as u16) << lhs) | ((x as u16) >> rhs)
}

#[derive(Debug, Copy, Clone)]
struct SpeedTweaks {
    pub speed_preset: u8,

    pub fast_deblock: Option<bool>,
    pub reduced_tx_set: Option<bool>,
    pub tx_domain_distortion: Option<bool>,
    pub tx_domain_rate: Option<bool>,
    pub encode_bottomup: Option<bool>,
    pub rdo_tx_decision: Option<bool>,
    pub cdef: Option<bool>,
    /// loop restoration filter
    pub lrf: Option<bool>,
    pub sgr_complexity_full: Option<bool>,
    pub use_satd_subpel: Option<bool>,
    pub inter_tx_split: Option<bool>,
    pub fine_directional_intra: Option<bool>,
    pub complex_prediction_modes: Option<bool>,
    pub partition_range: Option<(u8, u8)>,
    pub min_tile_size: u16,
}

impl SpeedTweaks {
    /// The same at every quality. ravif changes some of these at high or low
    /// quality; on illustrations, at equal SSIMULACRA 2, that made files 2-4%
    /// bigger.
    pub fn from_my_preset(speed: u8) -> Self {
        Self {
            speed_preset: speed,

            partition_range: Some(match speed {
                0 | 1 => (4, 64),
                2 => (4, 32),
                3 | 4 => (4, 16),
                5..=8 => (8, 16),
                _ => (16, 16),
            }),

            complex_prediction_modes: Some(speed <= 1), // 2x-3x slower, 2% better
            sgr_complexity_full: Some(speed <= 2), // 15% slower, barely improves anything -/+1%

            encode_bottomup: Some(speed <= 2), // may be costly (+60%), may even backfire

            // big blocks disabled at 3

            // these two are together?
            rdo_tx_decision: Some(speed <= 4),
            reduced_tx_set: Some(speed == 4 || speed >= 9), // It interacts with tx_domain_distortion too?

            // 4px blocks disabled at 5
            fine_directional_intra: Some(speed <= 6),
            fast_deblock: Some(speed >= 7), // mixed bag?

            // 8px blocks disabled at 8
            lrf: Some(speed <= 8),
            cdef: Some(speed <= 9),

            inter_tx_split: Some(speed >= 9), // mixed bag even when it works, and it backfires if not used together with reduced_tx_set
            tx_domain_rate: Some(speed >= 10), // 20% faster, but also 10% larger files!

            tx_domain_distortion: None, // very mixed bag, sometimes helps speed sometimes it doesn't
            use_satd_subpel: Some(false), // doesn't make sense
            min_tile_size: match speed {
                0 => 4096,
                1 => 2048,
                2 => 1024,
                3 => 512,
                4 => 256,
                _ => 128,
            },
        }
    }

    pub(crate) fn speed_settings(&self) -> SpeedSettings {
        let mut speed_settings = SpeedSettings::from_preset(self.speed_preset);

        speed_settings.multiref = false;
        speed_settings.motion.include_near_mvs = false;

        if let Some(v) = self.fast_deblock {
            speed_settings.fast_deblock = v;
        }
        if let Some(v) = self.reduced_tx_set {
            speed_settings.transform.reduced_tx_set = v;
        }
        if let Some(v) = self.tx_domain_distortion {
            speed_settings.transform.tx_domain_distortion = v;
        }
        if let Some(v) = self.tx_domain_rate {
            speed_settings.transform.tx_domain_rate = v;
        }
        if let Some(v) = self.encode_bottomup {
            speed_settings.partition.encode_bottomup = v;
        }
        if let Some(v) = self.rdo_tx_decision {
            speed_settings.transform.rdo_tx_decision = v;
        }
        if let Some(v) = self.cdef {
            speed_settings.cdef = v;
        }
        if let Some(v) = self.lrf {
            speed_settings.lrf = v;
        }
        if let Some(v) = self.inter_tx_split {
            speed_settings.transform.enable_inter_tx_split = v;
        }
        if let Some(v) = self.sgr_complexity_full {
            speed_settings.sgr_complexity = if v {
                SGRComplexityLevel::Full
            } else {
                SGRComplexityLevel::Reduced
            }
        };
        if let Some(v) = self.use_satd_subpel {
            speed_settings.motion.use_satd_subpel = v;
        }
        if let Some(v) = self.fine_directional_intra {
            speed_settings.prediction.fine_directional_intra = v;
        }
        if let Some(v) = self.complex_prediction_modes {
            speed_settings.prediction.prediction_modes = if v {
                PredictionModesSetting::ComplexAll
            } else {
                PredictionModesSetting::Simple
            }
        };
        if let Some((min, max)) = self.partition_range {
            assert!(min <= max);
            fn sz(s: u8) -> BlockSize {
                match s {
                    4 => BlockSize::BLOCK_4X4,
                    8 => BlockSize::BLOCK_8X8,
                    16 => BlockSize::BLOCK_16X16,
                    32 => BlockSize::BLOCK_32X32,
                    64 => BlockSize::BLOCK_64X64,
                    128 => BlockSize::BLOCK_128X128,
                    _ => panic!("bad size {s}"),
                }
            }
            speed_settings.partition.partition_range = PartitionRange::new(sz(min), sz(max));
        }

        speed_settings
    }
}

#[derive(Clone)]
struct Av1EncodeConfig {
    pub width: usize,
    pub height: usize,
    pub bit_depth: usize,
    pub quantizer: usize,
    pub speed: SpeedTweaks,
    /// Number of threads for rav1e.
    pub threads: usize,
    /// From [`av1_level`]: `(seq_level_idx, max tiles, max tile columns)`.
    pub level: (u8, usize, usize),
    pub chroma_sampling: ChromaSampling,
    pub color_description: Option<ColorDescription>,
    pub progress: Option<Arc<FrameProgress>>,
    pub preview: Option<Arc<dyn EncodePreview>>,
}

fn rav1e_config(p: &Av1EncodeConfig) -> Config {
    // AV1 needs all the CPU power you can give it,
    // except when it'd create inefficiently tiny tiles
    let tiles = p
        .threads
        .min((p.width * p.height) / (p.speed.min_tile_size as usize).pow(2));
    let (level_idx, max_tiles, max_cols) = p.level;
    let (tile_cols, tile_rows) = tile_split(p.width, p.height, tiles.min(max_tiles), max_cols);
    let speed_settings = p.speed.speed_settings();
    let cfg = Config::new().with_encoder_config(EncoderConfig {
        width: p.width,
        height: p.height,
        bit_depth: p.bit_depth,
        chroma_sampling: p.chroma_sampling,
        chroma_sample_position: ChromaSamplePosition::Unknown,
        pixel_range: PixelRange::Full,
        color_description: p.color_description,
        quantizer: p.quantizer,
        tune: Tune::Psychovisual,
        tile_cols,
        tile_rows,
        tiles: 0,
        level_idx: Some(level_idx),
        speed_settings,
        progress: p.progress.clone(),
        preview: p.preview.clone(),
    });
    cfg.with_threads(p.threads)
}

/// Up to `target` AV1 tiles (rav1e's own, inside one image) as `(columns,
/// rows)`, powers of two, splitting the longer side of the tiles first. Kept
/// within the level's tile limits; rav1e's own split ignores them.
fn tile_split(width: usize, height: usize, target: usize, max_cols: usize) -> (usize, usize) {
    let (mut cols, mut rows) = (1, 1);
    while cols * rows * 2 <= target {
        let can_split_cols = cols * 2 <= max_cols && width / (cols * 2) >= SUPERBLOCK;
        let can_split_rows = height / (rows * 2) >= SUPERBLOCK;
        if can_split_cols && (width / cols >= height / rows || !can_split_rows) {
            cols *= 2;
        } else if can_split_rows {
            rows *= 2;
        } else {
            break;
        }
    }
    (cols, rows)
}

/// The visible part of each row of a plane, top to bottom.
fn plane_rows<P: Pixel>(
    plane: &mut Plane<P>,
    width: usize,
    height: usize,
) -> impl Iterator<Item = &mut [P]> {
    let PlaneConfig {
        stride,
        xorigin,
        yorigin,
        ..
    } = plane.cfg;
    plane
        .data
        .chunks_mut(stride)
        .skip(yorigin)
        .take(height)
        .map(move |row| &mut row[xorigin..xorigin + width])
}

/// Runs `f` on every item, spread in order over `threads` scoped threads.
fn for_each_parallel<I: Send>(items: Vec<I>, threads: usize, f: impl Fn(I) + Sync) {
    let per_thread = items.len().div_ceil(threads.max(1)).max(1);
    let mut items = items.into_iter();
    std::thread::scope(|s| loop {
        let chunk: Vec<I> = items.by_ref().take(per_thread).collect();
        if chunk.is_empty() {
            break;
        }
        let f = &f;
        s.spawn(move || chunk.into_iter().for_each(f));
    });
}

/// Fills the frame's planes from `px`, rows split over `threads`.
fn init_frame_color<P: Pixel + Default>(
    width: usize,
    height: usize,
    threads: usize,
    frame: &mut Frame<P>,
    px: impl Fn(usize, usize) -> [P; 3] + Sync,
) -> Result<()> {
    // it doesn't seem to be necessary to fill padding area
    let [y, u, v] = &mut frame.planes;
    let rows: Vec<_> = plane_rows(y, width, height)
        .zip(plane_rows(u, width, height))
        .zip(plane_rows(v, width, height))
        .enumerate()
        .collect();
    for_each_parallel(rows, threads, |(row, ((y, u), v))| {
        for (col, ((y, u), v)) in y.iter_mut().zip(u).zip(v).enumerate() {
            [*y, *u, *v] = px(col, row);
        }
    });
    Ok(())
}

fn init_frame_alpha_pix<P: Pixel + Default>(
    width: usize,
    height: usize,
    threads: usize,
    frame: &mut Frame<P>,
    px: impl Fn(usize, usize) -> P + Sync,
) -> Result<()> {
    let rows: Vec<_> = plane_rows(&mut frame.planes[0], width, height)
        .enumerate()
        .collect();
    for_each_parallel(rows, threads, |(row, y)| {
        for (col, y) in y.iter_mut().enumerate() {
            *y = px(col, row);
        }
    });
    Ok(())
}

#[inline(never)]
fn encode_to_av1<P: Pixel>(
    p: &Av1EncodeConfig,
    init: impl FnOnce(&mut Frame<P>) -> Result<()>,
) -> Result<Vec<u8>> {
    let cancelled = || {
        p.progress
            .as_ref()
            .is_some_and(|pr| pr.cancelled.load(Ordering::Relaxed))
    };
    if let Some(progress) = &p.progress {
        // The alpha encode follows the colour one; don't show its last pass.
        progress
            .stage
            .store(FrameProgress::PREPARING, Ordering::Relaxed);
    }
    if cancelled() {
        return Err(color_eyre::eyre::eyre!("encode cancelled"));
    }
    let ctx: Context<P> = rav1e_config(p).new_context()?;
    let mut frame = ctx.new_frame();
    init(&mut frame)?;
    let data = ctx.encode(frame);
    if cancelled() {
        return Err(color_eyre::eyre::eyre!("encode cancelled"));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_encode_stops_early() {
        let (w, h) = (128usize, 128usize);
        let rgb = vec![RGB::new(10u8, 20, 30); w * h];
        let progress = Arc::new(EncodeProgress::default());
        progress.cancel();
        let err = Encoder::new()
            .with_speed(10)
            .with_progress(progress)
            .encode_rgb(Img::new(&rgb[..], w, h))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("cancelled"), "{err}");
    }

    /// Cancelling once the frame is being coded, at whatever point, gives an
    /// error and no panic.
    #[test]
    fn cancelling_midway_is_an_error() {
        let (w, h) = (640usize, 640usize);
        let mut seed = 1u32;
        let rgb: Vec<_> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let [r, g, b, _] = seed.to_be_bytes();
                RGB::new(r, g, b)
            })
            .collect();
        for at in [1, 20, 60, 95] {
            let progress = Arc::new(EncodeProgress::default());
            let result = std::thread::scope(|s| {
                let encode = s.spawn(|| {
                    Encoder::new()
                        .with_speed(6)
                        .with_progress(progress.clone())
                        .encode_rgb(Img::new(&rgb[..], w, h))
                });
                while !encode.is_finished() {
                    if matches!(progress.stage(), Stage::Superblocks { done, total } if done * 100 >= total * at)
                    {
                        progress.cancel();
                        break;
                    }
                    std::hint::spin_loop();
                }
                encode.join().expect("the encode panicked")
            });
            let err = result.err().expect("the encode finished").to_string();
            assert!(err.contains("cancelled"), "{err}");
        }
    }

    #[test]
    fn bitshift_scales_alpha_to_full_range() {
        assert_eq!(bitshift_16_bit(0, 10), 0);
        assert_eq!(bitshift_16_bit(255, 10), 1023);
        assert_eq!(bitshift_16_bit(0, 12), 0);
        assert_eq!(bitshift_16_bit(255, 12), 4095);
    }

    #[test]
    fn grid_layouts() {
        let layout = |mode: GridMode, w, h| {
            mode.layout(w, h)
                .map(|g| (g.cols, g.rows, g.tile_width, g.tile_height))
        };
        // Fits as one image: no grid.
        assert_eq!(layout(GridMode::Auto, 4096, 2048), None);
        assert_eq!(layout(GridMode::Off, 20000, 20000), None);
        // The ComfyUI upscale Android refused.
        assert_eq!(layout(GridMode::Auto, 4352, 5760), Some((3, 3, 1472, 1920)));
        assert_eq!(
            layout(GridMode::MaxTile(512), 1300, 700),
            Some((3, 2, 448, 384))
        );
        // No tile may lie wholly outside the image.
        for w in (513..6000).step_by(37) {
            let (cols, _, tile, _) = layout(GridMode::MaxTile(512), w, 64).unwrap();
            assert!(tile <= 512 && cols * tile >= w as u32 && (cols - 1) * tile < w as u32);
        }
    }

    #[test]
    fn levels_and_tile_limits() {
        assert_eq!(av1_level(1472, 1920).0, 12); // 5.0
        assert_eq!(av1_level(4352, 5760).0, 16); // 6.0
        assert_eq!(av1_level(64, 48).0, 0); // 2.0
        assert_eq!(av1_level(40000, 100).0, 31);
        // Level 5.0 allows 8 tile columns; rav1e alone would give a wide
        // image more.
        assert_eq!(tile_split(8192, 1024, 64, 8), (8, 8));
        assert_eq!(tile_split(1300, 700, 1, 8), (1, 1));
    }

    /// The superblock count we compute must match the ticks rav1e makes,
    /// or the progress bar would stop short or overshoot.
    #[test]
    fn progress_counts_every_superblock() {
        check_progress(&[6, 10]);
    }

    /// Slowest preset, separately: rav1e is generic over the pixel type, so
    /// its code is compiled with our (unoptimised) dev profile.
    /// Run with `cargo test --release -- --ignored`.
    #[test]
    #[ignore]
    fn progress_counts_every_superblock_slowest_preset() {
        check_progress(&[1]);
    }

    fn check_progress(speeds: &[u8]) {
        // Odd size: partial superblocks at the edges; 8 threads: several tiles.
        let (w, h): (usize, usize) = (520, 330);
        let sbs = w.div_ceil(64) * h.div_ceil(64);
        let rgba: Vec<RGBA<u8>> = (0..w * h)
            .map(|i| RGBA::new((i % 251) as u8, (i % 239) as u8, 90, (i % 256) as u8))
            .collect();
        let rgb: Vec<RGB<u8>> = rgba.iter().map(|p| p.rgb()).collect();
        for &speed in speeds {
            let encoder = || Encoder::new().with_speed(speed).with_num_threads(8);

            let progress = Arc::new(EncodeProgress::default());
            encoder()
                .with_progress(Arc::clone(&progress))
                .encode_rgb(Img::new(&rgb[..], w, h))
                .unwrap();
            assert_eq!(
                progress.superblocks(),
                (sbs, sbs),
                "colour only, speed {speed}"
            );

            let progress = Arc::new(EncodeProgress::default());
            encoder()
                .with_progress(Arc::clone(&progress))
                .encode_rgba(Img::new(&rgba[..], w, h))
                .unwrap();
            assert_eq!(
                progress.superblocks(),
                (2 * sbs, 2 * sbs),
                "colour + alpha, speed {speed}"
            );

            // 2×1 grid of 320×384 tiles (padded past the 520×330 image).
            let grid_sbs = 2 * 5 * 6;
            let progress = Arc::new(EncodeProgress::default());
            encoder()
                .with_grid(GridMode::MaxTile(512))
                .with_progress(Arc::clone(&progress))
                .encode_rgba(Img::new(&rgba[..], w, h))
                .unwrap();
            assert_eq!(
                progress.superblocks(),
                (2 * grid_sbs, 2 * grid_sbs),
                "grid, colour + alpha, speed {speed}"
            );
        }
    }
}
