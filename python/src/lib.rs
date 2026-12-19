//! `avif_converter.encode()`: avif-converter's encoder for Python, made for
//! the ComfyUI node that uploads images to Immich.

use std::str::FromStr;

use avif_converter::comfy;
use avif_converter::encoders::avif::encode::{Encoder, GridMode};
use imgref::Img;
use numpy::{PyArrayDyn, PyArrayMethods, PyUntypedArrayMethods};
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
#[pyfunction]
#[pyo3(signature = (
    image, *, quality=80.0, speed=6, bit_depth=10, grid="auto", threads=0, exif=None,
    prompt=None, workflow=None, node_id=None, created=None,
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

    let (pixels, width, height) = read_pixels(image)?;
    let encoded = py
        .detach(move || match &pixels {
            Pixels::Rgb8(p) => encoder.encode_rgb(Img::new(&p[..], width, height)),
            Pixels::Rgba8(p) => encoder.encode_rgba(Img::new(&p[..], width, height)),
            Pixels::Rgb16(p) => encoder.encode_rgb16(Img::new(&p[..], width, height)),
        })
        .map_err(|e| PyRuntimeError::new_err(format!("{e:#}")))?;
    Ok(PyBytes::new(py, &encoded.avif_file))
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
        let data: Vec<u8> = a.readonly().as_array().iter().copied().collect();
        let pixels = if c == 4 {
            Pixels::Rgba8(
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&[r, g, b, a]| RGBA::new(r, g, b, a))
                    .collect(),
            )
        } else {
            Pixels::Rgb8(
                data.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|&[r, g, b]| RGB::new(r, g, b))
                    .collect(),
            )
        };
        return Ok((pixels, w, h));
    }

    // Everything else is taken as 16-bit RGB.
    let data: Vec<u16> = if let Ok(a) = image.cast::<PyArrayDyn<u16>>() {
        rgb_only(shape(a.shape())?)?;
        a.readonly().as_array().iter().copied().collect()
    } else if let Ok(a) = image.cast::<PyArrayDyn<f32>>() {
        rgb_only(shape(a.shape())?)?;
        a.readonly()
            .as_array()
            .iter()
            .copied()
            .map(float_to_u16)
            .collect()
    } else if let Ok(a) = image.cast::<PyArrayDyn<f64>>() {
        rgb_only(shape(a.shape())?)?;
        a.readonly()
            .as_array()
            .iter()
            .map(|&v| float_to_u16(v as f32))
            .collect()
    } else {
        return Err(PyValueError::new_err(
            "image must be a numpy array of uint8, uint16, float32 or float64",
        ));
    };
    let (h, w, _) = shape(image.getattr("shape")?.extract::<Vec<usize>>()?.as_slice())?;
    let pixels = data
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| RGB::new(r, g, b))
        .collect();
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
