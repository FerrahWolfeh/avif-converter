//! A window comparing a source image with its AVIF: a slider between them,
//! flipping from one to the other, and their difference, with zoom and pan.
//!
//! [`compare`] runs it on the calling thread (the `compare` command).
//! [`open`] runs it on a thread of its own (the TUI): eframe keeps its event
//! loop per thread, so that thread can open the window again and again.

mod view;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use color_eyre::eyre::{bail, eyre, Result};
use image::RgbaImage;

use crate::core::preview::LivePreview;
use crate::image_file::ImageFile;
use view::{Compare, View};

/// What to show.
#[derive(Debug, Clone)]
pub enum Request {
    /// A source and the AVIF made from it.
    Files { original: PathBuf, encoded: PathBuf },
    /// A source and its encode, as it goes.
    Live {
        original: PathBuf,
        preview: Arc<LivePreview>,
    },
}

impl Request {
    fn title(&self) -> String {
        match self {
            Request::Files { original, .. } | Request::Live { original, .. } => file_name(original),
        }
    }
}

/// Shows the window for `request` and returns when it is closed.
pub fn compare(request: Request) -> Result<()> {
    run_window(request, None)
}

/// Shows the window for `first`, then for each of `next` as it comes, and
/// returns when the window is closed.
pub fn watch(first: Request, next: Receiver<Request>) -> Result<()> {
    run_window(first, Some(Arc::new(Mutex::new(next))))
}

/// Shows `request` in the window, opening it if needed, without waiting.
pub fn open(request: Request) {
    let viewer = VIEWER.get_or_init(|| {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("viewer".into())
            .spawn(move || viewer_thread(rx));
        if let Err(e) = spawned {
            set_error(format!("viewer: {e}"));
        }
        Viewer {
            requests: Mutex::new(tx),
            ctx: Mutex::new(None),
            showing: Mutex::new(None),
        }
    });
    let _ = viewer.requests.lock().unwrap().send(request);
    // Wake the window if it is open and idle, so it picks the request up.
    if let Some(ctx) = viewer.ctx.lock().unwrap().as_ref() {
        ctx.request_repaint();
    }
}

/// An encode finished: if the window still shows it live, show `next`
/// (its file) instead.
pub fn finished(preview: &Arc<LivePreview>, next: Request) {
    let Some(viewer) = VIEWER.get() else { return };
    if *viewer.showing.lock().unwrap() == Some(Arc::as_ptr(preview) as usize) {
        open(next);
    }
}

/// The last error from the viewer thread, if any, for the TUI to show.
pub fn take_error() -> Option<String> {
    ERROR.lock().unwrap().take()
}

struct Viewer {
    requests: Mutex<Sender<Request>>,
    /// The open window's context, to wake it.
    ctx: Mutex<Option<egui::Context>>,
    /// The live encode the window shows, by address.
    showing: Mutex<Option<usize>>,
}

static VIEWER: OnceLock<Viewer> = OnceLock::new();
static ERROR: Mutex<Option<String>> = Mutex::new(None);

fn set_error(error: String) {
    *ERROR.lock().unwrap() = Some(error);
}

/// Opens the window for each request; requests that come while it is open
/// replace what it shows.
fn viewer_thread(rx: Receiver<Request>) {
    let rx = Arc::new(Mutex::new(rx));
    loop {
        let Ok(request) = rx.lock().unwrap().recv() else {
            return;
        };
        if let Err(e) = run_window(request, Some(Arc::clone(&rx))) {
            set_error(format!("viewer: {e}"));
        }
        if let Some(viewer) = VIEWER.get() {
            *viewer.ctx.lock().unwrap() = None;
            *viewer.showing.lock().unwrap() = None;
        }
    }
}

/// Tells [`finished`] which live encode the window shows.
fn set_showing(live: Option<&Arc<LivePreview>>) {
    if let Some(viewer) = VIEWER.get() {
        *viewer.showing.lock().unwrap() = live.map(|p| Arc::as_ptr(p) as usize);
    }
}

fn run_window(request: Request, requests: Option<Arc<Mutex<Receiver<Request>>>>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("{} — avif-converter", request.title()))
            .with_app_id("avif-converter")
            .with_inner_size([1280.0, 860.0]),
        // The TUI runs it off the main thread, which winit refuses unless told.
        event_loop_builder: Some(Box::new(|builder| {
            winit::platform::x11::EventLoopBuilderExtX11::with_any_thread(builder, true);
            winit::platform::wayland::EventLoopBuilderExtWayland::with_any_thread(builder, true);
        })),
        ..Default::default()
    };
    eframe::run_native(
        "avif-converter",
        options,
        Box::new(move |cc| {
            if let Some(viewer) = VIEWER.get() {
                *viewer.ctx.lock().unwrap() = Some(cc.egui_ctx.clone());
            }
            Ok(Box::new(ViewerApp {
                requests,
                state: State::load(&cc.egui_ctx, request, None),
            }))
        }),
    )
    .map_err(|e| eyre!("{e}"))
}

struct ViewerApp {
    requests: Option<Arc<Mutex<Receiver<Request>>>>,
    state: State,
}

enum State {
    Loading {
        title: String,
        rx: Receiver<Result<Loaded>>,
        /// The view of what was shown before, to keep.
        previous: Option<View>,
    },
    Ready(Box<Compare>),
    Failed(String),
}

impl State {
    /// Starts loading `request` on another thread.
    fn load(ctx: &egui::Context, request: Request, previous: Option<View>) -> State {
        let (tx, rx) = channel();
        let title = request.title();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Loaded::load(&request));
            ctx.request_repaint();
        });
        State::Loading {
            title,
            rx,
            previous,
        }
    }
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let newest = self
            .requests
            .as_ref()
            .and_then(|rx| rx.try_lock().ok()?.try_iter().last());
        if let Some(request) = newest {
            set_showing(None);
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
                "{} — avif-converter",
                request.title()
            )));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            let previous = match &self.state {
                State::Ready(compare) => Some(compare.view()),
                State::Loading { previous, .. } => previous.clone(),
                State::Failed(_) => None,
            };
            self.state = State::load(&ctx, request, previous);
        }

        if let State::Loading { rx, previous, .. } = &self.state {
            if let Ok(loaded) = rx.try_recv() {
                set_showing(loaded.as_ref().ok().and_then(|l| l.live.as_ref()));
                self.state = match loaded {
                    Ok(loaded) => {
                        State::Ready(Box::new(Compare::new(&ctx, loaded, previous.as_ref())))
                    }
                    Err(e) => State::Failed(format!("{e:#}")),
                };
            }
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Q)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        match &mut self.state {
            State::Ready(compare) => compare.ui(ui),
            State::Loading { title, .. } => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("Loading {title}…"));
                        });
                    });
                });
            }
            State::Failed(error) => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.centered_and_justified(|ui| {
                        ui.colored_label(egui::Color32::LIGHT_RED, error.as_str());
                    });
                });
            }
        }
    }
}

/// Both images, as 8-bit RGBA of the same size.
pub(super) struct Loaded {
    original: Side,
    encoded: Side,
    /// Where the encoded side's updates come from, while it encodes.
    live: Option<Arc<LivePreview>>,
}

pub(super) struct Side {
    path: PathBuf,
    name: String,
    file_size: u64,
    image: RgbaImage,
}

impl Loaded {
    fn load(request: &Request) -> Result<Loaded> {
        let original = match request {
            Request::Files { original, .. } | Request::Live { original, .. } => original,
        };
        // The same loader as the encoder, so the pixels line up exactly.
        let mut source = ImageFile::new_from_path(original)?;
        source.load_image_data(false)?;
        let source = Side {
            path: original.clone(),
            name: file_name(original),
            file_size: source.metadata.size,
            image: source.bitmap.to_rgba8(),
        };
        let (encoded, live) = match request {
            Request::Files { encoded, .. } => {
                let data =
                    std::fs::read(encoded).map_err(|e| eyre!("{}: {e}", encoded.display()))?;
                let side = Side {
                    path: encoded.clone(),
                    name: file_name(encoded),
                    file_size: data.len() as u64,
                    image: crate::decoder::decode_avif(&data)?.to_rgba8(),
                };
                (side, None)
            }
            Request::Live { preview, .. } => {
                let (w, h) = source.image.dimensions();
                // Before the encoder starts there is nothing yet; it fills in.
                let image = preview
                    .watch_full()
                    .and_then(|(w, h, rgba)| RgbaImage::from_raw(w as u32, h as u32, rgba))
                    .unwrap_or_else(|| RgbaImage::from_pixel(w, h, image::Rgba([24, 24, 24, 255])));
                let side = Side {
                    path: PathBuf::new(),
                    name: "encoding…".into(),
                    file_size: 0,
                    image,
                };
                (side, Some(Arc::clone(preview)))
            }
        };
        if source.image.dimensions() != encoded.image.dimensions() {
            let (a, b) = (source.image.dimensions(), encoded.image.dimensions());
            bail!(
                "the images differ in size: {}×{} and {}×{}",
                a.0,
                a.1,
                b.0,
                b.1
            );
        }
        Ok(Loaded {
            original: source,
            encoded,
            live,
        })
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use avif_converter::encoders::avif::encode::Encoder;

    #[test]
    fn loads_a_source_and_its_avif() {
        let dir = std::env::temp_dir().join(format!("avif-viewer-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (300u32, 200u32);
        let source = RgbaImage::from_fn(w, h, |x, y| {
            image::Rgba([x as u8, y as u8, 128, if x < 50 { 0 } else { 255 }])
        });
        let png = dir.join("source.png");
        source.save(&png).unwrap();
        let pixels: Vec<_> = source
            .pixels()
            .map(|p| rgb::RGBA8::new(p[0], p[1], p[2], p[3]))
            .collect();
        let avif = Encoder::new()
            .with_quality(90.)
            .with_speed(10)
            .encode_rgba(imgref::Img::new(&pixels[..], w as usize, h as usize))
            .unwrap()
            .avif_file;
        let encoded = dir.join("encoded.avif");
        std::fs::write(&encoded, &avif).unwrap();

        let request = Request::Files {
            original: png.clone(),
            encoded: encoded.clone(),
        };
        assert_eq!(request.title(), "source.png");
        let loaded = Loaded::load(&request).unwrap();
        assert_eq!(loaded.original.image, source);
        assert_eq!(loaded.encoded.image.dimensions(), (w, h));
        assert_eq!(loaded.encoded.file_size, avif.len() as u64);
        // Opaque pixels come back close; the transparent strip stays so.
        let (a, b) = (
            loaded.original.image.get_pixel(150, 100),
            loaded.encoded.image.get_pixel(150, 100),
        );
        assert!(
            a.0.iter().zip(b.0).all(|(a, b)| a.abs_diff(b) <= 6),
            "{a:?} {b:?}"
        );
        assert_eq!(loaded.encoded.image.get_pixel(10, 10)[3], 0);

        // Images of different sizes are refused.
        RgbaImage::new(64, 64).save(&png).unwrap();
        let error = Loaded::load(&request).err().unwrap().to_string();
        assert!(error.contains("differ in size"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
