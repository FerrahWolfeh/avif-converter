//! A small RGB picture of an image while it encodes, fed by the encoder's
//! [`Preview`] hook and read by the TUI.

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
    /// Bumped on every change, so readers know when to redraw.
    generation: AtomicU64,
}

/// The picture, one pixel for every `step`-th image pixel each way.
#[derive(Debug)]
struct Canvas {
    step: usize,
    width: usize,
    height: usize,
    /// Largest sample value at the encoder's bit depth.
    max: f32,
    rgb: Vec<u8>,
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

    /// Paints `planes` (Y, Cb, Cr) whose top-left luma sample is at
    /// (`x`, `y`) in the image.
    fn paint(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        let [luma, cb, cr] = planes else { return };
        let mut canvas = self.canvas.lock().unwrap();
        let Some(c) = canvas.as_mut() else { return };
        // Canvas pixels whose image pixel falls inside the block.
        let cols = x.div_ceil(c.step)..(x + luma.width).div_ceil(c.step).min(c.width);
        let rows = y.div_ceil(c.step)..(y + luma.height).div_ceil(c.step).min(c.height);
        for row in rows {
            let ly = row * c.step - y;
            for col in cols.clone() {
                let lx = col * c.step - x;
                let sample =
                    |p: &PreviewPlane<'_>| f32::from(p.get(lx >> p.xdec, ly >> p.ydec)) / c.max;
                let i = (row * c.width + col) * 3;
                c.rgb[i..i + 3].copy_from_slice(&ycbcr_to_rgb(
                    sample(luma),
                    sample(cb),
                    sample(cr),
                ));
            }
        }
        drop(canvas);
        self.generation.fetch_add(1, Ordering::Relaxed);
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

/// Alpha updates are ignored: the picture shows colour only.
impl Preview for LivePreview {
    fn start(&self, width: usize, height: usize, bit_depth: u8) {
        let step = width.max(height).div_ceil(MAX_SIDE).max(1);
        let (width, height) = (width.div_ceil(step), height.div_ceil(step));
        *self.canvas.lock().unwrap() = Some(Canvas {
            step,
            width,
            height,
            max: ((1u32 << bit_depth) - 1) as f32,
            rgb: BACKGROUND.repeat(width * height),
        });
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    fn superblock(&self, channel: Channel, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        if channel == Channel::Color {
            self.paint(x, y, planes);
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
        if channel == Channel::Color {
            self.paint(x, y, planes);
        }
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
}
