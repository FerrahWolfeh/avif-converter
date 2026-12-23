//! `avif_converter.encode()`: avif-converter's encoder for Python, made for
//! the ComfyUI node that uploads images to Immich.

use std::str::FromStr;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use avif_converter::comfy;
use avif_converter::encoders::avif::encode::{EncodeProgress, Encoder, GridMode, Stage};
use avif_converter::encoders::avif::thumbnail::Thumbnail;
use imgref::Img;
use numpy::{PyArray1, PyArrayDyn, PyArrayMethods, PyUntypedArrayMethods};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use rgb::{RGB, RGBA};

/// Pixels copied out of a numpy array, so the encode can run without the GIL.
enum Pixels {
    Rgb8(Vec<RGB<u8>>),
    Rgba8(Vec<RGBA<u8>>),
    Rgb16(Vec<RGB<u16>>),
}

/// Encodes an image to AVIF and returns the file's bytes.
///
/// `image` is a numpy array of shape (height, width, 3): uint8, uint16, or
/// float (0.0 to 1.0, as ComfyUI's IMAGE tensors are) — high precision
/// sources keep it at 10 and 12 bits. Shape (height, width, 4) is RGBA,
/// uint8 only; fully opaque alpha is still stored.
///
/// `grid` is "auto" (tiles only for images too big for some decoders, such
/// as Android's), "off", or the largest tile side in pixels. `exif` takes
/// Pillow's `Image.Exif.tobytes()` (starting with "Exif\0\0") or bare TIFF
/// data. `threads=0` uses every core.
///
/// For a ComfyUI generation, give `prompt` and `workflow` (ComfyUI's
/// hidden PROMPT and EXTRA_PNGINFO["workflow"], as dicts or JSON) instead
/// of `exif`: the file gets Exif the ComfyUI frontend reads back, with the
/// positive prompt as description and the checkpoint as camera model, and
/// XMP tags for Immich. `node_id` is the saving node's UNIQUE_ID, to find
/// the sampler behind the image; `created` is when it was made, in ISO
/// 8601 with the UTC offset (`datetime.now().astimezone().isoformat()`).
///
/// `progress` is called as `progress(done, total)` while encoding, from the
/// calling thread, every 100 ms at most and only when `done` grows; the last
/// call has `done == total`. An exception it raises (ComfyUI's interrupt)
/// cancels the encode promptly at the next superblock or filter pass and is
/// raised by `encode`.
///
/// With `preview_size` > 0, `progress` gets a third argument: the image as
/// coded so far, a uint8 RGB array no bigger than `preview_size` on its
/// longest side, or `None` when it hasn't changed. A new one comes every
/// 250 ms at most, and with the last call.
#[pyfunction]
#[pyo3(signature = (
    image, *, quality=80.0, speed=6, bit_depth=10, grid="auto", threads=0, exif=None,
    prompt=None, workflow=None, node_id=None, created=None, progress=None,
    preview_size=0,
))]
#[allow(clippy::too_many_arguments)]
fn encode<'py>(
    py: Python<'py>,
    image: &Bound<'py, PyAny>,
    quality: f32,
    speed: u8,
    bit_depth: u8,
    grid: &str,
    threads: usize,
    exif: Option<&[u8]>,
    prompt: Option<&Bound<'py, PyAny>>,
    workflow: Option<&Bound<'py, PyAny>>,
    node_id: Option<&Bound<'py, PyAny>>,
    created: Option<&str>,
    progress: Option<Py<PyAny>>,
    preview_size: usize,
) -> PyResult<Bound<'py, PyBytes>> {
    if !(1.0..=100.0).contains(&quality) {
        return Err(PyValueError::new_err("quality must be 1 to 100"));
    }
    if !(1..=10).contains(&speed) {
        return Err(PyValueError::new_err("speed must be 1 to 10"));
    }
    if ![8, 10, 12].contains(&bit_depth) {
        return Err(PyValueError::new_err("bit_depth must be 8, 10 or 12"));
    }
    let grid = GridMode::from_str(grid).map_err(PyValueError::new_err)?;

    let mut encoder = Encoder::new()
        .with_quality(quality)
        .with_alpha_quality(quality)
        .with_speed(speed)
        .with_bit_depth(bit_depth)
        .with_grid(grid);
    if threads > 0 {
        encoder = encoder.with_num_threads(threads);
    }
    let prompt = prompt.filter(|p| !p.is_none()).map(json_text).transpose()?;
    let workflow = workflow
        .filter(|w| !w.is_none())
        .map(json_text)
        .transpose()?;
    if prompt.is_some() || workflow.is_some() {
        if exif.is_some_and(|e| !e.is_empty()) {
            return Err(PyValueError::new_err(
                "give exif or prompt/workflow, not both",
            ));
        }
        let created = created
            .map(|c| {
                comfy::Timestamp::parse(c).ok_or_else(|| {
                    PyValueError::new_err("created must be an ISO 8601 date and time")
                })
            })
            .transpose()?;
        let node_id = node_id
            .filter(|n| !n.is_none())
            .map(|n| n.str())
            .transpose()?;
        let node_id = node_id.as_ref().map(|n| n.to_string());
        let metadata = comfy::metadata(
            prompt.as_deref(),
            workflow.as_deref(),
            node_id.as_deref(),
            created.as_ref(),
        );
        encoder = encoder
            .with_exif_data(metadata.exif)
            .with_xmp_data(metadata.xmp);
    } else if let Some(exif) = exif.filter(|e| !e.is_empty()) {
        encoder = encoder.with_exif_data(exif_item(exif)?);
    }

    let tracker = progress
        .as_ref()
        .map(|_| Arc::new(EncodeProgress::default()));
    if let Some(t) = &tracker {
        encoder = encoder.with_progress(t.clone());
    }
    let thumbnail =
        (progress.is_some() && preview_size > 0).then(|| Arc::new(Thumbnail::new(preview_size)));
    if let Some(t) = &thumbnail {
        encoder = encoder.with_preview(t.clone());
    }

    let (pixels, width, height) = read_pixels(image)?;
    let run = move || match &pixels {
        Pixels::Rgb8(p) => encoder.encode_rgb(Img::new(&p[..], width, height)),
        Pixels::Rgba8(p) => encoder.encode_rgba(Img::new(&p[..], width, height)),
        Pixels::Rgb16(p) => encoder.encode_rgb16(Img::new(&p[..], width, height)),
    };
    let (encoded, callback_error) = py.detach(move || match (progress, tracker) {
        (Some(callback), Some(tracker)) => {
            report_progress(run, &callback, &tracker, thumbnail.as_deref())
        }
        _ => (run(), None),
    });
    // First: it cancels the encode, whose own error would hide it.
    if let Some(e) = callback_error {
        return Err(e);
    }
    let encoded = encoded.map_err(|e| PyRuntimeError::new_err(format!("{e:#}")))?;
    Ok(PyBytes::new(py, &encoded.avif_file))
}

/// Steps `progress` callbacks count in.
const PROGRESS_STEPS: usize = 1000;

/// Runs `encode` on another thread, calling `callback(done, total)` here
/// as it goes, with the picture as a third argument when there's a
/// `thumbnail`. After the callback raises, it isn't called again; the
/// error is returned with the result.
fn report_progress<T: Send>(
    encode: impl FnOnce() -> T + Send,
    callback: &Py<PyAny>,
    tracker: &EncodeProgress,
    thumbnail: Option<&Thumbnail>,
) -> (T, Option<PyErr>) {
    const PREVIEW_EVERY: Duration = Duration::from_millis(250);
    let mut error = None;
    let mut shown = 0;
    let mut shown_picture = (
        0,
        Instant::now()
            .checked_sub(PREVIEW_EVERY)
            .unwrap_or_else(Instant::now),
    );
    let mut call = |done: usize, last: bool| {
        if error.is_some() {
            return;
        }
        let picture = thumbnail.filter(|t| {
            let changed = t.generation() != shown_picture.0;
            changed && (last || shown_picture.1.elapsed() >= PREVIEW_EVERY)
        });
        if done <= shown && picture.is_none() {
            return;
        }
        shown = shown.max(done);
        let snapshot = picture.and_then(|t| {
            shown_picture = (t.generation(), Instant::now());
            t.snapshot()
        });
        let result = Python::attach(|py| {
            if thumbnail.is_none() {
                return callback.call1(py, (shown, PROGRESS_STEPS)).map(drop);
            }
            let preview = match snapshot {
                Some(s) => PyArray1::from_vec(py, s.rgb)
                    .reshape([s.height, s.width, 3])?
                    .into_any(),
                None => py.None().into_bound(py),
            };
            callback
                .call1(py, (shown, PROGRESS_STEPS, preview))
                .map(drop)
        });
        error = result.err();
        if error.is_some() {
            tracker.cancel();
        }
    };
    let mut superblocks = (0, 0);
    let result = std::thread::scope(|s| {
        let (finished, wait) = mpsc::channel();
        s.spawn(move || {
            let _ = finished.send(encode());
        });
        loop {
            match wait.recv_timeout(Duration::from_millis(100)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    call(steps_done(tracker.stage(), &mut superblocks), false)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    unreachable!("the encode thread panicked")
                }
            }
        }
    });
    call(PROGRESS_STEPS, true);
    (result, error)
}

/// How far an encode is, out of [`PROGRESS_STEPS`]: superblocks are most
/// of the work; the stages after them make up the last few percent. With a
/// grid those stages come after every tile, so they count only once every
/// superblock is done; `superblocks` keeps the last count seen.
fn steps_done(stage: Stage, superblocks: &mut (usize, usize)) -> usize {
    let percent = |p: usize| PROGRESS_STEPS * p / 100;
    let encoded = |(done, total): (usize, usize)| {
        (done.min(total) * percent(95))
            .checked_div(total)
            .unwrap_or(0)
    };
    let finishing = |p: usize, sb: (usize, usize)| {
        if sb.1 > 0 && sb.0 >= sb.1 {
            percent(p)
        } else {
            encoded(sb)
        }
    };
    match stage {
        Stage::Loading | Stage::Preparing => encoded(*superblocks),
        Stage::Superblocks { done, total } => {
            *superblocks = (done, total);
            encoded(*superblocks)
        }
        Stage::Deblocking => finishing(96, *superblocks),
        Stage::Cdef => finishing(97, *superblocks),
        Stage::Restoration => finishing(98, *superblocks),
        Stage::Packaging | Stage::Scoring | Stage::Saving => finishing(99, *superblocks),
    }
}

/// Copies a (height, width, 3 or 4) array, of any memory layout, into
/// pixels the encoder takes.
fn read_pixels(image: &Bound<'_, PyAny>) -> PyResult<(Pixels, usize, usize)> {
    let shape_error = || PyValueError::new_err("image must have shape (height, width, 3 or 4)");
    let shape = |s: &[usize]| match *s {
        [h, w, c] if h > 0 && w > 0 && (c == 3 || c == 4) => Ok((h, w, c)),
        _ => Err(shape_error()),
    };

    if let Ok(a) = image.cast::<PyArrayDyn<u8>>() {
        let (h, w, c) = shape(a.shape())?;
        let ro = a.readonly();
        let pixels = if c == 4 {
            let mut out = Vec::with_capacity(h * w);
            if let Ok(slice) = ro.as_slice() {
                out.extend(
                    slice
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&[r, g, b, a]| RGBA::new(r, g, b, a)),
                );
            } else {
                let arr = ro.as_array();
                let mut it = arr.iter().copied();
                while let (Some(r), Some(g), Some(b), Some(a)) =
                    (it.next(), it.next(), it.next(), it.next())
                {
                    out.push(RGBA::new(r, g, b, a));
                }
            }
            Pixels::Rgba8(out)
        } else {
            let mut out = Vec::with_capacity(h * w);
            if let Ok(slice) = ro.as_slice() {
                out.extend(
                    slice
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&[r, g, b]| RGB::new(r, g, b)),
                );
            } else {
                let arr = ro.as_array();
                let mut it = arr.iter().copied();
                while let (Some(r), Some(g), Some(b)) = (it.next(), it.next(), it.next()) {
                    out.push(RGB::new(r, g, b));
                }
            }
            Pixels::Rgb8(out)
        };
        return Ok((pixels, w, h));
    }

    // Everything else is taken as 16-bit RGB.
    fn collect_rgb16<T: Copy>(
        slice: Result<&[T], impl Sized>,
        iter: impl Iterator<Item = T>,
        count: usize,
        conv: impl Fn(T) -> u16,
    ) -> Vec<RGB<u16>> {
        let mut out = Vec::with_capacity(count);
        if let Ok(slice) = slice {
            out.extend(
                slice
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[r, g, b]| RGB::new(conv(r), conv(g), conv(b))),
            );
        } else {
            let mut it = iter;
            while let (Some(r), Some(g), Some(b)) = (it.next(), it.next(), it.next()) {
                out.push(RGB::new(conv(r), conv(g), conv(b)));
            }
        }
        out
    }

    let (pixels, w, h) = if let Ok(a) = image.cast::<PyArrayDyn<u16>>() {
        let (h, w, c) = shape(a.shape())?;
        rgb_only((h, w, c))?;
        let ro = a.readonly();
        (
            collect_rgb16(ro.as_slice(), ro.as_array().iter().copied(), h * w, |v| v),
            w,
            h,
        )
    } else if let Ok(a) = image.cast::<PyArrayDyn<f32>>() {
        let (h, w, c) = shape(a.shape())?;
        rgb_only((h, w, c))?;
        let ro = a.readonly();
        (
            collect_rgb16(
                ro.as_slice(),
                ro.as_array().iter().copied(),
                h * w,
                float_to_u16,
            ),
            w,
            h,
        )
    } else if let Ok(a) = image.cast::<PyArrayDyn<f64>>() {
        let (h, w, c) = shape(a.shape())?;
        rgb_only((h, w, c))?;
        let ro = a.readonly();
        (
            collect_rgb16(ro.as_slice(), ro.as_array().iter().copied(), h * w, |v| {
                float_to_u16(v as f32)
            }),
            w,
            h,
        )
    } else {
        return Err(PyValueError::new_err(
            "image must be a numpy array of uint8, uint16, float32 or float64",
        ));
    };
    Ok((Pixels::Rgb16(pixels), w, h))
}

fn rgb_only((_, _, c): (usize, usize, usize)) -> PyResult<()> {
    if c != 3 {
        return Err(PyValueError::new_err("RGBA images must be uint8"));
    }
    Ok(())
}

fn float_to_u16(v: f32) -> u16 {
    (v.clamp(0., 1.) * 65535.).round() as u16
}

/// A str as it is, anything else through `json.dumps`.
fn json_text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(s) = value.extract::<String>() {
        return Ok(s);
    }
    let json = value.py().import("json")?;
    json.call_method1("dumps", (value,))?.extract()
}

/// AVIF's Exif item: the offset of the TIFF header, then the data.
fn exif_item(exif: &[u8]) -> PyResult<Vec<u8>> {
    let offset: u32 = if exif.starts_with(b"Exif\0\0") {
        6
    } else if exif.starts_with(b"II*\0") || exif.starts_with(b"MM\0*") {
        0
    } else {
        return Err(PyValueError::new_err(
            "exif must start with \"Exif\\0\\0\" or a TIFF header",
        ));
    };
    Ok([&offset.to_be_bytes()[..], exif].concat())
}

#[pymodule]
#[pyo3(name = "avif_converter")]
fn python_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(encode, m)?)
}
