//! SSIMULACRA 2 score of an encode against its source.

use std::sync::Mutex;

use color_eyre::eyre::{eyre, Result};
use image::{DynamicImage, GenericImageView, Pixel};
use ssimulacra2::{compute_frame_ssimulacra2, ColorPrimaries, Rgb, TransferCharacteristic};
#[cfg(feature = "viewer")]
use ssimulacra2::{compute_frame_ssimulacra2_with_map, local_score, ErrorMap};

/// SSIMULACRA 2 of `encoded` against `source`, both sRGB. Roughly: 90 is
/// visually lossless, 70 high quality, 50 medium; it can go below 0.
///
/// Images with translucent pixels are scored composited on black and on
/// white, keeping the worse score (as libjxl's tool does), so colour hidden
/// under full transparency does not count.
pub fn ssimulacra2(source: &DynamicImage, encoded: &DynamicImage) -> Result<f64> {
    worst_score(source, encoded, |a, b| {
        Ok((compute_frame_ssimulacra2(a, b)?, ()))
    })
    .map(|(score, ())| score)
}

/// The score, and for each pixel the score the image would have if all of it
/// were as damaged as that place. This is our own way to show where the
/// score is lost, not part of SSIMULACRA 2.
#[cfg(feature = "viewer")]
pub fn ssimulacra2_map(source: &DynamicImage, encoded: &DynamicImage) -> Result<(f64, Vec<f32>)> {
    let (score, map) = worst_score(source, encoded, compute_frame_ssimulacra2_with_map)?;
    Ok((score, local_scores(&map)))
}

/// Adds the scales up at full size, smoothly, and turns errors into scores.
#[cfg(feature = "viewer")]
fn local_scores(map: &ErrorMap) -> Vec<f32> {
    let Some(full) = map.scales.first() else {
        return vec![];
    };
    let (w, h) = (full.width, full.height);
    let mut out = vec![0f32; w * h];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let rows = h.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (i, out) in out.chunks_mut(rows * w).enumerate() {
            s.spawn(move || {
                for (y, row) in out.chunks_mut(w).enumerate() {
                    let y = i * rows + y;
                    for (n, scale) in map.scales.iter().enumerate() {
                        // Between the centres of the scale's pixels.
                        let at = |v: usize, len: usize| {
                            let v = (v as f32 + 0.5) / (1 << n) as f32 - 0.5;
                            let v = v.clamp(0., (len - 1) as f32);
                            (v as usize, (v as usize + 1).min(len - 1), v.fract())
                        };
                        let (y0, y1, fy) = at(y, scale.height);
                        let line = |y: usize| &scale.errors[y * scale.width..][..scale.width];
                        let (top, bottom) = (line(y0), line(y1));
                        for (x, out) in row.iter_mut().enumerate() {
                            let (x0, x1, fx) = at(x, scale.width);
                            let mix = |r: &[f32]| r[x0] + (r[x1] - r[x0]) * fx;
                            let (top, bottom) = (mix(top), mix(bottom));
                            *out += top + (bottom - top) * fy;
                        }
                    }
                    for v in row {
                        *v = local_score(f64::from(*v)) as f32;
                    }
                }
            });
        }
    });
    out
}

/// Runs `compute` on the images over each background they need, and returns
/// the result with the lowest score.
fn worst_score<T>(
    source: &DynamicImage,
    encoded: &DynamicImage,
    compute: impl Fn(Rgb, Rgb) -> std::result::Result<(f64, T), ssimulacra2::Ssimulacra2Error>,
) -> Result<(f64, T)> {
    // One score at a time: it needs ~100 bytes per pixel (several GB for a
    // 25 MP image) and is already parallel inside, so running it on every
    // encoder thread at once only multiplies memory.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());

    let translucent =
        source.color().has_alpha() && source.pixels().any(|(_, _, p)| p.channels()[3] < 255);
    let backgrounds: &[f32] = if translucent { &[0.0, 1.0] } else { &[0.0] };

    let mut worst: Option<(f64, T)> = None;
    for &bg in backgrounds {
        let result = compute(srgb(source, bg)?, srgb(encoded, bg)?)
            .map_err(|e| eyre!("SSIMULACRA 2: {e}"))?;
        if worst.as_ref().is_none_or(|(score, _)| result.0 < *score) {
            worst = Some(result);
        }
    }
    Ok(worst.expect("there is always a background"))
}

/// Normalised RGB composited on a grey level `bg`, keeping 16-bit precision
/// for high bit depth images (10/12-bit AVIF decodes to 16-bit).
fn srgb(img: &DynamicImage, bg: f32) -> Result<Rgb> {
    let color = img.color();
    let data: Vec<[f32; 3]> = if color.bytes_per_pixel() / color.channel_count() > 1 {
        img.to_rgba16()
            .pixels()
            .map(|p| over(p.0.map(f32::from), 65535.0, bg))
            .collect()
    } else {
        img.to_rgba8()
            .pixels()
            .map(|p| over(p.0.map(f32::from), 255.0, bg))
            .collect()
    };
    let (w, h) = img.dimensions();
    Rgb::new(
        data,
        w as usize,
        h as usize,
        TransferCharacteristic::SRGB,
        ColorPrimaries::BT709,
    )
    .map_err(|e| eyre!("SSIMULACRA 2 input: {e:?}"))
}

fn over([r, g, b, a]: [f32; 4], max: f32, bg: f32) -> [f32; 3] {
    let a = a / max;
    [r, g, b].map(|c| c / max * a + bg * (1.0 - a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn gradient(alpha: impl Fn(u32) -> u8) -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| {
            Rgba([x as u8 * 4, y as u8 * 4, 128, alpha(x)])
        })
    }

    #[test]
    fn identical_images_score_100() {
        let img = DynamicImage::ImageRgba8(gradient(|_| 255));
        assert!((ssimulacra2(&img, &img).unwrap() - 100.0).abs() < 1e-6);
    }

    #[test]
    fn hidden_colour_under_full_transparency_is_ignored() {
        // Left half fully transparent; only its (invisible) colour differs.
        let src = gradient(|x| if x < 32 { 0 } else { 255 });
        let mut enc = src.clone();
        for (x, _, p) in enc.enumerate_pixels_mut() {
            if x < 32 {
                p.0[..3].copy_from_slice(&[255, 0, 255]);
            }
        }
        let score = ssimulacra2(&src.into(), &enc.into()).unwrap();
        assert!((score - 100.0).abs() < 1e-6, "score = {score}");
    }

    #[cfg(feature = "viewer")]
    #[test]
    fn map_shows_where_the_damage_is() {
        let src = gradient(|_| 255);
        let mut enc = src.clone();
        for (x, y, p) in enc.enumerate_pixels_mut() {
            if x >= 48 && y >= 48 && (x + y) % 2 == 0 {
                p.0[1] = p.0[1].saturating_sub(60);
            }
        }
        let (src, enc) = (src.into(), enc.into());
        let (score, map) = ssimulacra2_map(&src, &enc).unwrap();
        assert_eq!(score, ssimulacra2(&src, &enc).unwrap());
        assert_eq!(map.len(), 64 * 64);
        let (clean, damaged) = (map[8 * 64 + 8], map[56 * 64 + 56]);
        assert!(damaged < 50. && clean > damaged + 30., "{clean} {damaged}");
    }

    #[test]
    fn visible_damage_lowers_the_score() {
        let src = gradient(|_| 255);
        let mut enc = src.clone();
        for p in enc.pixels_mut() {
            p.0[0] = p.0[0].saturating_add(40);
        }
        assert!(ssimulacra2(&src.into(), &enc.into()).unwrap() < 90.0);
    }
}
