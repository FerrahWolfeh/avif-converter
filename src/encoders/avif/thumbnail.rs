//! A small RGB picture of an image while it encodes, fed by the encoder's
//! [`Preview`] hook: what a progress display shows.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use super::encode::{Channel, Preview, PreviewPlane, Stage};

/// Shown where nothing has been coded yet.
pub const BACKGROUND: [u8; 3] = [24, 24, 24];

/// The colour of an image as it's coded, one pixel for every few image
/// pixels so the longest side fits `max_side`. Alpha isn't drawn.
#[derive(Debug)]
pub struct Thumbnail {
    max_side: usize,
    canvas: Mutex<Option<Snapshot>>,
    /// Bumped on every change, so readers know when to redraw.
    generation: AtomicU64,
}

/// A copy of a [`Thumbnail`].
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub width: usize,
    pub height: usize,
    /// RGB, row by row.
    pub rgb: Vec<u8>,
    /// Image pixels per thumbnail pixel, each way.
    pub step: usize,
    /// The image's size.
    pub image: (usize, usize),
    /// Largest sample value at the encoder's bit depth.
    pub max: f32,
}

impl Thumbnail {
    #[must_use]
    pub fn new(max_side: usize) -> Self {
        Self {
            max_side: max_side.max(1),
            canvas: Mutex::default(),
            generation: AtomicU64::default(),
        }
    }

    /// Changes so far; compare to tell whether [`Self::snapshot`] moved on.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// A copy of the picture; `None` before the encoder started.
    pub fn snapshot(&self) -> Option<Snapshot> {
        self.canvas.lock().unwrap().clone()
    }

    /// Paints colour `planes` (Y, Cb, Cr) whose top-left luma sample is at
    /// (`x`, `y`) in the image.
    fn paint(&self, x: usize, y: usize, planes: &[PreviewPlane<'_>]) {
        let [luma, cb, cr] = planes else { return };
        let mut canvas = self.canvas.lock().unwrap();
        let Some(c) = canvas.as_mut() else { return };
        let sample = |p: &PreviewPlane<'_>, lx: usize, ly: usize| {
            f32::from(p.get(lx >> p.xdec, ly >> p.ydec)) / c.max
        };
        // Thumbnail pixels whose image pixel falls inside the block.
        let cols = x.div_ceil(c.step)..(x + luma.width).div_ceil(c.step).min(c.width);
        let rows = y.div_ceil(c.step)..(y + luma.height).div_ceil(c.step).min(c.height);
        for row in rows {
            for col in cols.clone() {
                let (lx, ly) = (col * c.step - x, row * c.step - y);
                let rgb =
                    ycbcr_to_rgb(sample(luma, lx, ly), sample(cb, lx, ly), sample(cr, lx, ly));
                let i = (row * c.width + col) * 3;
                c.rgb[i..i + 3].copy_from_slice(&rgb);
            }
        }
        drop(canvas);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

/// Undoes the encoder's full-range BT.601 YCbCr; all values in 0..=1.
#[must_use]
pub fn ycbcr_to_rgb(y: f32, cb: f32, cr: f32) -> [u8; 3] {
    const KR: f32 = 0.299;
    const KB: f32 = 0.114;
    let (cb, cr) = (cb - 0.5, cr - 0.5);
    let r = y + 2. * (1. - KR) * cr;
    let b = y + 2. * (1. - KB) * cb;
    let g = (y - KR * r - KB * b) / (1. - KR - KB);
    [r, g, b].map(|v| (v.clamp(0., 1.) * 255.).round() as u8)
}

impl Preview for Thumbnail {
    fn start(&self, width: usize, height: usize, bit_depth: u8) {
        let step = width.max(height).div_ceil(self.max_side).max(1);
        let (w, h) = (width.div_ceil(step), height.div_ceil(step));
        *self.canvas.lock().unwrap() = Some(Snapshot {
            width: w,
            height: h,
            rgb: BACKGROUND.repeat(w * h),
            step,
            image: (width, height),
            max: ((1u32 << bit_depth) - 1) as f32,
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
        self.superblock(channel, x, y, planes);
    }
}
