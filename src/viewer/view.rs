//! The comparison view: both images as GPU textures, drawn through one
//! zoom and pan.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

use bytesize::ByteSize;
use color_eyre::eyre::Result;
use egui::{
    pos2, vec2, Align2, Color32, ColorImage, FontId, Key, Painter, Pos2, Rect, Sense, Stroke,
    TextureFilter, TextureHandle, TextureOptions, TextureWrapMode, Vec2,
};
use image::RgbaImage;

use super::{Loaded, Side};
use crate::core::preview::{FullUpdate, LivePreview};

/// How often a live encode is pulled into the window.
const LIVE_INTERVAL: Duration = Duration::from_millis(100);

/// Largest texture side used; bigger images are split into tiles.
const MAX_TILE: usize = 4096;
/// Grabbing the slider: how close to it, in points.
const GRAB: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Original left of the divider, AVIF right of it.
    Slider,
    /// One image at a time; Space flips.
    Flip,
    /// The amplified absolute difference.
    Difference,
    /// The AVIF under a map of where SSIMULACRA 2 loses its score.
    ErrorMap,
}

/// How the window looks at the image: kept when the next image is the same
/// source (a live encode becoming its file), so the view does not jump.
#[derive(Clone)]
pub(super) struct View {
    original: PathBuf,
    mode: Mode,
    flipped: bool,
    split: f32,
    gain: f32,
    opacity: f32,
    zoom: f32,
    pan: Vec2,
}

pub(super) struct Compare {
    original: Shown,
    encoded: Shown,
    /// The difference image and the gain it was made with.
    difference: Option<(f32, Tiles)>,
    checker: TextureHandle,
    mode: Mode,
    /// In `Flip` mode, the AVIF is shown.
    flipped: bool,
    /// The divider, in image pixels from the left.
    split: f32,
    gain: f32,
    /// Of the error map, 0..=1.
    opacity: f32,
    /// Screen points per image pixel.
    zoom: f32,
    /// Where the image's top-left corner is, from the canvas' top-left.
    pan: Vec2,
    /// Fit the image to the canvas on the next frame.
    fit: bool,
    dragging_split: bool,
    score: Score,
    /// Where the canvas was last drawn.
    canvas: Rect,
    /// The encoded side is an encode in progress.
    live: Option<Arc<LivePreview>>,
}

/// An image, kept on the CPU for readouts and the difference.
struct Shown {
    side: Side,
    tiles: Tiles,
}

/// An image as textures of at most `MAX_TILE` a side.
struct Tiles(Vec<(Rect, TextureHandle)>);

enum Score {
    None,
    Running(Receiver<Result<(f64, Vec<f32>)>>),
    Done {
        score: f64,
        /// Local scores, one per pixel; see `metric::ssimulacra2_map`.
        map: Vec<f32>,
        /// Uploaded when first shown.
        tiles: Option<Tiles>,
    },
    Failed(String),
}

/// Sharp pixels when zoomed in, smooth when zoomed out.
const PIXELS: TextureOptions = TextureOptions {
    magnification: TextureFilter::Nearest,
    minification: TextureFilter::Linear,
    wrap_mode: TextureWrapMode::ClampToEdge,
    mipmap_mode: Some(TextureFilter::Linear),
};

impl Tiles {
    fn upload(ctx: &egui::Context, name: &str, image: &RgbaImage) -> Tiles {
        let tile = ctx.input(|i| i.max_texture_side).min(MAX_TILE);
        let (w, h) = (image.width() as usize, image.height() as usize);
        let mut tiles = Vec::new();
        for y in (0..h).step_by(tile) {
            for x in (0..w).step_by(tile) {
                let (tw, th) = (tile.min(w - x), tile.min(h - y));
                let mut rgba = Vec::with_capacity(tw * th * 4);
                for row in y..y + th {
                    let start = (row * w + x) * 4;
                    rgba.extend_from_slice(&image.as_raw()[start..start + tw * 4]);
                }
                let texture = ctx.load_texture(
                    format!("{name} {x},{y}"),
                    ColorImage::from_rgba_unmultiplied([tw, th], &rgba),
                    PIXELS,
                );
                let at = Rect::from_min_size(pos2(x as f32, y as f32), vec2(tw as f32, th as f32));
                tiles.push((at, texture));
            }
        }
        Tiles(tiles)
    }

    /// Re-uploads the part of each tile that `update` covers, from `image`.
    fn update(&mut self, image: &RgbaImage, update: &FullUpdate) {
        let changed = Rect::from_min_size(
            pos2(update.x as f32, update.y as f32),
            vec2(update.width as f32, update.height as f32),
        );
        for (at, texture) in &mut self.0 {
            let part = at.intersect(changed);
            if !part.is_positive() {
                continue;
            }
            let (x, y) = (part.min.x as usize, part.min.y as usize);
            let (w, h) = (part.width() as usize, part.height() as usize);
            let mut rgba = Vec::with_capacity(w * h * 4);
            for row in y..y + h {
                let start = (row * image.width() as usize + x) * 4;
                rgba.extend_from_slice(&image.as_raw()[start..start + w * 4]);
            }
            texture.set_partial(
                [x - at.min.x as usize, y - at.min.y as usize],
                ColorImage::from_rgba_unmultiplied([w, h], &rgba),
                PIXELS,
            );
        }
    }

    /// Draws the tiles with the image's top-left at `origin`.
    fn paint(&self, painter: &Painter, origin: Pos2, zoom: f32) {
        self.paint_tinted(painter, origin, zoom, Color32::WHITE);
    }

    fn paint_tinted(&self, painter: &Painter, origin: Pos2, zoom: f32, tint: Color32) {
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        for (at, texture) in &self.0 {
            let rect = Rect::from_min_size(origin + at.min.to_vec2() * zoom, at.size() * zoom);
            if painter.clip_rect().intersects(rect) {
                painter.image(texture.id(), rect, uv, tint);
            }
        }
    }
}

impl Compare {
    /// `previous`: the view of the image shown before, if any.
    pub(super) fn new(ctx: &egui::Context, loaded: Loaded, previous: Option<&View>) -> Compare {
        let shown = |side: Side| Shown {
            tiles: Tiles::upload(ctx, &side.name, &side.image),
            side,
        };
        let checker = ctx.load_texture(
            "checker",
            ColorImage::from_rgb([2, 2], &[60, 60, 60, 90, 90, 90, 90, 90, 90, 60, 60, 60]),
            TextureOptions {
                wrap_mode: TextureWrapMode::Repeat,
                ..TextureOptions::NEAREST
            },
        );
        let width = loaded.original.image.width() as f32;
        // An encode in progress opens on the encode alone; the comparisons
        // are a key away.
        let live = loaded.live.is_some();
        let mut compare = Compare {
            original: shown(loaded.original),
            encoded: shown(loaded.encoded),
            difference: None,
            checker,
            mode: if live { Mode::Flip } else { Mode::Slider },
            flipped: live,
            split: width / 2.0,
            gain: 4.0,
            opacity: 0.8,
            zoom: 1.0,
            pan: Vec2::ZERO,
            fit: true,
            dragging_split: false,
            score: Score::None,
            canvas: Rect::NOTHING,
            live: loaded.live,
        };
        if let Some(view) = previous.filter(|v| v.original == compare.original.side.path) {
            compare.mode = view.mode;
            compare.flipped = view.flipped;
            compare.split = view.split;
            compare.gain = view.gain;
            compare.opacity = view.opacity;
            compare.zoom = view.zoom;
            compare.pan = view.pan;
            compare.fit = false;
        }
        compare
    }

    pub(super) fn view(&self) -> View {
        View {
            original: self.original.side.path.clone(),
            mode: self.mode,
            flipped: self.flipped,
            split: self.split,
            gain: self.gain,
            opacity: self.opacity,
            zoom: self.zoom,
            pan: self.pan,
        }
    }

    fn size(&self) -> Vec2 {
        let (w, h) = self.original.side.image.dimensions();
        vec2(w as f32, h as f32)
    }

    pub(super) fn ui(&mut self, ui: &mut egui::Ui) {
        self.pull_live(ui.ctx());
        self.keys(ui.ctx());
        self.poll_score();
        egui::Panel::top("controls").show(ui, |ui| self.controls(ui));
        egui::Panel::bottom("status").show(ui, |ui| self.status(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_gray(18)))
            .show(ui, |ui| self.canvas(ui));
    }

    /// Brings in what the encoder changed since the last frame.
    fn pull_live(&mut self, ctx: &egui::Context) {
        let Some(live) = &self.live else { return };
        if let Some(update) = live.take_full_update() {
            let image = &mut self.encoded.side.image;
            let width = image.width() as usize;
            let raw: &mut [u8] = image;
            for (row, src) in update.rgba.chunks_exact(update.width * 4).enumerate() {
                let start = ((update.y + row) * width + update.x) * 4;
                raw[start..start + src.len()].copy_from_slice(src);
            }
            self.encoded.tiles.update(&self.encoded.side.image, &update);
            self.difference = None;
        }
        ctx.request_repaint_after(LIVE_INTERVAL);
    }

    fn keys(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            if i.key_pressed(Key::Num1) {
                self.mode = Mode::Slider;
            }
            if i.key_pressed(Key::Num2) {
                self.mode = Mode::Flip;
            }
            if i.key_pressed(Key::Num3) {
                self.mode = Mode::Difference;
            }
            if i.key_pressed(Key::Num4) {
                self.mode = Mode::ErrorMap;
            }
            if i.key_pressed(Key::Space) {
                if self.mode == Mode::Flip {
                    self.flipped = !self.flipped;
                } else {
                    self.mode = Mode::Flip;
                }
            }
            if i.key_pressed(Key::F) {
                self.fit = true;
            }
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.mode, Mode::Slider, "1 Slider");
            ui.selectable_value(&mut self.mode, Mode::Flip, "2 Flip (Space)");
            ui.selectable_value(&mut self.mode, Mode::Difference, "3 Difference");
            if self.mode == Mode::Difference {
                ui.add(
                    egui::Slider::new(&mut self.gain, 1.0..=64.0)
                        .logarithmic(true)
                        .text("gain"),
                );
            }
            ui.selectable_value(&mut self.mode, Mode::ErrorMap, "4 Error map")
                .on_hover_text(
                    "Where SSIMULACRA 2 loses its score: each place gets the score \
                     the image would have if all of it were like that.\n\
                     This is avif-converter's own reading, not an official \
                     SSIMULACRA 2 visualisation.",
                );
            if self.mode == Mode::ErrorMap {
                ui.add(egui::Slider::new(&mut self.opacity, 0.0..=1.0).text("opacity"));
                for score in [80, 70, 50, 30] {
                    let [r, g, b, _] = heat(score as f32);
                    ui.colored_label(Color32::from_rgb(r, g, b), format!("■ {score}"));
                }
            }
            ui.separator();
            if ui.button("Fit (F)").clicked() {
                self.fit = true;
            }
            if ui.button("1:1").clicked() {
                self.set_zoom(ui, 1.0 / ui.ctx().pixels_per_point(), None);
            }
            ui.separator();
            match &self.score {
                // Nothing to score until the encode is saved.
                _ if self.live.is_some() => {}
                Score::None => {
                    if ui.button("SSIMULACRA 2").clicked() {
                        self.start_score(ui.ctx());
                    }
                }
                Score::Running(_) => {
                    ui.spinner();
                    ui.label("SSIMULACRA 2…");
                }
                Score::Done { score, .. } => {
                    ui.label(format!("SSIMULACRA 2: {score:.2}"));
                }
                Score::Failed(e) => {
                    ui.colored_label(Color32::LIGHT_RED, e.as_str());
                }
            }
        });
    }

    fn status(&self, ui: &mut egui::Ui) {
        let describe = |s: &Side| match s.file_size {
            0 => s.name.clone(),
            size => format!("{} ({})", s.name, ByteSize(size)),
        };
        let size = self.size();
        let pixel = ui
            .ctx()
            .pointer_hover_pos()
            .and_then(|p| self.readout(p))
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label(format!(
                "{}  →  {}   {}×{}   {:.0}%",
                describe(&self.original.side),
                describe(&self.encoded.side),
                size.x,
                size.y,
                self.zoom * ui.ctx().pixels_per_point() * 100.0
            ));
            ui.separator();
            ui.monospace(pixel);
        });
    }

    /// The pixel under the pointer, in both images.
    fn readout(&self, pointer: Pos2) -> Option<String> {
        let canvas = self.canvas;
        if !canvas.contains(pointer) {
            return None;
        }
        let p = (pointer - canvas.min - self.pan) / self.zoom;
        let (w, h) = self.original.side.image.dimensions();
        if p.x < 0.0 || p.y < 0.0 || p.x >= w as f32 || p.y >= h as f32 {
            return None;
        }
        let (x, y) = (p.x as u32, p.y as u32);
        let a = self.original.side.image.get_pixel(x, y).0;
        let b = self.encoded.side.image.get_pixel(x, y).0;
        let fmt = |p: [u8; 4]| format!("{:3} {:3} {:3} {:3}", p[0], p[1], p[2], p[3]);
        let local = match &self.score {
            Score::Done { map, .. } if self.mode == Mode::ErrorMap => map
                .get(y as usize * w as usize + x as usize)
                .map_or(String::new(), |s| format!("   local score {s:.0}")),
            _ => String::new(),
        };
        Some(format!(
            "x {x:5} y {y:5}   original {}   avif {}{local}",
            fmt(a),
            fmt(b)
        ))
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let (response, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
        let canvas = response.rect;
        self.canvas = canvas;
        let size = self.size();

        if self.fit {
            self.zoom = (canvas.width() / size.x).min(canvas.height() / size.y);
            self.pan = (canvas.size() - size * self.zoom) / 2.0;
            self.fit = false;
        }

        // Zoom with the wheel around the pointer; pan by dragging.
        if let Some(pointer) = response.hover_pos() {
            // The wheel's own events: egui's smoothed scroll would keep
            // zooming for a while, even after a fit.
            let (scroll, pinch) = ui.input(|i| {
                let scroll: f32 = i
                    .events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::MouseWheel { unit, delta, .. } => Some(match unit {
                            egui::MouseWheelUnit::Point => delta.y,
                            egui::MouseWheelUnit::Line => delta.y * 50.0,
                            egui::MouseWheelUnit::Page => delta.y * canvas.height(),
                        }),
                        _ => None,
                    })
                    .sum();
                (scroll, i.zoom_delta())
            });
            let factor = (scroll / 200.0).exp() * pinch;
            if factor != 1.0 {
                self.set_zoom(ui, self.zoom * factor, Some(pointer - canvas.min));
            }
        }
        let origin = |s: &Self| canvas.min + s.pan;
        let divider_x = |s: &Self| origin(s).x + s.split * s.zoom;
        if response.drag_started() {
            // Where the button went down: the pointer may be past GRAB by now.
            let near = ui
                .input(|i| i.pointer.press_origin())
                .is_some_and(|p| (p.x - divider_x(self)).abs() <= GRAB);
            self.dragging_split = self.mode == Mode::Slider && near;
        }
        if response.dragged() {
            if self.dragging_split {
                if let Some(p) = response.interact_pointer_pos() {
                    self.split = ((p.x - origin(self).x) / self.zoom).clamp(0.0, size.x);
                }
            } else {
                self.pan += response.drag_delta();
            }
        }
        if response.double_clicked() {
            self.fit = true;
        }
        let hovering_divider = self.mode == Mode::Slider
            && response
                .hover_pos()
                .is_some_and(|p| (p.x - divider_x(self)).abs() <= GRAB);
        if hovering_divider || self.dragging_split {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }

        let painter = painter.with_clip_rect(canvas);
        let origin = origin(self);
        let image = Rect::from_min_size(origin, size * self.zoom);
        // Transparency shows as a checkerboard of 16-point squares.
        painter.image(
            self.checker.id(),
            image,
            Rect::from_min_size(Pos2::ZERO, image.size() / 32.0),
            Color32::WHITE,
        );
        match self.mode {
            Mode::Slider => {
                let x = divider_x(self);
                let left = Rect::from_min_max(canvas.min, pos2(x, canvas.max.y));
                let right = Rect::from_min_max(pos2(x, canvas.min.y), canvas.max);
                self.original.tiles.paint(
                    &painter.with_clip_rect(left.intersect(canvas)),
                    origin,
                    self.zoom,
                );
                self.encoded.tiles.paint(
                    &painter.with_clip_rect(right.intersect(canvas)),
                    origin,
                    self.zoom,
                );
                painter.line_segment(
                    [pos2(x, canvas.min.y), pos2(x, canvas.max.y)],
                    Stroke::new(2.0, Color32::from_white_alpha(200)),
                );
                painter.circle_filled(pos2(x, canvas.center().y), 6.0, Color32::WHITE);
                label(
                    &painter,
                    pos2(x - 8.0, canvas.min.y + 8.0),
                    Align2::RIGHT_TOP,
                    "original",
                );
                label(
                    &painter,
                    pos2(x + 8.0, canvas.min.y + 8.0),
                    Align2::LEFT_TOP,
                    "avif",
                );
            }
            Mode::Flip => {
                let (shown, name) = if self.flipped {
                    (&self.encoded, "avif")
                } else {
                    (&self.original, "original")
                };
                shown.tiles.paint(&painter, origin, self.zoom);
                label(
                    &painter,
                    canvas.min + vec2(8.0, 8.0),
                    Align2::LEFT_TOP,
                    name,
                );
            }
            Mode::Difference => {
                if self
                    .difference
                    .as_ref()
                    .is_none_or(|(gain, _)| *gain != self.gain)
                {
                    let image = difference(
                        &self.original.side.image,
                        &self.encoded.side.image,
                        self.gain,
                    );
                    let tiles = Tiles::upload(ui.ctx(), "difference", &image);
                    self.difference = Some((self.gain, tiles));
                }
                if let Some((_, tiles)) = &self.difference {
                    tiles.paint(&painter, origin, self.zoom);
                }
                let text = format!("|original − avif| × {:.1}", self.gain);
                label(
                    &painter,
                    canvas.min + vec2(8.0, 8.0),
                    Align2::LEFT_TOP,
                    &text,
                );
            }
            Mode::ErrorMap => self.paint_error_map(ui.ctx(), &painter, origin),
        }
    }

    /// The AVIF with the error map over it, or a note until there is one.
    fn paint_error_map(&mut self, ctx: &egui::Context, painter: &Painter, origin: Pos2) {
        self.encoded.tiles.paint(painter, origin, self.zoom);
        if self.live.is_none() && matches!(self.score, Score::None) {
            self.start_score(ctx);
        }
        let (w, h) = self.original.side.image.dimensions();
        let text = match &mut self.score {
            Score::Done { map, tiles, .. } => {
                let tiles = tiles.get_or_insert_with(|| {
                    let rgba = map.iter().flat_map(|&s| heat(s)).collect();
                    let image = RgbaImage::from_raw(w, h, rgba).unwrap_or_default();
                    Tiles::upload(ctx, "error map", &image)
                });
                let tint = Color32::WHITE.gamma_multiply(self.opacity);
                tiles.paint_tinted(painter, origin, self.zoom, tint);
                "where the score is lost (unofficial)"
            }
            Score::Failed(_) => "no error map",
            _ if self.live.is_some() => "error map: once the encode is saved",
            _ => "error map…",
        };
        let at = painter.clip_rect().min + vec2(8.0, 8.0);
        label(painter, at, Align2::LEFT_TOP, text);
    }

    /// Sets the zoom, keeping the image point under `anchor` (from the
    /// canvas' top-left; its centre if `None`) in place.
    fn set_zoom(&mut self, ui: &egui::Ui, zoom: f32, anchor: Option<Vec2>) {
        let ppp = ui.ctx().pixels_per_point();
        // From a tenth of the fitted size to 64 device pixels per pixel.
        let zoom = zoom.clamp(0.01 / ppp, 64.0 / ppp);
        let anchor = anchor.unwrap_or(self.canvas.size() / 2.0);
        self.pan = anchor - (anchor - self.pan) * (zoom / self.zoom);
        self.zoom = zoom;
    }

    /// Scores at full precision on another thread: both files again, as the
    /// pipeline scores them.
    fn start_score(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        let original: PathBuf = self.original.side.path.clone();
        let encoded: PathBuf = self.encoded.side.path.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let score = (|| {
                let mut source = crate::image_file::ImageFile::new_from_path(&original)?;
                source.load_image_data(false)?;
                let decoded = crate::decoder::decode_avif(&std::fs::read(&encoded)?)?;
                crate::metric::ssimulacra2_map(&source.bitmap, &decoded)
            })();
            let _ = tx.send(score);
            ctx.request_repaint();
        });
        self.score = Score::Running(rx);
    }

    fn poll_score(&mut self) {
        if let Score::Running(rx) = &self.score {
            match rx.try_recv() {
                Ok(Ok((score, map))) => {
                    self.score = Score::Done {
                        score,
                        map,
                        tiles: None,
                    }
                }
                Ok(Err(e)) => self.score = Score::Failed(format!("SSIMULACRA 2: {e}")),
                Err(_) => {}
            }
        }
    }
}

/// The error map's colour for a local score: clear from 90 up, then yellow
/// through red to dark purple at 30. Gets darker all the way, so it doesn't
/// depend on telling hues apart.
fn heat(score: f32) -> [u8; 4] {
    const STOPS: [[f32; 4]; 4] = [
        [255., 235., 90., 0.],
        [250., 160., 40., 170.],
        [215., 50., 60., 225.],
        [90., 0., 110., 255.],
    ];
    let at = ((90. - score) / 20.).clamp(0., 3.);
    let (i, t) = ((at as usize).min(2), at - (at as usize).min(2) as f32);
    std::array::from_fn(|c| (STOPS[i][c] + (STOPS[i + 1][c] - STOPS[i][c]) * t).round() as u8)
}

/// White text on a dark box.
fn label(painter: &Painter, at: Pos2, align: Align2, text: &str) {
    let galley =
        painter.layout_no_wrap(text.to_owned(), FontId::proportional(14.0), Color32::WHITE);
    let rect = align.anchor_size(at, galley.size()).expand(4.0);
    painter.rect_filled(rect, 3.0, Color32::from_black_alpha(160));
    painter.galley(rect.min + vec2(4.0, 4.0), galley, Color32::WHITE);
}

/// `|a − b| × gain` per channel. Colour differences count as much as the
/// more opaque of the two pixels (colour under full transparency is never
/// seen); alpha differences add to all three channels.
fn difference(a: &RgbaImage, b: &RgbaImage, gain: f32) -> RgbaImage {
    let mut out = RgbaImage::new(a.width(), a.height());
    let row = a.width() as usize * 4;
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let rows_per = (a.height() as usize).div_ceil(threads).max(1) * row;
    std::thread::scope(|s| {
        for ((out, a), b) in out
            .chunks_mut(rows_per)
            .zip(a.as_raw().chunks(rows_per))
            .zip(b.as_raw().chunks(rows_per))
        {
            s.spawn(move || {
                for ((o, a), b) in out
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(a.as_chunks::<4>().0)
                    .zip(b.as_chunks::<4>().0)
                {
                    let seen = f32::from(a[3].max(b[3])) / 255.0;
                    let alpha = f32::from(a[3].abs_diff(b[3]));
                    for c in 0..3 {
                        let d = f32::from(a[c].abs_diff(b[c])) * seen + alpha;
                        o[c] = (d * gain).min(255.0) as u8;
                    }
                    o[3] = 255;
                }
            });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, MouseWheelUnit, PointerButton, RawInput};

    fn side(image: RgbaImage) -> Side {
        Side {
            path: PathBuf::new(),
            name: "test".into(),
            file_size: 0,
            image,
        }
    }

    /// One frame of a 1000×700 window.
    fn frame(ctx: &egui::Context, compare: &mut Compare, events: Vec<Event>) {
        let time = ctx.input(|i| i.time) + 1.0 / 60.0;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
            max_texture_side: Some(2048),
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| compare.ui(ui))
            .textures_delta
            .clear();
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    /// Drags from `from` by `by`, over a few frames.
    fn drag(ctx: &egui::Context, compare: &mut Compare, from: Pos2, by: Vec2) {
        frame(
            ctx,
            compare,
            vec![Event::PointerMoved(from), button(from, true)],
        );
        for step in 1..=4 {
            let at = from + by * (step as f32 / 4.0);
            frame(ctx, compare, vec![Event::PointerMoved(at)]);
        }
        frame(ctx, compare, vec![button(from + by, false)]);
        frame(ctx, compare, vec![]);
    }

    /// The screen position of image point `p`.
    fn screen(c: &Compare, p: Vec2) -> Pos2 {
        c.canvas.min + c.pan + p * c.zoom
    }

    #[test]
    fn interaction() {
        let (w, h) = (5000, 300);
        let a = RgbaImage::from_fn(w, h, |x, _| image::Rgba([(x % 256) as u8, 0, 0, 255]));
        let b = RgbaImage::from_fn(w, h, |x, _| image::Rgba([(x % 256) as u8, 10, 0, 255]));
        let ctx = egui::Context::default();
        let mut c = None;
        ctx.run_ui(RawInput::default(), |ui| {
            c = Some(Compare::new(
                ui.ctx(),
                Loaded {
                    original: side(a.clone()),
                    encoded: side(b.clone()),
                    live: None,
                },
                None,
            ))
        })
        .textures_delta
        .clear();
        let mut c = c.unwrap();
        frame(&ctx, &mut c, vec![]);

        // Wider than a texture: three tiles of at most 2048.
        assert_eq!(c.original.tiles.0.len(), 3);
        // Fitted: the whole width fills the canvas.
        assert!((c.zoom * w as f32 - c.canvas.width()).abs() < 0.5);
        assert!(c.pan.x.abs() < 0.5 && c.pan.y > 0.0);

        // Dragging the divider moves it, not the image.
        let pan = c.pan;
        let at = screen(&c, vec2(c.split, h as f32 / 2.0));
        drag(&ctx, &mut c, at, vec2(100.0, 0.0));
        assert!(
            (c.split - (2500.0 + 100.0 / c.zoom)).abs() < 1.0,
            "{}",
            c.split
        );
        assert_eq!(c.pan, pan);

        // Dragging elsewhere pans.
        let split = c.split;
        let at = screen(&c, vec2(500.0, h as f32 / 2.0));
        drag(&ctx, &mut c, at, vec2(-50.0, 20.0));
        assert!(
            (c.pan - (pan + vec2(-50.0, 20.0))).length() < 0.5,
            "{:?}",
            c.pan
        );
        assert_eq!(c.split, split);

        // The wheel zooms in around the pointer.
        let (zoom, point) = (c.zoom, vec2(1234.5, 150.5));
        let at = screen(&c, point);
        for _ in 0..10 {
            frame(
                &ctx,
                &mut c,
                vec![
                    Event::PointerMoved(at),
                    Event::MouseWheel {
                        unit: MouseWheelUnit::Point,
                        delta: vec2(0.0, 20.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
        assert!(c.zoom > zoom * 2.0, "{} → {}", zoom, c.zoom);
        let still = (at - c.canvas.min - c.pan) / c.zoom;
        assert!((still - point).length() < 1.0, "{still:?}");

        // The readout names the pixel under the pointer in both images.
        let text = c.readout(at).unwrap();
        assert!(text.contains("x  1234"), "{text}");
        assert!(
            text.contains(&format!("original {:3}   0", 1234 % 256)),
            "{text}"
        );
        assert!(text.contains(" 10 "), "{text}");

        // 3 shows the difference; Space then flips.
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut c, vec![key(Key::Num3)]);
        frame(&ctx, &mut c, vec![]);
        assert_eq!(c.mode, Mode::Difference);
        assert!(c.difference.is_some());
        frame(&ctx, &mut c, vec![key(Key::Space)]);
        frame(&ctx, &mut c, vec![key(Key::Space)]);
        assert_eq!((c.mode, c.flipped), (Mode::Flip, true));
        // F fits again.
        frame(&ctx, &mut c, vec![key(Key::F)]);
        frame(&ctx, &mut c, vec![]);
        for _ in 0..60 {
            frame(&ctx, &mut c, vec![]);
        }
        assert!((c.zoom * w as f32 - c.canvas.width()).abs() < 0.5);
    }

    #[test]
    fn heat_covers_the_scale() {
        assert_eq!(heat(100.)[3], 0);
        assert_eq!(heat(90.)[3], 0);
        assert_eq!(heat(70.), [250, 160, 40, 170]);
        assert_eq!(heat(30.), [90, 0, 110, 255]);
        assert_eq!(heat(-500.), heat(30.));
    }

    /// Key 4 scores both files and draws the map over the AVIF.
    #[test]
    fn error_map_is_drawn() {
        use avif_converter::encoders::avif::encode::Encoder;
        let dir = std::env::temp_dir().join(format!("avif-error-map-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (png, avif) = (dir.join("a.png"), dir.join("a.avif"));
        let image = RgbaImage::from_fn(300, 200, |x, y| {
            image::Rgba([(x * y % 251) as u8, (x * 7 % 256) as u8, y as u8, 255])
        });
        image.save(&png).unwrap();
        let pixels: Vec<_> = image
            .pixels()
            .map(|p| rgb::RGB8::new(p[0], p[1], p[2]))
            .collect();
        let encoder = Encoder::new().with_quality(20.).with_speed(10);
        let file = encoder.encode_rgb(imgref::Img::new(&pixels[..], 300, 200));
        std::fs::write(&avif, file.unwrap().avif_file).unwrap();

        let ctx = egui::Context::default();
        let mut c = None;
        ctx.run_ui(RawInput::default(), |ui| {
            let side = |path: &PathBuf| Side {
                path: path.clone(),
                ..side(image.clone())
            };
            let loaded = Loaded {
                original: side(&png),
                encoded: side(&avif),
                live: None,
            };
            c = Some(Compare::new(ui.ctx(), loaded, None))
        })
        .textures_delta
        .clear();
        let mut c = c.unwrap();
        let key = Event::Key {
            key: Key::Num4,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut c, vec![key]);
        for _ in 0..1000 {
            frame(&ctx, &mut c, vec![]);
            if !matches!(c.score, Score::Running(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        frame(&ctx, &mut c, vec![]);
        std::fs::remove_dir_all(&dir).unwrap();
        match &c.score {
            Score::Done { map, tiles, .. } => {
                assert_eq!(map.len(), 300 * 200);
                assert!(tiles.is_some());
            }
            Score::Failed(e) => panic!("{e}"),
            _ => panic!("not scored"),
        }
        let text = c.readout(screen(&c, vec2(150., 100.))).unwrap();
        assert!(text.contains("local score"), "{text}");
    }

    #[test]
    fn differences() {
        let px = |c: [u8; 4]| RgbaImage::from_pixel(1, 1, image::Rgba(c));
        let d = |a, b, gain| difference(&px(a), &px(b), gain).get_pixel(0, 0).0;
        assert_eq!(
            d([10, 20, 30, 255], [12, 20, 25, 255], 4.0),
            [8, 0, 20, 255]
        );
        // Hidden colour doesn't count; alpha differences do.
        assert_eq!(d([0, 0, 0, 0], [200, 9, 9, 0], 4.0), [0, 0, 0, 255]);
        assert_eq!(d([0, 0, 0, 0], [0, 0, 0, 10], 2.0), [20, 20, 20, 255]);
        assert_eq!(d([0, 0, 0, 255], [255, 0, 0, 255], 8.0), [255, 0, 0, 255]);
    }

    /// A live encode shows up in the window as the encoder goes, and ends
    /// up as the file decodes.
    #[test]
    fn follows_a_live_encode() {
        use avif_converter::encoders::avif::encode::Encoder;
        let (w, h) = (2500usize, 300usize);
        let pixels: Vec<_> = (0..w * h)
            .map(|i| rgb::RGB8::new((i % w) as u8, (i / w) as u8, 99))
            .collect();
        let live = Arc::new(LivePreview::default());
        assert!(live.watch_full().is_none());
        let ctx = egui::Context::default();
        let mut c = None;
        ctx.run_ui(RawInput::default(), |ui| {
            let blank = RgbaImage::from_pixel(w as u32, h as u32, image::Rgba([24, 24, 24, 255]));
            c = Some(Compare::new(
                ui.ctx(),
                Loaded {
                    original: side(blank.clone()),
                    encoded: side(blank),
                    live: Some(live.clone()),
                },
                None,
            ))
        })
        .textures_delta
        .clear();
        let mut c = c.unwrap();
        // A live encode opens on the encode alone.
        assert!(c.mode == Mode::Flip && c.flipped);
        let avif = Encoder::new()
            .with_quality(80.)
            .with_speed(10)
            .with_preview(live.clone())
            .encode_rgb(imgref::Img::new(&pixels[..], w, h))
            .unwrap()
            .avif_file;
        frame(&ctx, &mut c, vec![]);
        let decoded = crate::decoder::decode_avif(&avif).unwrap().to_rgba8();
        let worst = c
            .encoded
            .side
            .image
            .as_raw()
            .iter()
            .zip(decoded.as_raw())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(worst <= 1, "off by {worst}");
        // Two tiles, both updated.
        assert_eq!(c.encoded.tiles.0.len(), 2);
        assert!(live.take_full_update().is_none());
    }
}
