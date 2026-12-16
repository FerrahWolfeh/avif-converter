//! Pictures of an image while it encodes, fed by the encoder's [`Preview`]
//! hook: a small RGB one for the TUI, and, once a window asks for it, the
//! full-size RGBA one.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use avif_converter::encoders::avif::encode::{Channel, Preview, PreviewPlane, Stage};

/// The longest side of the picture; bigger images are sampled every few
/// pixels. Enough for a terminal pane, small enough to copy each frame.
const MAX_SIDE: usize = 1024;

/// Shown where nothing has been coded yet.
const BACKGROUND: [u8; 3] = [24, 24, 24];

#[derive(Debug, Default)]
pub struct LivePreview {
    canvas: Mutex<Option<Canvas>>,
    full: Mutex<Full>,
    /// Bumped on every change, so readers know when to redraw.
    generation: AtomicU64,
}

/// The picture, one pixel for every `step`-th image pixel each way.
#[derive(Debug)]
struct Canvas {
    step: usize,
    width: usize,
    height: usize,
    /// The image's size.
    #[cfg_attr(not(feature = "viewer"), allow(dead_code))]
    image: (usize, usize),
    /// Largest sample value at the encoder's bit depth.
    max: f32,
    rgb: Vec<u8>,
}

/// The full-size picture, kept only once someone asked for it.
#[derive(Debug, Default)]
struct Full {
    wanted: bool,
    image: Option<FullImage>,
}

#[derive(Debug)]
struct FullImage {
    width: usize,
    height: usize,
    max: f32,
    rgba: Vec<u8>,
    /// What changed since the last [`LivePreview::take_full_update`]:
    /// left, top, right, bottom.
    dirty: Option<[usize; 4]>,
}

/// A changed rectangle of the full-size picture, as RGBA rows.
#[cfg_attr(not(feature = "viewer"), allow(dead_code))]
pub struct FullUpdate {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl FullImage {
    fn new(width: usize, height: usize, max: f32) -> FullImage {
        let mut rgba = Vec::with_capacity(width * height * 4);
        for _ in 0..width * height {
            rgba.extend_from_slice(&BACKGROUND);
            rgba.push(255);
        }
        FullImage {
            width,
            height,
            max,
            rgba,
            dirty: Some([0, 0, width, height]),
        }
    }

    fn mark(&mut self, x: usize, y: usize, width: usize, height: usize) {
        let (x1, y1) = ((x + width).min(self.width), (y + height).min(self.height));
        self.dirty = Some(match self.dirty {
            None => [x, y, x1, y1],
            Some([a, b, c, d]) => [a.min(x), b.min(y), c.max(x1), d.max(y1)],
        });
    }
}

impl LivePreview {
    /// Changes so far; compare to tell whether [`Self::snapshot`] moved on.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// A copy of the picture: width, height and RGB bytes. `None` before
    /// the encoder started.
    pub fn snapshot(&self) -> Option<(u32, u32, Vec<u8>)> {
        let canvas = self.canvas.lock().unwrap();
        let c = canvas.as_ref()?;
        Some((c.width as u32, c.height as u32, c.rgb.clone()))
    }

    /// Starts keeping the full-size picture, and returns it as it is: width,
    /// height and RGBA. What was coded before this is filled in from the
    /// small picture until the frame-wide passes redraw it. `None` before
    /// the encoder started; the picture starts with it then.
    #[cfg_attr(not(feature = "viewer"), allow(dead_code))]
    pub fn watch_full(&self) -> Option<(usize, usize, Vec<u8>)> {
        let mut full = self.full.lock().unwrap();
        full.wanted = true;
        if full.image.is_none() {
            let canvas = self.canvas.lock().unwrap();
            let c = canvas.as_ref()?;
            let (width, height) = c.image;
            let mut image = FullImage::new(width, height, c.max);
            for (y, row) in image.rgba.chunks_exact_mut(width * 4).enumerate() {
                let small = &c.rgb[(y / c.step) * c.width * 3..];
                for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let i = (x / c.step) * 3;
                    px[..3].copy_from_slice(&small[i..i + 3]);
                }
            }
            full.image = Some(image);
        }
        let image = full.image.as_mut()?;
        image.dirty = None;
        Some((image.width, image.height, image.rgba.clone()))
    }

    /// What changed in the full-size picture since the last call, if
    /// anything. Doesn't wait: `None` while the encoder is writing to it.
    #[cfg_attr(not(feature = "viewer"), allow(dead_code))]
    pub fn take_full_update(&self) -> Option<FullUpdate> {
        let mut full = self.full.try_lock().ok()?;
        let image = full.image.as_mut()?;
        let [x0, y0, x1, y1] = image.dirty.take()?;
        let (width, height) = (x1 - x0, y1 - y0);
        let mut rgba = Vec::with_capacity(width * height * 4);
        for y in y0..y1 {
            let start = (y * image.width + x0) * 4;
            rgba.extend_from_slice(&image.rgba[start..start + width * 4]);
        }
        Some(FullUpdate {
            x: x0,
            y: y0,
            width,
            height,
            rgba,
        })
    }

    /// Paints colour `planes` (Y, Cb, Cr) whose top-left luma sample is at
    /// (`x`, `y`) in the image.
    fn paint(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        let [luma, cb, cr] = planes else { return };
        let to_rgb = |lx: usize, ly: usize, max: f32| {
            let sample = |p: &PreviewPlane<'_>| f32::from(p.get(lx >> p.xdec, ly >> p.ydec)) / max;
            ycbcr_to_rgb(sample(luma), sample(cb), sample(cr))
        };
        {
            let mut canvas = self.canvas.lock().unwrap();
            let Some(c) = canvas.as_mut() else { return };
            // Canvas pixels whose image pixel falls inside the block.
            let cols = x.div_ceil(c.step)..(x + luma.width).div_ceil(c.step).min(c.width);
            let rows = y.div_ceil(c.step)..(y + luma.height).div_ceil(c.step).min(c.height);
            for row in rows {
                for col in cols.clone() {
                    let i = (row * c.width + col) * 3;
                    let rgb = to_rgb(col * c.step - x, row * c.step - y, c.max);
                    c.rgb[i..i + 3].copy_from_slice(&rgb);
                }
            }
        }
        self.paint_full(x, y, luma.width, luma.height, 0, to_rgb);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Paints alpha into the full-size picture (the small one has none).
    fn paint_alpha(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        let [alpha] = planes else { return };
        self.paint_full(x, y, alpha.width, alpha.height, 3, |lx, ly, max| {
            [(f32::from(alpha.get(lx, ly)) / max * 255.0).round() as u8]
        });
    }

    /// Writes `value` of every pixel of a block into the full-size
    /// picture, if it is kept, from byte `channel` of each pixel on.
    /// `value` gets the pixel's position in the block and the largest
    /// sample value. Converts outside the lock, so the tile threads only
    /// queue to copy; big blocks (whole frames) are split over threads.
    fn paint_full<const N: usize>(
        &self,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        channel: usize,
        value: impl Fn(usize, usize, f32) -> [u8; N] + Sync,
    ) {
        let (width, height, max) = {
            let full = self.full.lock().unwrap();
            let Some(image) = full.image.as_ref() else {
                return;
            };
            (
                width.min(image.width.saturating_sub(x)),
                height.min(image.height.saturating_sub(y)),
                image.max,
            )
        };
        if width == 0 || height == 0 {
            return;
        }
        let mut block = vec![[0u8; N]; width * height];
        let fill = |first_row: usize, rows: &mut [[u8; N]]| {
            for (r, row) in rows.chunks_exact_mut(width).enumerate() {
                for (lx, px) in row.iter_mut().enumerate() {
                    *px = value(lx, first_row + r, max);
                }
            }
        };
        const PARALLEL_FROM: usize = 1 << 18;
        if width * height < PARALLEL_FROM {
            fill(0, &mut block);
        } else {
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
            let rows = height.div_ceil(threads);
            std::thread::scope(|s| {
                for (i, part) in block.chunks_mut(rows * width).enumerate() {
                    let fill = &fill;
                    s.spawn(move || fill(i * rows, part));
                }
            });
        }

        let mut full = self.full.lock().unwrap();
        let Some(image) = full.image.as_mut() else {
            return;
        };
        if x + width > image.width || y + height > image.height {
            return; // restarted at another size meanwhile
        }
        for (ly, row) in block.chunks_exact(width).enumerate() {
            let start = ((y + ly) * image.width + x) * 4;
            let out = &mut image.rgba[start..start + width * 4];
            for (px, value) in out.as_chunks_mut::<4>().0.iter_mut().zip(row) {
                px[channel..channel + N].copy_from_slice(value);
            }
        }
        image.mark(x, y, width, height);
    }
}

/// Undoes the encoder's full-range BT.601 YCbCr; all values in 0..=1.
fn ycbcr_to_rgb(y: f32, cb: f32, cr: f32) -> [u8; 3] {
    const KR: f32 = 0.299;
    const KB: f32 = 0.114;
    let (cb, cr) = (cb - 0.5, cr - 0.5);
    let r = y + 2. * (1. - KR) * cr;
    let b = y + 2. * (1. - KB) * cb;
    let g = (y - KR * r - KB * b) / (1. - KR - KB);
    [r, g, b].map(|v| (v.clamp(0., 1.) * 255.).round() as u8)
}

impl Preview for LivePreview {
    fn start(&self, width: usize, height: usize, bit_depth: u8) {
        let max = ((1u32 << bit_depth) - 1) as f32;
        let step = width.max(height).div_ceil(MAX_SIDE).max(1);
        let (small_width, small_height) = (width.div_ceil(step), height.div_ceil(step));
        *self.canvas.lock().unwrap() = Some(Canvas {
            step,
            width: small_width,
            height: small_height,
            image: (width, height),
            max,
            rgb: BACKGROUND.repeat(small_width * small_height),
        });
        let mut full = self.full.lock().unwrap();
        if full.wanted {
            full.image = Some(FullImage::new(width, height, max));
        }
        drop(full);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn superblock(&self, channel: Channel, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        match channel {
            Channel::Color => self.paint(x, y, planes),
            Channel::Alpha => self.paint_alpha(x, y, planes),
        }
    }

    fn region(
        &self,
        channel: Channel,
        _stage: Stage,
        x: usize,
        y: usize,
        planes: &[PreviewPlane<'_>],
    ) {
        self.superblock(channel, x, y, planes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avif_converter::encoders::avif::encode::Encoder;

    /// After the encode, the picture matches the source closely.
    #[test]
    fn shows_the_encoded_image() {
        let (w, h) = (1500usize, 700usize);
        let px = |x: usize, y: usize| {
            rgb::RGB8::new(
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                ((x + y) / 9) as u8,
            )
        };
        let pixels: Vec<_> = (0..w * h).map(|i| px(i % w, i / w)).collect();
        let preview = std::sync::Arc::new(LivePreview::default());
        for depth in [8, 10] {
            Encoder::new()
                .with_quality(90.)
                .with_speed(10)
                .with_bit_depth(depth)
                .with_preview(preview.clone())
                .encode_rgb(imgref::Img::new(&pixels[..], w, h))
                .unwrap();
            let (cw, ch, rgb) = preview.snapshot().unwrap();
            // 1500 wide: every second pixel.
            assert_eq!((cw, ch), (750, 350));
            let mut worst = 0;
            for (i, got) in rgb.chunks(3).enumerate() {
                let (x, y) = (i % 750 * 2, i / 750 * 2);
                let want = px(x, y);
                for (g, w) in got.iter().zip([want.r, want.g, want.b]) {
                    worst = worst.max(g.abs_diff(w));
                }
            }
            assert!(worst <= 12, "{depth}-bit: off by {worst}");
        }
    }

    /// Watched from the start, the full-size picture ends up as the file
    /// decodes, alpha included.
    #[test]
    fn full_size_matches_the_file() {
        let (w, h) = (300usize, 200usize);
        let pixels: Vec<_> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                rgb::RGBA8::new(x as u8, y as u8, (x ^ y) as u8, (x + 2 * y) as u8)
            })
            .collect();
        let preview = std::sync::Arc::new(LivePreview::default());
        assert!(preview.watch_full().is_none());
        let avif = Encoder::new()
            .with_quality(80.)
            .with_speed(8)
            .with_preview(preview.clone())
            .encode_rgba(imgref::Img::new(&pixels[..], w, h))
            .unwrap()
            .avif_file;
        let update = preview.take_full_update().unwrap();
        assert_eq!(
            (update.x, update.y, update.width, update.height),
            (0, 0, w, h)
        );
        assert!(preview.take_full_update().is_none());
        let decoded = crate::decoder::decode_avif(&avif).unwrap().to_rgba8();
        let worst = update
            .rgba
            .iter()
            .zip(decoded.as_raw())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        // Only rounding apart: the decoder converts with its own code.
        assert!(worst <= 1, "off by {worst}");
    }
}
